use std::thread;
use std::time::{Duration, Instant};

use stako_state::StackState;
use stako_supervisor::ServiceState;

use crate::support::{Fixture, eventually};

#[test]
fn crashed_services_restart_with_backoff() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: crashy
services:
  api:
    run: [sh, -c, "echo run >> runs; exit 1"]
"#,
    );
    let started = Instant::now();
    stack.ready();
    assert!(
        eventually(Duration::from_secs(10), || {
            let api = stack.service("api");
            api.restarts == 2 && api.state == ServiceState::Restarting
        }),
        "{:?}",
        stack.service("api")
    );
    assert!(
        started.elapsed() >= Duration::from_millis(2500),
        "the backoff was too short"
    );
    assert!(eventually(Duration::from_secs(2), || fixture
        .read("runs")
        .lines()
        .count()
        == 3));
    let api = stack.service("api");
    assert_eq!(api.restarts, 2);
    assert_eq!(api.last_exit.unwrap().code, Some(1));
    assert_eq!(api.state, ServiceState::Restarting);
    assert!(api.message.unwrap().contains("restarting in 4s"));
    assert_eq!(stack.status().state, StackState::Degraded);
}

#[test]
fn restart_never_leaves_an_exited_service_alone() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: never
services:
  api:
    run: [sh, -c, "echo run >> runs; sleep 0.2; exit 4"]
    restart: never
"#,
    );
    stack.ready();
    let api = stack.wait_for_state("api", ServiceState::Exited, Duration::from_secs(5));
    assert_eq!(api.restarts, 0);
    assert_eq!(api.last_exit.unwrap().code, Some(4));
    assert_eq!(api.pid, None);
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(fixture.read("runs").lines().count(), 1);
    assert_eq!(stack.service("api").state, ServiceState::Exited);
    assert_eq!(stack.status().state, StackState::Degraded);
}
