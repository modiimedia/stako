use std::time::{Duration, Instant};

use stako_state::{ProcessRecords, is_crashed};
use stako_supervisor::ServiceState;

use crate::support::{Fixture, eventually, process_exists};

fn graceful(name: &str) -> String {
    format!(
        "[sh, -c, \"trap 'echo stop-{name} >> stops; exit 0' TERM; echo trapped; while true; do sleep 0.1; done\"]\n    health: {{ log: trapped, interval: 100ms }}"
    )
}

#[test]
fn shutdown_stops_everything_in_reverse_dependency_order() {
    let fixture = Fixture::new();
    let yaml = format!(
        r#"
version: 1
name: shutdown
services:
  a:
    run: {a}
  b:
    run: {b}
    after: [a]
  c:
    run: {c}
    after: {{ b: started }}
  stubborn:
    run: [sh, -c, "trap '' TERM; echo ignoring; exec sleep 1000"]
    health: {{ log: ignoring, interval: 100ms }}
    stop: {{ timeout: 1s }}
"#,
        a = graceful("a"),
        b = graceful("b"),
        c = graceful("c"),
    );
    let mut stack = fixture.launch(&yaml);
    stack.ready();
    let stubborn = stack.service("stubborn").pid.unwrap() as i32;
    let socket = stack.paths.socket_path(&stack.id).unwrap();
    assert!(socket.exists());

    let started = Instant::now();
    let services = stack.client().shutdown().unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(6), "{elapsed:?}");
    assert!(elapsed >= Duration::from_millis(900), "{elapsed:?}");
    assert!(
        services
            .iter()
            .all(|service| service.state == ServiceState::Stopped && service.pid.is_none())
    );
    assert_eq!(fixture.read("stops"), "stop-c\nstop-b\nstop-a\n");
    assert!(stack.service_log("stubborn").contains("sending SIGKILL"));
    assert!(!process_exists(stubborn));

    let status = stack
        .wait_exit(Duration::from_secs(5))
        .expect("the supervisor exits");
    assert!(status.success());
    assert!(eventually(Duration::from_secs(5), || is_crashed(
        &stack.paths,
        &stack.id
    )
    .unwrap()));
    assert!(!socket.exists());
    assert!(
        ProcessRecords::load(&stack.paths, &stack.id)
            .unwrap()
            .processes
            .is_empty()
    );
}

#[test]
fn sigterm_shuts_the_supervisor_down() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(&format!(
        r#"
version: 1
name: sigterm
services:
  a:
    run: {a}
"#,
        a = graceful("a"),
    ));
    stack.ready();
    let pid = stack.service("a").pid.unwrap() as i32;
    unsafe { libc::kill(stack.supervisor_pid(), libc::SIGTERM) };
    let status = stack
        .wait_exit(Duration::from_secs(10))
        .expect("the supervisor exits");
    assert!(status.success());
    assert_eq!(fixture.read("stops"), "stop-a\n");
    assert!(!process_exists(pid));
}
