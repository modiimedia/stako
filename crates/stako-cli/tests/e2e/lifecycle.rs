use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::time::Duration;

use stako_cli::output::{PruneOutput, StackInfo, UpOutput};
use stako_state::{ProcessRecords, StackState};

use crate::SIMPLE;
use crate::support::{Fixture, eventually, listener_command, process_exists};

fn http_get(port: u16) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("the service listens");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let expected = port.to_string();
    let mut response = Vec::new();
    let mut buffer = [0u8; 1024];
    while !response.ends_with(expected.as_bytes()) {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => response.extend_from_slice(&buffer[..read]),
        }
    }
    String::from_utf8_lossy(&response).into_owned()
}

#[test]
fn two_stacks_of_one_manifest_run_side_by_side() {
    let manifest = format!(
        r#"version: 1
name: http
services:
  api:
    run: {}
    port: 4000
    url: "http://127.0.0.1:{{{{ self.port }}}}"
    env: {{ STAKO_TEST_LISTEN: "{{{{ self.port }}}}" }}
    health: {{ http: / }}
"#,
        listener_command()
    );
    let fixture = Fixture::new(&manifest);
    let first = fixture.up(&["--name", "first"]);
    let second = fixture.up(&["--name", "second"]);
    let first_port = first.ports[0].port;
    let second_port = second.ports[0].port;
    assert_ne!(first_port, second_port);
    assert!(http_get(first_port).ends_with(&first_port.to_string()));
    assert!(http_get(second_port).ends_with(&second_port.to_string()));
    fixture.stako(&["first", "down"]).ok();
    assert!(http_get(second_port).ends_with(&second_port.to_string()));
    assert!(TcpStream::connect(("127.0.0.1", first_port)).is_err());
    fixture.stako(&["second", "down"]).ok();
}

#[test]
fn a_failed_up_prints_the_log_and_keeps_the_stack() {
    let manifest = r#"version: 1
name: failing
services:
  db:
    run: ["sh", "-c", "echo db ready; exec sleep 300"]
    health: { log: "db ready" }
  migrate:
    kind: task
    run: ["sh", "-c", "echo applying 001; echo 'relation users already exists' >&2; exit 3"]
    after: [db]
  api:
    run: ["sleep", "300"]
    after: [migrate]
"#;
    let fixture = Fixture::new(manifest);
    let failed = fixture.stako(&["up", "--name", "broken"]);
    assert_eq!(failed.code(), 1, "{failed:#?}");
    assert!(
        failed.stderr.contains("service `migrate` failed"),
        "{}",
        failed.stderr
    );
    assert!(failed.stderr.contains("Last "), "{}", failed.stderr);
    assert!(
        failed.stderr.contains("relation users already exists"),
        "{}",
        failed.stderr
    );
    assert!(
        failed.stderr.contains("stako broken down"),
        "{}",
        failed.stderr
    );
    let info: StackInfo = fixture.stako(&["broken", "status", "--json"]).json();
    assert_eq!(info.state, StackState::Degraded);
    fixture.stako(&["broken", "down"]).ok();

    let json = fixture.stako(&["up", "--json", "--name", "broken-json"]);
    assert_eq!(json.code(), 1);
    let output: UpOutput = json.json();
    let failure = output.failure.expect("a failure");
    assert_eq!(failure.service.as_deref(), Some("migrate"));
    assert!(failure.log.iter().any(|line| line.contains("applying 001")));
}

