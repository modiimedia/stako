use std::time::Duration;

use crate::SIMPLE;
use crate::support::{Fixture, eventually, process_exists};

#[test]
fn run_exits_with_the_commands_code_and_removes_the_stack() {
    let fixture = Fixture::new(SIMPLE);
    let ok = fixture.stako(&[
        "run",
        "--purpose",
        "unit tests",
        "--",
        "sh",
        "-c",
        "echo \"in $STAKO_STACK with $GREETING\"",
    ]);
    ok.ok();
    assert!(ok.stdout.starts_with("in demo-"), "{}", ok.stdout);
    assert!(ok.stdout.contains("with hello world"));
    assert!(ok.stderr.contains("Removed stack demo-"), "{}", ok.stderr);
    assert!(fixture.registry().stacks.is_empty());

    let failed = fixture.stako(&["run", "--", "sh", "-c", "exit 7"]);
    assert_eq!(failed.code(), 7, "{failed:#?}");
    assert!(fixture.registry().stacks.is_empty());

    let missing = fixture.stako(&["run", "--", "no-such-command-anywhere"]);
    assert_eq!(missing.code(), 127, "{missing:#?}");
    assert!(fixture.registry().stacks.is_empty());

    let profile = fixture.stako(&[
        "run",
        "--profile",
        "web-only",
        "--",
        env!("CARGO_BIN_EXE_stako"),
        "status",
    ]);
    profile.ok();
    assert!(profile.stdout.contains("web "), "{}", profile.stdout);
    assert!(!profile.stdout.contains("worker"), "{}", profile.stdout);
}

#[test]
fn run_keep_leaves_a_failed_stack() {
    let fixture = Fixture::new(SIMPLE);
    let kept = fixture.stako(&["run", "--keep", "--", "sh", "-c", "exit 3"]);
    assert_eq!(kept.code(), 3);
    assert!(kept.stderr.contains("keeping stack"), "{}", kept.stderr);
    let stacks = fixture.registry().stacks;
    assert_eq!(stacks.len(), 1);
    fixture.stako(&[&stacks[0].name, "status"]).ok();
    fixture.stako(&[&stacks[0].name, "down"]).ok();

    let passed = fixture.stako(&["run", "--keep", "--", "true"]);
    passed.ok();
    assert!(fixture.registry().stacks.is_empty());
}

#[test]
fn run_fails_without_running_the_command_when_the_stack_fails() {
    let manifest = r#"version: 1
name: bad
services:
  setup:
    kind: task
    run: ["sh", "-c", "echo setup broke; exit 1"]
"#;
    let fixture = Fixture::new(manifest);
    let marker = fixture.work.join("ran");
    let failed = fixture.stako(&["run", "--", "touch", marker.to_str().unwrap()]);
    assert_eq!(failed.code(), 125, "{failed:#?}");
    assert!(failed.stderr.contains("setup broke"), "{}", failed.stderr);
    assert!(!marker.exists());
    assert!(fixture.registry().stacks.is_empty());

    let kept = fixture.stako(&["run", "--keep", "--", "true"]);
    assert_eq!(kept.code(), 125);
    assert_eq!(fixture.registry().stacks.len(), 1);
}

#[test]
fn an_interrupted_run_forwards_the_signal_and_removes_the_stack() {
    let fixture = Fixture::new(SIMPLE);
    let pid_file = fixture.work.join("child.pid");
    let script = format!(
        "echo $$ > {}; trap 'echo got INT; exit 42' INT; while true; do sleep 0.1; done",
        pid_file.display()
    );
    let run = fixture.spawn(fixture.command(&["run", "--", "sh", "-c", &script]));
    assert!(eventually(Duration::from_secs(20), || pid_file.exists()
        && std::fs::read_to_string(&pid_file)
            .is_ok_and(|text| text.ends_with('\n'))));
    let child: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let stack = fixture.registry().stacks[0].clone();
    unsafe {
        libc::kill(run.pid(), libc::SIGINT);
    }
    let output = run.wait_with_timeout(Duration::from_secs(30));
    assert_eq!(output.code(), 42, "{output:#?}");
    assert!(output.stdout.contains("got INT"), "{output:#?}");
    assert!(!process_exists(child));
    assert!(fixture.entry(&stack.name).is_none());
}
