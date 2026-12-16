use std::net::TcpListener;

use stako_cli::output::{ServicesOutput, StackInfo, StackList, ValidateOutput};
use stako_state::StackState;
use stako_supervisor::{STACK_FILE, ServiceState};

use crate::SIMPLE;
use crate::support::{Fixture, OWNER};

#[test]
fn up_status_env_exec_and_down() {
    let fixture = Fixture::new(SIMPLE);
    let up = fixture.up(&[
        "--name",
        "one",
        "--purpose",
        "smoke test",
        "-l",
        "ticket=T-1",
    ]);
    assert_eq!(up.name, "one");
    assert_eq!(up.owner, OWNER);
    assert_eq!(up.state, StackState::Running);
    assert_eq!(
        up.labels.get("purpose").map(String::as_str),
        Some("smoke test")
    );
    assert_eq!(up.labels.get("ticket").map(String::as_str), Some("T-1"));
    assert_eq!(up.env.get("STAKO_STACK").map(String::as_str), Some("one"));
    let port = up.ports[0].port;
    assert_eq!(
        up.env.get("WEB_URL").cloned(),
        Some(format!("http://127.0.0.1:{port}"))
    );
    assert!(
        up.services
            .iter()
            .all(|service| service.state == ServiceState::Running)
    );

    let status = fixture.stako(&["one", "status"]);
    status.ok();
    assert!(status.stdout.contains("one ("), "{}", status.stdout);
    assert!(status.stdout.contains("running"), "{}", status.stdout);
    let info: StackInfo = fixture.stako(&["one", "status", "--json"]).json();
    assert_eq!(info.state, StackState::Running);
    assert_eq!(info.services.len(), 2);

    let env = fixture.stako(&["one", "env"]);
    env.ok();
    assert!(
        env.stdout.contains("export GREETING='hello world'\n"),
        "{}",
        env.stdout
    );
    let env_json: std::collections::BTreeMap<String, String> =
        fixture.stako(&["one", "env", "--json"]).json();
    assert_eq!(env_json, up.env);

    let exec = fixture.stako(&[
        "one",
        "exec",
        "--",
        "sh",
        "-c",
        "echo \"$GREETING|$WEB_URL|$STAKO_STACK\"",
    ]);
    exec.ok();
    assert_eq!(
        exec.stdout.trim(),
        format!("hello world|http://127.0.0.1:{port}|one")
    );
    let exit = fixture.stako(&["one", "exec", "--", "sh", "-c", "exit 9"]);
    assert_eq!(exit.code(), 9);
    let missing = fixture.stako(&["one", "exec", "--", "no-such-command-anywhere"]);
    assert_eq!(missing.code(), 127, "{missing:#?}");
    let not_executable = fixture.work.join("stako.yaml");
    let refused = fixture.stako(&["one", "exec", "--", not_executable.to_str().unwrap()]);
    assert_eq!(refused.code(), 126, "{refused:#?}");
    let by_id = fixture.stako(&[&up.id, "exec", "--", "sh", "-c", "echo $STAKO_STACK_ID"]);
    by_id.ok();
    assert_eq!(by_id.stdout.trim(), up.id);
    let stack_file = fixture.paths.stack_dir(&up.id).unwrap().join(STACK_FILE);
    let moved = stack_file.with_extension("moved");
    std::fs::rename(&stack_file, &moved).unwrap();
    let broken = fixture.stako(&["one", "exec", "--", "true"]);
    assert_eq!(broken.code(), 125, "{broken:#?}");
    std::fs::rename(&moved, &stack_file).unwrap();
    let no_stack = fixture.stako(&["nothing-here", "exec", "--", "true"]);
    assert_eq!(no_stack.code(), 3, "{no_stack:#?}");

    let down = fixture.stako(&["one", "down"]);
    down.ok();
    assert!(down.stdout.contains("Removed stack one"));
    assert!(fixture.entry("one").is_none());
    let gone = fixture.stako(&["one", "status"]);
    assert_eq!(gone.code(), 3, "{gone:#?}");
    assert!(
        gone.stderr.contains("no stack named \"one\""),
        "{}",
        gone.stderr
    );
}