#[test]
fn prune_cleans_up_a_stack_whose_supervisor_was_killed() {
    let fixture = Fixture::new(SIMPLE);
    let up = fixture.up(&["--name", "victim"]);
    let supervisor = fixture.supervisor_pid(&up.id).expect("a supervisor");
    let records = ProcessRecords::load(&fixture.paths, &up.id).unwrap();
    let pids: Vec<i32> = records
        .processes
        .iter()
        .map(|record| record.leader_pid)
        .collect();
    assert_eq!(pids.len(), 2);
    unsafe {
        libc::kill(supervisor, libc::SIGKILL);
    }
    assert!(eventually(Duration::from_secs(5), || {
        let info: StackInfo = fixture.stako(&["victim", "status", "--json"]).json();
        info.state == StackState::Crashed
    }));
    assert!(pids.iter().all(|pid| process_exists(*pid)));
    let ls = fixture.stako(&["ls"]);
    assert!(ls.stdout.contains("crashed"), "{}", ls.stdout);

    let dry: PruneOutput = fixture.stako(&["prune", "--dry-run", "--json"]).json();
    assert!(dry.dry_run);
    assert_eq!(dry.stacks.len(), 1);
    assert!(!dry.stacks[0].removed);
    assert!(fixture.entry("victim").is_some());

    let pruned = fixture.stako(&["prune"]);
    pruned.ok();
    assert!(
        pruned.stdout.contains("Removed victim (crashed"),
        "{}",
        pruned.stdout
    );
    assert!(fixture.entry("victim").is_none());
    assert!(eventually(Duration::from_secs(5), || {
        pids.iter().all(|pid| !process_exists(*pid))
    }));
}

#[test]
fn down_cleans_up_a_crashed_stack() {
    let fixture = Fixture::new(SIMPLE);
    let up = fixture.up(&["--name", "crashy"]);
    let supervisor = fixture.supervisor_pid(&up.id).expect("a supervisor");
    let pids: Vec<i32> = ProcessRecords::load(&fixture.paths, &up.id)
        .unwrap()
        .processes
        .iter()
        .map(|record| record.leader_pid)
        .collect();
    unsafe {
        libc::kill(supervisor, libc::SIGKILL);
    }
    fixture.wait_until_crashed(&up.id);
    fixture.stako(&["crashy", "down"]).ok();
    assert!(fixture.entry("crashy").is_none());
    assert!(eventually(Duration::from_secs(5), || {
        pids.iter().all(|pid| !process_exists(*pid))
    }));
}

#[test]
fn prune_keeps_to_its_owner_and_idle_rules() {
    let fixture = Fixture::new(SIMPLE);
    let mine = fixture.up(&["--name", "mine"]);
    let mut command = fixture.command(&["up", "--name", "theirs"]);
    command.env("STAKO_OWNER", "someone-else");
    fixture.output(command).ok();
    let theirs = fixture.entry("theirs").unwrap();
    for id in [&mine.id, &theirs.id] {
        let pid = fixture.supervisor_pid(id).unwrap();
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
        fixture.wait_until_crashed(id);
    }
    let pruned: PruneOutput = fixture.stako(&["prune", "--json"]).json();
    let names: Vec<&str> = pruned
        .stacks
        .iter()
        .map(|stack| stack.name.as_str())
        .collect();
    assert_eq!(names, ["mine"]);
    assert!(fixture.entry("theirs").is_some());
    let pruned: PruneOutput = fixture.stako(&["prune", "--json", "--all-owners"]).json();
    assert_eq!(pruned.stacks.len(), 1);
    assert_eq!(pruned.stacks[0].name, "theirs");
    assert!(pruned.stacks[0].removed);

    fixture.up(&["--name", "idle"]);
    let entry = fixture.entry("idle").unwrap();
    stako_state::record_activity_at(
        &fixture.paths,
        &entry.id,
        std::time::SystemTime::now() - Duration::from_secs(7500),
    )
    .unwrap();
    let kept: PruneOutput = fixture.stako(&["prune", "--json", "--idle", "3h"]).json();
    assert!(kept.stacks.is_empty());
    let pruned = fixture.stako(&["prune", "--idle", "1h"]);
    pruned.ok();
    assert!(
        pruned.stdout.contains("Removed idle (idle for 2h"),
        "{}",
        pruned.stdout
    );
    assert!(fixture.entry("idle").is_none());
}

