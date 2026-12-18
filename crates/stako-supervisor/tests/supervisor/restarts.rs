use std::thread;
use std::time::{Duration, SystemTime};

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
    run: [sh, -c, "exit 1"]
"#,
    );
    stack.ready();
    let mut last = None;
    let restarting = eventually(Duration::from_secs(60), || {
        let api = stack.service("api");
        let done = api.restarts >= 2
            && api.state == ServiceState::Restarting
            && process_starts(&stack.service_log("api")).len() > api.restarts as usize;
        last = Some(api);
        done
    });
    let api = last.unwrap();
    assert!(restarting, "{api:?}");
    assert_eq!(api.last_exit.unwrap().code, Some(1));
    let next = Duration::from_secs(1 << api.restarts.min(5)).min(Duration::from_secs(30));
    let message = api.message.unwrap();
    assert!(
        message.contains(&format!("restarting in {}s", next.as_secs())),
        "{message}"
    );
    assert_eq!(stack.status().state, StackState::Degraded);

    let starts = process_starts(&stack.service_log("api"));
    for (n, pair) in starts.windows(2).take(2).enumerate() {
        let gap = pair[1].duration_since(pair[0]).unwrap();
        let backoff = Duration::from_secs(1 << n);
        assert!(
            gap >= backoff - Duration::from_millis(50),
            "restart {} came {gap:?} after the previous start, before its {backoff:?} backoff",
            n + 1
        );
    }
}

fn process_starts(log: &str) -> Vec<SystemTime> {
    log.lines()
        .filter_map(|line| line.split_once(" [stako] started process "))
        .map(|(stamp, _)| humantime::parse_rfc3339(stamp).unwrap())
        .collect()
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
