use std::thread;
use std::time::Duration;

use stako_state::ProcessRecords;
use stako_supervisor::ServiceState;

use crate::support::{Fixture, eventually, process_exists};

const SLOW_STOP: &str = r#"
version: 1
name: slow
services:
  slow:
    run: [sh, -c, "trap 'sleep 1; echo stopped >> stops; exit 0' TERM; echo $$ >> pids; echo trapped; while true; do sleep 0.1; done"]
    health: { log: trapped, interval: 100ms }
"#;

fn pids(fixture: &Fixture) -> Vec<i32> {
    fixture
        .read("pids")
        .lines()
        .map(|line| line.parse().unwrap())
        .collect()
}

#[test]
fn shutdown_during_a_stop_waits_for_the_process_to_end() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(SLOW_STOP);
    stack.ready();
    let pid = stack.service("slow").pid.unwrap() as i32;
    let stopper = {
        let client = stack.client();
        thread::spawn(move || {
            let mut client = client;
            client.stop(&["slow".to_owned()])
        })
    };
    assert!(eventually(Duration::from_secs(5), || {
        stack.service("slow").state == ServiceState::Stopping
    }));
    let services = stack.client().shutdown().unwrap();
    assert!(
        !process_exists(pid),
        "shutdown replied while the service was still stopping"
    );
    assert!(services.iter().all(|service| service.pid.is_none()));
    let stopped = stopper.join().unwrap().unwrap();
    assert_eq!(stopped[0].state, ServiceState::Stopped);
    assert_eq!(fixture.read("stops"), "stopped\n");
    assert!(stack.wait_exit(Duration::from_secs(5)).is_some());
    assert!(
        ProcessRecords::load(&stack.paths, &stack.id)
            .unwrap()
            .processes
            .is_empty()
    );
}

#[test]
fn requests_during_shutdown_are_refused() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(SLOW_STOP);
    stack.ready();
    let shutdown = {
        let client = stack.client();
        thread::spawn(move || {
            let mut client = client;
            client.shutdown()
        })
    };
    assert!(eventually(Duration::from_secs(5), || {
        stack
            .client()
            .status()
            .map(|status| status.state == stako_state::StackState::Stopping)
            .unwrap_or(false)
    }));
    for error in [
        stack.client().stop(&["slow".to_owned()]).unwrap_err(),
        stack.client().start(&["slow".to_owned()]).unwrap_err(),
        stack.client().restart(&["slow".to_owned()]).unwrap_err(),
    ] {
        assert_eq!(
            error.kind(),
            Some(stako_supervisor::ErrorKind::ShuttingDown)
        );
    }
    shutdown.join().unwrap().unwrap();
}

#[test]
fn concurrent_restarts_never_run_two_processes() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(SLOW_STOP);
    stack.ready();
    let restarts: Vec<_> = (0..2)
        .map(|_| {
            let client = stack.client();
            thread::spawn(move || {
                let mut client = client;
                client.restart(&["slow".to_owned()])
            })
        })
        .collect();
    let checker = {
        let paths = stack.paths.clone();
        let id = stack.id.clone();
        thread::spawn(move || {
            let mut most = 0;
            for _ in 0..80 {
                let records = ProcessRecords::load(&paths, &id).unwrap().processes;
                most = most.max(records.iter().filter(|r| process_exists(r.pgid)).count());
                thread::sleep(Duration::from_millis(50));
            }
            most
        })
    };
    for restart in restarts {
        let _ = restart.join().unwrap();
    }
    assert!(checker.join().unwrap() <= 1, "two processes ran at once");
    let current = stack.wait_for_state("slow", ServiceState::Running, Duration::from_secs(10));
    let current = current.pid.unwrap() as i32;
    let all = pids(&fixture);
    assert!(all.len() >= 2, "{all:?}");
    for pid in all {
        if pid != current {
            assert!(
                eventually(Duration::from_secs(2), || !process_exists(pid)),
                "process {pid} was orphaned"
            );
        }
    }
    assert_eq!(
        ProcessRecords::load(&stack.paths, &stack.id)
            .unwrap()
            .processes
            .len(),
        1
    );
}

#[test]
fn a_restarting_dependency_is_not_ready_for_its_dependents() {
    let mut fixture = Fixture::new();
    fixture.start = Some(vec!["db".to_owned()]);
    let mut stack = fixture.launch(
        r#"
version: 1
name: readiness
services:
  db:
    run: [sh, -c, "if [ -f crashed ]; then sleep 2; echo db-again >> order; echo ready; exec sleep 1000; fi; touch crashed; echo ready; sleep 0.5; exit 1"]
    health: { log: "^ready$", interval: 100ms }
  api:
    run: [sh, -c, "echo api >> order; echo up; exec sleep 1000"]
    after: [db]
    health: { log: "^up$", interval: 100ms }
"#,
    );
    stack.ready();
    stack.wait_for_state("db", ServiceState::Restarting, Duration::from_secs(5));
    let started = stack.client().start(&["api".to_owned()]).unwrap();
    assert_eq!(started[0].state, ServiceState::Running);
    assert_eq!(fixture.read("order"), "db-again\napi\n");

    stack.client().stop(&["db".to_owned()]).unwrap();
    let db = stack.service("db");
    assert_eq!((db.state, db.pid), (ServiceState::Stopped, None));
    stack.client().stop(&["api".to_owned()]).unwrap();
    let error = stack.client().start(&["api".to_owned()]);
    assert!(
        error.is_ok(),
        "start also starts the stopped dependency: {error:?}"
    );
}