#[test]
fn an_interrupted_up_removes_its_stack() {
    let manifest = r#"version: 1
name: slow
services:
  slow:
    run: ["sleep", "300"]
    health: { log: "never printed", timeout: 60s }
"#;
    let fixture = Fixture::new(manifest);
    let up = fixture.spawn(fixture.command(&["up", "--name", "slow"]));
    assert!(eventually(Duration::from_secs(10), || {
        fixture
            .entry("slow")
            .and_then(|entry| fixture.supervisor_pid(&entry.id))
            .is_some()
    }));
    unsafe {
        libc::kill(up.pid(), libc::SIGINT);
    }
    let output = up.wait_with_timeout(Duration::from_secs(30));
    assert_eq!(output.code(), 130, "{output:#?}");
    assert!(output.stderr.contains("interrupted"), "{}", output.stderr);
    assert!(fixture.entry("slow").is_none());
}

#[test]
fn an_up_interrupted_at_any_moment_leaves_no_stack() {
    let manifest = r#"version: 1
name: slow
services:
  slow:
    run: ["sleep", "300"]
    health: { log: "never printed", timeout: 60s }
"#;
    let fixture = Fixture::new(manifest);
    for (round, delay) in [0u64, 2, 5, 10, 20, 35, 50, 80, 120, 200]
        .into_iter()
        .enumerate()
    {
        let signal = if round % 2 == 0 {
            libc::SIGINT
        } else {
            libc::SIGTERM
        };
        let up = fixture.spawn(fixture.command(&["up"]));
        std::thread::sleep(Duration::from_millis(delay));
        unsafe {
            libc::kill(up.pid(), signal);
        }
        let output = up.wait_with_timeout(Duration::from_secs(30));
        let by_signal = output.status.signal() == Some(signal);
        assert!(
            by_signal || output.code() == 128 + signal,
            "round {round}: {output:#?}"
        );
        let stacks = fixture.registry().stacks;
        assert!(
            stacks.is_empty(),
            "round {round} left {stacks:#?}\n{output:#?}"
        );
    }
    let stacks_dir = fixture.paths.stacks_dir();
    let left: Vec<_> = std::fs::read_dir(&stacks_dir)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:#?}");
}

#[cfg(target_os = "linux")]
#[test]
fn the_supervisor_and_services_get_signals_unblocked() {
    let fixture = Fixture::new(SIMPLE);
    let up = fixture.up(&["--name", "masks"]);
    let supervisor = fixture.supervisor_pid(&up.id).expect("a supervisor");
    let mut pids = vec![supervisor];
    pids.extend(
        ProcessRecords::load(&fixture.paths, &up.id)
            .unwrap()
            .processes
            .iter()
            .map(|record| record.leader_pid),
    );
    for pid in pids {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        let blocked = status
            .lines()
            .find_map(|line| line.strip_prefix("SigBlk:"))
            .unwrap()
            .trim();
        assert_eq!(u64::from_str_radix(blocked, 16).unwrap(), 0, "pid {pid}");
    }
}

#[test]
fn an_ignored_signal_stays_ignored() {
    let manifest = r#"version: 1
name: slow
services:
  slow:
    run: ["sleep", "300"]
    health: { log: "never printed", timeout: 60s }
"#;
    let fixture = Fixture::new(manifest);
    let mut command = fixture.command(&["up", "--name", "nohup"]);
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }
    let up = fixture.spawn(command);
    assert!(eventually(Duration::from_secs(10), || {
        fixture
            .entry("nohup")
            .and_then(|entry| fixture.supervisor_pid(&entry.id))
            .is_some()
    }));
    unsafe {
        libc::kill(up.pid(), libc::SIGHUP);
    }
    std::thread::sleep(Duration::from_millis(500));
    assert!(process_exists(up.pid()));
    assert!(fixture.entry("nohup").is_some());
    unsafe {
        libc::kill(up.pid(), libc::SIGTERM);
    }
    let output = up.wait_with_timeout(Duration::from_secs(30));
    assert_eq!(output.code(), 128 + libc::SIGTERM, "{output:#?}");
    assert!(fixture.entry("nohup").is_none());
}
