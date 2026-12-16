use std::collections::BTreeMap;
use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use stako_supervisor::{HealthState, ServiceState, StartupError};

use crate::support::{Fixture, HttpServer, Reply, ReservedPort, eventually, process_exists};

fn http_manifest(health: &str) -> String {
    format!(
        r#"
version: 1
name: http
services:
  api:
    run: [sleep, "1000"]
    port: 8080
    url: "http://127.0.0.1:{{{{ self.port }}}}"
    health: {health}
"#
    )
}

fn api_port(port: u16) -> BTreeMap<(&'static str, &'static str), u16> {
    BTreeMap::from([(("api", "main"), port)])
}

#[test]
fn http_checks_wait_for_a_success_status() {
    let server = HttpServer::start(|index| {
        if index < 2 {
            Reply::Status(503)
        } else {
            Reply::Status(200)
        }
    });
    let fixture = Fixture::new();
    let mut stack = fixture.launch_with(
        &http_manifest("{ http: /healthz, interval: 100ms }"),
        &api_port(server.port),
    );
    stack.ready();
    let requests = server.requests.lock().unwrap().clone();
    assert!(requests.len() >= 3, "{requests:?}");
    assert!(
        requests[0].starts_with("GET /healthz HTTP/1.1\r\n"),
        "{}",
        requests[0]
    );
    let api = stack.service("api");
    assert_eq!(api.health, HealthState::Passed);
    assert_eq!(api.state, ServiceState::Running);
}

#[test]
fn http_checks_send_the_request_and_apply_expect() {
    let server = HttpServer::start(|_| Reply::Status(302));
    let fixture = Fixture::new();
    let mut stack = fixture.launch_with(
        &http_manifest(
            r#"
      http:
        path: /graphql
        method: POST
        headers:
          Content-Type: application/json
          X-Probe: "yes"
        body: '{"query":"{ __typename }"}'
        expect: [204, 302]
      interval: 100ms"#,
        ),
        &api_port(server.port),
    );
    stack.ready();
    let request = server.requests.lock().unwrap()[0].clone();
    assert!(
        request.starts_with("POST /graphql HTTP/1.1\r\n"),
        "{request}"
    );
    assert!(request.contains("X-Probe: yes\r\n"), "{request}");
    assert!(
        request.contains("Content-Type: application/json\r\n"),
        "{request}"
    );
    assert!(
        request.ends_with("\r\n\r\n{\"query\":\"{ __typename }\"}"),
        "{request}"
    );
}

#[test]
fn http_checks_do_not_follow_redirects() {
    let server = HttpServer::start(|_| Reply::Status(302));
    let fixture = Fixture::new();
    let mut stack = fixture.launch_with(
        &http_manifest("{ http: /, interval: 100ms, timeout: 1s }"),
        &api_port(server.port),
    );
    let error = stack.wait_ready().unwrap_err();
    assert!(error.to_string().contains("returned status 302"), "{error}");
    assert!(
        server
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.starts_with("GET / "))
    );
}

#[test]
fn an_http_attempt_that_hangs_is_cut_off() {
    let server = HttpServer::start(|index| {
        if index == 0 {
            Reply::Hang
        } else {
            Reply::Status(200)
        }
    });
    let fixture = Fixture::new();
    let started = Instant::now();
    let mut stack = fixture.launch_with(
        &http_manifest("{ http: /, interval: 100ms, timeout: 20s }"),
        &api_port(server.port),
    );
    stack.ready();
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(4500) && elapsed < Duration::from_secs(12),
        "{elapsed:?}"
    );
}

#[test]
fn tcp_checks_wait_for_a_listener() {
    let reserved = ReservedPort::new();
    let port = reserved.port;
    let fixture = Fixture::new();
    let opener = thread::spawn(move || {
        thread::sleep(Duration::from_millis(700));
        let listener = reserved.listen();
        let _ = listener.accept();
    });
    let started = Instant::now();
    let mut stack = fixture.launch_with(
        r#"
version: 1
name: tcp
services:
  db:
    run: [sleep, "1000"]
    port: 5432
    health: { tcp: "{{ self.port }}", interval: 100ms }
"#,
        &BTreeMap::from([(("db", "main"), port)]),
    );
    stack.ready();
    assert!(started.elapsed() >= Duration::from_millis(600));
    assert_eq!(stack.service("db").health, HealthState::Passed);
    opener.join().unwrap();
}

#[test]
fn cmd_attempts_are_limited_and_killed() {
    let fixture = Fixture::new();
    let started = Instant::now();
    let mut stack = fixture.launch(
        r#"
version: 1
name: cmd
services:
  db:
    run: [sleep, "1000"]
    health:
      cmd: [sh, -c, "if [ -f attempted ]; then exit 0; fi; touch attempted; sleep 30 & echo $! > attempt-child.pid; echo $$ > attempt.pid; exec sleep 30"]
      interval: 100ms
      timeout: 20s
"#,
    );
    stack.ready();
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(4500) && elapsed < Duration::from_secs(12),
        "{elapsed:?}"
    );
    for file in ["attempt.pid", "attempt-child.pid"] {
        let pid: i32 = fs::read_to_string(fixture.file(file))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            eventually(Duration::from_secs(2), || !process_exists(pid)),
            "process {pid} from {file} survived its attempt"
        );
    }
}

#[test]
fn log_checks_reset_when_the_service_restarts() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: logcheck
services:
  api:
    run: [sh, -c, "if [ -f second ]; then exec sleep 1000; fi; touch second; echo ready; sleep 0.5; exit 1"]
    health: { log: "^ready$", interval: 100ms, timeout: 30s }
"#,
    );
    stack.ready();
    assert!(eventually(Duration::from_secs(5), || stack
        .service("api")
        .restarts
        == 1));
    thread::sleep(Duration::from_millis(1000));
    let api = stack.service("api");
    assert_eq!(api.state, ServiceState::Starting);
    assert_eq!(api.health, HealthState::Checking);
    assert!(api.pid.is_some());
    assert_eq!(stack.status().state, stako_state::StackState::Degraded);
}

#[test]
fn backoff_before_the_first_ready_is_cut_off_by_the_health_timeout() {
    let fixture = Fixture::new();
    let started = Instant::now();
    let mut stack = fixture.launch(
        r#"
version: 1
name: crashloop
services:
  api:
    run: [sh, -c, "echo run >> runs; exit 1"]
    health: { log: never-printed, timeout: 2500ms }
"#,
    );
    let error = stack.wait_ready().unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        error.to_string().contains("did not pass within 2s 500ms"),
        "{error}"
    );
    assert!(elapsed < Duration::from_millis(4500), "{elapsed:?}");
    let api = stack.service("api");
    assert_eq!(api.state, ServiceState::Failed);
    assert_eq!(api.health, HealthState::Failed);
    thread::sleep(Duration::from_millis(1500));
    assert!(fixture.read("runs").lines().count() <= 3);
    assert_eq!(stack.service("api").state, ServiceState::Failed);
}

#[test]
fn log_checks_pass_on_a_matching_line() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: logcheck
services:
  api:
    run: [sh, -c, "echo starting; sleep 0.2; echo 'listening on 4000' >&2; exec sleep 1000"]
    health: { log: "listening on \\d+", timeout: 5s }
"#,
    );
    match stack.wait_ready() {
        Ok(()) => {}
        Err(StartupError::Failed { message, .. }) => panic!("{message}"),
        Err(error) => panic!("{error}"),
    }
    assert_eq!(stack.service("api").health, HealthState::Passed);
}