#[test]
fn env_output_reads_back_through_eval() {
    let manifest = r#"version: 1
name: quoting
env:
  SPACES: "a b  c"
  SINGLE: "it's quoted"
  DOUBLE: 'say "hi"'
  DOLLAR: "$HOME and `cmd` and \\"
  NEWLINE: "line one\nline two"
services:
  idle:
    run: ["sleep", "300"]
"#;
    let fixture = Fixture::new(manifest);
    fixture.up(&["--name", "quotes"]);
    let script = "set -e; eval \"$(\"$STAKO\" quotes env)\"; printf '%s|%s|%s|%s|%s' \"$SPACES\" \"$SINGLE\" \"$DOUBLE\" \"$DOLLAR\" \"$NEWLINE\"";
    let command = fixture.command(&[]);
    let mut sh = std::process::Command::new("sh");
    sh.arg("-c")
        .arg(script)
        .env("STAKO", command.get_program())
        .current_dir(&fixture.work);
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => sh.env(key, value),
            None => sh.env_remove(key),
        };
    }
    let output = sh.output().expect("sh runs");
    assert!(output.status.success(), "{output:#?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "a b  c|it's quoted|say \"hi\"|$HOME and `cmd` and \\|line one\nline two"
    );
}

#[test]
fn stack_env_fallback_and_wrong_order_hint() {
    let fixture = Fixture::new(SIMPLE);
    fixture.up(&["--name", "target"]);
    let status = fixture.stako_with(&["status"], &[("STAKO_STACK", "target")]);
    status.ok();
    assert!(status.stdout.starts_with("target ("), "{}", status.stdout);

    let inner = fixture.stako(&[
        "target",
        "exec",
        "--",
        env!("CARGO_BIN_EXE_stako"),
        "status",
    ]);
    inner.ok();
    assert!(inner.stdout.starts_with("target ("), "{}", inner.stdout);

    let none = fixture.stako(&["status"]);
    assert_eq!(none.code(), 2);
    assert!(none.stderr.contains("STAKO_STACK"), "{}", none.stderr);
    assert!(none.stderr.contains("target"), "{}", none.stderr);

    let wrong = fixture.stako(&["logs", "target", "--tail", "5"]);
    assert_eq!(wrong.code(), 2);
    assert!(
        wrong.stderr.contains("run `stako target logs --tail 5`"),
        "{}",
        wrong.stderr
    );
    let wrong = fixture.stako(&["down", "target"]);
    assert_eq!(wrong.code(), 2);
    assert!(
        wrong.stderr.contains("`stako target down`"),
        "{}",
        wrong.stderr
    );
    assert!(fixture.entry("target").is_some());

    let missing = fixture.stako_with(&["status"], &[("STAKO_STACK", "nope")]);
    assert_eq!(missing.code(), 3);
    assert!(
        missing.stderr.contains("$STAKO_STACK"),
        "{}",
        missing.stderr
    );

    let global = fixture.stako(&["target", "ls"]);
    assert_eq!(global.code(), 2);
    assert!(
        global.stderr.contains("run `stako ls`"),
        "{}",
        global.stderr
    );
}

