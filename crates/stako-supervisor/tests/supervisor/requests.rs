use std::time::Duration;

use stako_supervisor::{ClientError, ErrorKind, ServiceState};

use crate::support::{Fixture, eventually, process_exists};

#[test]
fn services_can_be_stopped_started_and_restarted() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: requests
services:
  api:
    run: [sh, -c, "echo started >> runs; echo started; exec sleep 1000"]
    health: { log: started, interval: 100ms }
"#,
    );
    stack.ready();
    let first = stack.service("api").pid.unwrap() as i32;

    let stopped = stack.client().stop(&["api".to_owned()]).unwrap();
    assert_eq!(stopped[0].state, ServiceState::Stopped);
    assert!(eventually(Duration::from_secs(5), || !process_exists(
        first
    )));

    let started = stack.client().start(&["api".to_owned()]).unwrap();
    assert_eq!(started[0].state, ServiceState::Running);
    let second = started[0].pid.unwrap() as i32;
    assert_ne!(second, first);

    let restarted = stack.client().restart(&["api".to_owned()]).unwrap();
    assert_eq!(restarted[0].state, ServiceState::Running);
    assert_ne!(restarted[0].pid.unwrap() as i32, second);
    assert_eq!(fixture.read("runs").lines().count(), 3);

    let error = stack.client().start(&["nope".to_owned()]).unwrap_err();
    assert_eq!(error.kind(), Some(ErrorKind::UnknownService));
    assert!(matches!(error, ClientError::Rejected(_)));
}

#[test]
fn follow_logs_streams_new_lines() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: follow
services:
  ticker:
    run: [sh, -c, "while true; do echo tick; sleep 0.1; done"]
  quiet:
    run: [sh, -c, "while true; do echo other; sleep 0.1; done"]
"#,
    );
    stack.ready();
    let mut follower = stack.client().follow_logs(&["ticker".to_owned()]).unwrap();
    follower.set_timeout(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(follower.services(), ["ticker"]);
    for _ in 0..3 {
        let line = follower.next_line().unwrap().unwrap();
        assert_eq!(line.service, "ticker");
        assert_eq!(line.line, "tick");
        assert!(line.time.ends_with('Z'));
    }
}
