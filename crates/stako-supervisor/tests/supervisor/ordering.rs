use std::time::Duration;

use stako_supervisor::{ServiceState, StartupError, StartupEvent};

use crate::support::{Fixture, eventually, lines};

#[test]
fn services_start_once_their_after_conditions_hold() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: order
services:
  c:
    run: [sh, -c, "echo c >> order; echo c-up; exec sleep 1000"]
    after: { b: started }
    health: { log: c-up, interval: 100ms }
  b:
    run: [sh, -c, "echo b >> order; sleep 1; echo b-up >> order; echo up; exec sleep 1000"]
    after: [a]
    health: { log: "^up$", interval: 100ms }
  a:
    run: [sh, -c, "sleep 0.3; echo a >> order; echo ready; exec sleep 1000"]
    health: { log: ready, interval: 100ms }
"#,
    );
    stack.ready();
    let order = fixture.read("order");
    let order = lines(&order);
    assert_eq!(order.len(), 4, "{order:?}");
    assert_eq!(order[0], "a");
    let mut middle = order[1..3].to_vec();
    middle.sort();
    assert_eq!(middle, ["b", "c"]);
    assert_eq!(order[3], "b-up");
    let status = stack.status();
    assert_eq!(status.state, stako_state::StackState::Running);
    assert!(
        status
            .services
            .iter()
            .all(|service| service.state == ServiceState::Running && service.pid.is_some())
    );
    stack.client().shutdown().unwrap();
    assert!(stack.wait_exit(Duration::from_secs(10)).is_some());
}

#[test]
fn a_completed_task_lets_dependents_start() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: tasks
services:
  migrate:
    kind: task
    run: [sh, -c, "sleep 0.3; echo migrated >> order"]
  api:
    run: [sh, -c, "echo api >> order; exec sleep 1000"]
    after: [migrate]
"#,
    );
    stack.ready();
    assert!(eventually(Duration::from_secs(5), || fixture.read("order")
        == "migrated\napi\n"));
    let migrate = stack.service("migrate");
    assert_eq!(migrate.state, ServiceState::Completed);
    assert_eq!(migrate.last_exit.unwrap().code, Some(0));
    assert_eq!(migrate.pid, None);
    assert_eq!(stack.service("api").state, ServiceState::Running);
    assert_eq!(stack.status().state, stako_state::StackState::Running);
}

#[test]
fn a_failing_task_stops_up_and_blocks_what_waits_on_it() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: tasks
services:
  migrate:
    kind: task
    run: [sh, -c, "echo broken; exit 3"]
  api:
    run: [sh, -c, "echo api >> order; exec sleep 1000"]
    after: [migrate]
  web:
    run: [sh, -c, "echo web >> order; exec sleep 1000"]
    after: { api: started }
"#,
    );
    let error = stack.wait_ready().unwrap_err();
    let StartupError::Failed { service, message } = &error else {
        panic!("unexpected error {error}");
    };
    assert_eq!(service.as_deref(), Some("migrate"));
    assert!(message.contains("status 3"), "{message}");
    assert!(stack.events.iter().any(|event| matches!(
        event,
        StartupEvent::Service { service, state: ServiceState::Failed, .. } if service == "migrate"
    )));
    let status = stack.status();
    assert_eq!(status.state, stako_state::StackState::Degraded);
    let state = |name: &str| {
        status
            .services
            .iter()
            .find(|service| service.name == name)
            .unwrap()
            .clone()
    };
    assert_eq!(state("migrate").state, ServiceState::Failed);
    let api = stack.wait_for_state("api", ServiceState::Blocked, Duration::from_secs(5));
    assert!(api.message.unwrap().contains("migrate"));
    stack.wait_for_state("web", ServiceState::Blocked, Duration::from_secs(5));
    assert_eq!(fixture.read("order"), "");
    assert!(stack.service_log("migrate").contains(" broken\n"));
}

#[test]
fn a_dependency_whose_health_check_fails_stops_up() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: failing
services:
  db:
    run: [sleep, "1000"]
    health: { cmd: [sh, -c, "exit 1"], interval: 100ms, timeout: 1s }
  api:
    run: [sh, -c, "echo api >> order; exec sleep 1000"]
    after: [db]
"#,
    );
    let error = stack.wait_ready().unwrap_err();
    let StartupError::Failed { service, message } = &error else {
        panic!("unexpected error {error}");
    };
    assert_eq!(service.as_deref(), Some("db"));
    assert!(message.contains("did not pass within 1s"), "{message}");
    let db = stack.service("db");
    assert_eq!(db.state, ServiceState::Failed);
    assert_eq!(db.health, stako_supervisor::HealthState::Failed);
    assert_eq!(db.pid, None);
    stack.wait_for_state("api", ServiceState::Blocked, Duration::from_secs(5));
    assert_eq!(fixture.read("order"), "");
}

#[test]
fn a_service_that_never_restarts_and_exits_before_it_is_ready_stops_up() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: never
services:
  db:
    run: [sh, -c, "exit 2"]
    restart: never
    health: { log: never-printed }
"#,
    );
    let error = stack.wait_ready().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("exited with status 2 before it was ready"),
        "{error}"
    );
    assert_eq!(stack.service("db").restarts, 0);
}