#[test]
fn other_owners_stacks_need_force() {
    let fixture = Fixture::new(SIMPLE);
    fixture.up(&["--name", "mine", "--purpose", "review the PR"]);
    let other = [("STAKO_OWNER", "someone-else")];
    for args in [
        &["mine", "down"][..],
        &["mine", "stop", "worker"],
        &["mine", "start", "worker"],
        &["mine", "restart", "worker"],
    ] {
        let refused = fixture.stako_with(args, &other);
        assert_eq!(refused.code(), 4, "{args:?}: {refused:#?}");
        assert!(
            refused.stderr.contains("belongs to tester"),
            "{}",
            refused.stderr
        );
        assert!(
            refused.stderr.contains("review the PR"),
            "{}",
            refused.stderr
        );
        assert!(refused.stderr.contains("--force"), "{}", refused.stderr);
    }
    fixture.stako_with(&["mine", "status"], &other).ok();
    fixture.stako_with(&["mine", "env"], &other).ok();
    assert!(fixture.entry("mine").is_some());
    fixture
        .stako_with(&["mine", "stop", "worker", "--force"], &other)
        .ok();
    fixture
        .stako_with(&["mine", "down", "--force"], &other)
        .ok();
    assert!(fixture.entry("mine").is_none());
}

#[test]
fn stop_start_and_restart_services() {
    let fixture = Fixture::new(SIMPLE);
    fixture.up(&["--name", "svc"]);
    let stopped: ServicesOutput = fixture.stako(&["svc", "stop", "web", "--json"]).json();
    assert_eq!(stopped.services[0].name, "web");
    assert_eq!(stopped.services[0].state, ServiceState::Stopped);
    let info: StackInfo = fixture.stako(&["svc", "status", "--json"]).json();
    let worker = info
        .services
        .iter()
        .find(|service| service.name == "worker")
        .unwrap();
    assert_eq!(
        worker.state,
        ServiceState::Running,
        "stop leaves dependents running"
    );

    let started: ServicesOutput = fixture.stako(&["svc", "start", "web", "--json"]).json();
    assert_eq!(started.services[0].state, ServiceState::Running);
    let before = worker.pid;
    let restarted = fixture.stako(&["svc", "restart", "worker"]);
    restarted.ok();
    assert!(
        restarted.stderr.contains("Restarted worker"),
        "{}",
        restarted.stderr
    );
    let info: StackInfo = fixture.stako(&["svc", "status", "--json"]).json();
    let worker = info
        .services
        .iter()
        .find(|service| service.name == "worker")
        .unwrap();
    assert_eq!(worker.state, ServiceState::Running);
    assert_ne!(worker.pid, before);

    let unknown = fixture.stako(&["svc", "start", "nope"]);
    assert_eq!(unknown.code(), 2);
    assert!(unknown.stderr.contains("nope"), "{}", unknown.stderr);
    let help = fixture.stako(&["svc", "stop", "--help"]);
    help.ok();
    assert!(help.stdout.contains("keep running"), "{}", help.stdout);
}

#[test]
fn ls_filters_and_json() {
    let fixture = Fixture::new(SIMPLE);
    let other_dir = fixture.work.join("other");
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::write(
        other_dir.join("stako.yaml"),
        SIMPLE
            .replace("name: demo", "name: other")
            .replace("8000", "8100"),
    )
    .unwrap();
    fixture.up(&["--name", "alpha", "-l", "team=a", "--purpose", "first"]);
    let mut command = fixture.command_in(&other_dir, &["up", "--name", "beta", "-l", "team=b"]);
    command.env("STAKO_OWNER", "someone-else");
    fixture.output(command).ok();

    let all: StackList = fixture.stako(&["ls", "--json"]).json();
    let names: Vec<&str> = all.stacks.iter().map(|stack| stack.name.as_str()).collect();
    assert_eq!(names, ["alpha", "beta"]);
    assert_eq!(all.stacks[0].purpose.as_deref(), Some("first"));
    assert_eq!(all.stacks[1].owner, "someone-else");
    assert!(
        all.stacks
            .iter()
            .all(|stack| stack.state == StackState::Running)
    );

    let names = |args: &[&str]| -> Vec<String> {
        let list: StackList = fixture.stako(args).json();
        list.stacks.into_iter().map(|stack| stack.name).collect()
    };
    assert_eq!(names(&["ls", "--json", "--mine"]), ["alpha"]);
    assert_eq!(names(&["ls", "--json", "-l", "team=b"]), ["beta"]);
    assert!(names(&["ls", "--json", "-l", "team=c"]).is_empty());
    assert_eq!(names(&["ls", "--json", "--here"]), ["alpha"]);
    let here_other: StackList = fixture
        .output(fixture.command_in(&other_dir, &["ls", "--json", "--here"]))
        .json();
    assert_eq!(here_other.stacks.len(), 1);
    assert_eq!(here_other.stacks[0].name, "beta");

    let table = fixture.stako(&["ls"]);
    table.ok();
    let lines: Vec<&str> = table.stdout.lines().collect();
    assert!(lines[0].starts_with("NAME"), "{}", table.stdout);
    assert!(lines[0].contains("PURPOSE"));
    assert!(
        lines[1].starts_with("alpha") && lines[1].contains("first"),
        "{}",
        table.stdout
    );
    assert!(
        lines[2].starts_with("beta") && lines[2].contains("—"),
        "{}",
        table.stdout
    );
    let long = fixture.stako(&["ls", "--long"]);
    long.ok();
    assert!(long.stdout.contains("team=a"), "{}", long.stdout);
}

