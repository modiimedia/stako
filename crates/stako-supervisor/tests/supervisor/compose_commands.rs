use std::fs;
use std::time::{Duration, Instant};

use stako_supervisor::ServiceState;

use crate::support::{Fixture, Stack, eventually, process_exists};

const FAKE_COMPOSE: &str = r#"
compose:
  file: compose.yml
  command:
    - sh
    - -c
    - |
      sub=
      for word in "$@"; do
        case "$word" in
          --no-start) sub=prepare ;;
          up|stop) [ -z "$sub" ] && sub=$word ;;
        esac
      done
      env | grep '^COMPOSE_' | sort > "compose-$sub.env"
      echo "$*" >> compose-calls
      case "$sub" in
        up) exec sleep 1000 ;;
        stop)
          if [ -f stop-fails ]; then
            echo 'cannot stop: broken file' >&2
            exit 5
          fi
          ;;
      esac
    - fake-compose
"#;

const SERVICES: &str = r#"
services:
  db:
    compose: db
    health:
      cmd: [sh, -c, "env | grep '^COMPOSE_' | sort > health.env"]
      interval: 100ms
  app:
    run: [sh, -c, "env | grep '^COMPOSE_' | sort > run.env; exec sleep 1000"]
  migrate:
    kind: task
    run: [sh, -c, "env | grep '^COMPOSE_' | sort > task.env"]
"#;

fn inherited() -> Vec<(String, String)> {
    [
        ("COMPOSE_PROFILES", "leaked"),
        ("COMPOSE_ENV_FILES", "/nonexistent/.env"),
        ("COMPOSE_PATH_SEPARATOR", ";"),
        ("COMPOSE_FILE", "/elsewhere/compose.yml"),
        ("COMPOSE_PROJECT_NAME", "elsewhere"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect()
}

fn launch_fake_compose(fixture: &mut Fixture) -> Stack {
    fixture.env = inherited();
    let mut stack = fixture.launch(&format!("version: 1\nname: fake\n{FAKE_COMPOSE}{SERVICES}"));
    stack.ready();
    stack
}

fn read_when_written(fixture: &Fixture, name: &str) -> String {
    assert!(
        eventually(Duration::from_secs(5), || !fixture.read(name).is_empty()),
        "{name} was never written"
    );
    fixture.read(name)
}

fn stop_db(stack: &Stack) -> Duration {
    let began = Instant::now();
    stack.client().stop(&["db".to_owned()]).unwrap();
    let took = began.elapsed();
    assert_eq!(stack.service("db").state, ServiceState::Stopped);
    took
}

#[test]
fn every_process_of_a_compose_stack_drops_inherited_compose_variables() {
    let mut fixture = Fixture::new();
    let stack = launch_fake_compose(&mut fixture);
    let pid = stack.service("db").pid.unwrap() as i32;
    let took = stop_db(&stack);

    let expected = format!(
        "COMPOSE_FILE={}\nCOMPOSE_PROJECT_NAME=stako-{}\n",
        fixture.file("compose.yml").display(),
        stack.id
    );
    for name in [
        "compose-prepare.env",
        "compose-up.env",
        "compose-stop.env",
        "health.env",
        "run.env",
        "task.env",
    ] {
        assert_eq!(read_when_written(&fixture, name), expected, "{name}");
    }
    let calls = fixture.read("compose-calls");
    assert!(calls.contains(" up --no-start --no-deps db\n"), "{calls}");

    let log = stack.service_log("db");
    assert!(
        log.contains("after the stop command finished; sending SIGTERM"),
        "{log}"
    );
    assert!(
        took < Duration::from_secs(6),
        "stopping took {took:?}\n{log}"
    );
    assert!(eventually(Duration::from_secs(5), || !process_exists(pid)));
}

#[test]
fn a_failing_stop_command_falls_back_to_sigterm() {
    let mut fixture = Fixture::new();
    let stack = launch_fake_compose(&mut fixture);
    let pid = stack.service("db").pid.unwrap() as i32;
    fs::write(fixture.file("stop-fails"), "").unwrap();
    let took = stop_db(&stack);

    let log = stack.service_log("db");
    assert!(
        log.contains("stop command: cannot stop: broken file"),
        "{log}"
    );
    assert!(
        log.contains("the stop command exited with status 5; sending SIGTERM"),
        "{log}"
    );
    assert!(
        took < Duration::from_secs(4),
        "stopping took {took:?}\n{log}"
    );
    assert!(eventually(Duration::from_secs(5), || !process_exists(pid)));
}

#[test]
fn a_stack_without_compose_keeps_inherited_compose_variables() {
    let mut fixture = Fixture::new();
    fixture.env = inherited();
    let mut stack = fixture.launch(
        r#"
version: 1
name: plain
services:
  app:
    run: [sh, -c, "env | grep '^COMPOSE_PROFILES=' > run.env; exec sleep 1000"]
"#,
    );
    stack.ready();
    assert_eq!(
        read_when_written(&fixture, "run.env"),
        "COMPOSE_PROFILES=leaked\n"
    );
}