#[test]
fn validate_reports_problems_and_an_example() {
    let fixture = Fixture::new(SIMPLE);
    let valid = fixture.stako(&["validate"]);
    valid.ok();
    assert!(valid.stdout.contains("is valid"), "{}", valid.stdout);
    assert!(
        valid.stdout.contains("WEB_URL='http://127.0.0.1:"),
        "{}",
        valid.stdout
    );
    let json: ValidateOutput = fixture.stako(&["validate", "--json"]).json();
    assert!(json.valid);
    let example = json.example.unwrap();
    assert_eq!(example.stack.services.len(), 2);
    assert_eq!(example.ports.len(), 1);
    let only: ValidateOutput = fixture
        .stako(&["validate", "--json", "--profile", "web-only"])
        .json();
    assert_eq!(only.example.unwrap().stack.services.len(), 1);

    std::fs::write(
        fixture.work.join("stako.yaml"),
        "version: 1\nname: broken\nservices:\n  a:\n    run: sleep 1\n    after: [missing]\n    colour: blue\n",
    )
    .unwrap();
    let invalid = fixture.stako(&["validate"]);
    assert_eq!(invalid.code(), 1);
    assert!(invalid.stderr.contains("colour"), "{}", invalid.stderr);
    let json: ValidateOutput = fixture.stako(&["validate", "--json"]).json();
    assert!(!json.valid);
    assert!(!json.problems.is_empty());
}

#[test]
fn default_ports_refuse_a_taken_port() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let manifest = format!(
        "version: 1\nname: fixed\nservices:\n  web:\n    run: [sleep, \"300\"]\n    port: {port}\n"
    );
    let fixture = Fixture::new(&manifest);
    let refused = fixture.stako(&["up", "--default-ports", "--name", "fixed"]);
    assert_eq!(refused.code(), 1, "{refused:#?}");
    assert!(
        refused.stderr.contains(&port.to_string()),
        "{}",
        refused.stderr
    );
    assert!(
        refused.stderr.contains("default ports are taken"),
        "{}",
        refused.stderr
    );
    assert!(fixture.registry().stacks.is_empty());
    drop(listener);
    let up = fixture.up(&["--default-ports", "--name", "fixed"]);
    assert_eq!(up.ports[0].port, port);
}

#[test]
fn help_lists_every_command() {
    let fixture = Fixture::new(SIMPLE);
    let help = fixture.stako(&["--help"]);
    help.ok();
    for command in [
        "up", "run", "ls", "prune", "validate", "status", "exec", "env", "logs", "restart", "stop",
        "start", "down",
    ] {
        assert!(
            help.stdout.contains(&format!("  {command} ")),
            "{command}: {}",
            help.stdout
        );
    }
    assert!(!help.stdout.contains("__supervise"));
}
