use std::collections::BTreeMap;
use std::time::Duration;

use stako_manifest::{Driver, ResolvedService};
use stako_supervisor::{ErrorKind, ServiceState, StackFile};

use crate::support::{Fixture, Stack, eventually};

const MANIFEST: &str = r#"
version: 1
name: updates
services:
  api:
    run: [sh, -c, "echo v1 >> runs; echo up; exec sleep 1000"]
    port: 4000
    health: { log: up, interval: 100ms }
  other:
    run: [sleep, "1000"]
"#;

fn current(stack: &Stack, service: &str) -> ResolvedService {
    StackFile::read(&stack.paths, &stack.id)
        .unwrap()
        .stack
        .services[service]
        .clone()
}

fn with_version(mut service: ResolvedService, version: &str) -> ResolvedService {
    let Driver::Run { argv, .. } = &mut service.driver else {
        panic!("a run service");
    };
    argv[2] = format!("echo {version} >> runs; echo up; exec sleep 1000");
    service.artifact = Some(format!("/pinned/api.{version}"));
    service
}

fn runs(fixture: &Fixture) -> Vec<String> {
    fixture.read("runs").lines().map(str::to_owned).collect()
}

#[test]
fn a_restart_with_updates_runs_the_new_definition_and_keeps_it_for_crash_restarts() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(MANIFEST);
    stack.ready();
    let updated = with_version(current(&stack, "api"), "v2");
    let restarted = stack
        .client()
        .restart_with(
            &["api".to_owned()],
            BTreeMap::from([("api".to_owned(), updated.clone())]),
        )
        .unwrap();
    assert_eq!(restarted[0].state, ServiceState::Running);
    assert_eq!(runs(&fixture), ["v1", "v2"]);
    assert_eq!(current(&stack, "api"), updated);
    assert!(stack.service_log("api").contains("now runs /pinned/api.v2"));

    let pid = restarted[0].pid.unwrap() as i32;
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    assert!(
        eventually(Duration::from_secs(10), || runs(&fixture).len() == 3),
        "{:?}",
        runs(&fixture)
    );
    assert_eq!(runs(&fixture), ["v1", "v2", "v2"]);

    stack.client().restart(&["api".to_owned()]).unwrap();
    assert_eq!(runs(&fixture), ["v1", "v2", "v2", "v2"]);
}

#[test]
fn an_invalid_update_changes_nothing() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(MANIFEST);
    stack.ready();
    let before = StackFile::read(&stack.paths, &stack.id).unwrap();
    let pid = stack.service("api").pid;

    let mut moved = with_version(current(&stack, "api"), "v2");
    moved.ports.insert("main".to_owned(), 1);
    let error = stack
        .client()
        .restart_with(
            &["api".to_owned()],
            BTreeMap::from([("api".to_owned(), moved)]),
        )
        .unwrap_err();
    assert_eq!(error.kind(), Some(ErrorKind::BadRequest));
    assert!(error.to_string().contains("ports"), "{error}");

    let not_restarted = with_version(current(&stack, "api"), "v3");
    let other = current(&stack, "other");
    let error = stack
        .client()
        .restart_with(
            &["other".to_owned()],
            BTreeMap::from([
                ("api".to_owned(), not_restarted),
                ("other".to_owned(), other),
            ]),
        )
        .unwrap_err();
    assert_eq!(error.kind(), Some(ErrorKind::BadRequest));

    let error = stack
        .client()
        .restart_with(
            &["api".to_owned()],
            BTreeMap::from([("nope".to_owned(), current(&stack, "api"))]),
        )
        .unwrap_err();
    assert_eq!(error.kind(), Some(ErrorKind::UnknownService));

    let api = current(&stack, "api");
    let mut cases: Vec<(&str, ResolvedService)> = Vec::new();
    let mut changed = api.clone();
    changed.kind = stako_manifest::Kind::Task;
    cases.push(("kind", changed));
    let mut changed = api.clone();
    changed.url = Some("http://127.0.0.1:1".to_owned());
    cases.push(("url", changed));
    let mut changed = api.clone();
    changed
        .after
        .insert("other".to_owned(), stako_manifest::Condition::Started);
    cases.push(("after", changed));
    let mut changed = api.clone();
    changed.driver = Driver::Compose {
        service: "api".to_owned(),
    };
    cases.push(("driver", changed));
    let mut changed = api.clone();
    changed.driver = Driver::Run {
        argv: Vec::new(),
        cwd: "/".to_owned(),
    };
    cases.push(("command is empty", changed));
    let mut changed = api.clone();
    changed.driver = Driver::Run {
        argv: vec!["sleep".to_owned(), "1".to_owned()],
        cwd: "relative".to_owned(),
    };
    cases.push(("working directory", changed));
    let mut changed = api.clone();
    changed.stop.timeout_ms = 0;
    cases.push(("stop timeout", changed));
    let mut changed = api.clone();
    changed.env.insert("1BAD".to_owned(), "x".to_owned());
    cases.push(("variable name", changed));
    let mut changed = api.clone();
    if let Some(health) = &mut changed.health {
        health.interval_ms = 0;
    }
    cases.push(("interval", changed));
    let mut changed = api.clone();
    if let Some(health) = &mut changed.health {
        health.check = stako_manifest::Check::Log {
            pattern: "(".to_owned(),
        };
    }
    cases.push(("regular expression", changed));
    let mut changed = api.clone();
    if let Some(health) = &mut changed.health {
        health.check = stako_manifest::Check::Tcp { port: 0 };
    }
    cases.push(("port is 0", changed));
    let mut changed = api.clone();
    changed.artifact = Some("relative/api.2".to_owned());
    cases.push(("absolute path", changed));
    for (fragment, update) in cases {
        let error = stack
            .client()
            .restart_with(
                &["api".to_owned()],
                BTreeMap::from([("api".to_owned(), update)]),
            )
            .unwrap_err();
        assert_eq!(error.kind(), Some(ErrorKind::BadRequest), "{fragment}");
        assert!(error.to_string().contains(fragment), "{fragment}: {error}");
    }

    assert_eq!(StackFile::read(&stack.paths, &stack.id).unwrap(), before);
    assert_eq!(stack.service("api").pid, pid);
    assert_eq!(runs(&fixture), ["v1"]);
}

#[test]
fn the_old_process_is_stopped_before_the_update_is_saved() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: ordering
services:
  api:
    run: [sh, -c, "trap 'cat resolved-path > seen-at-stop; exit 0' TERM; echo up; while true; do sleep 0.05; done"]
    health: { log: up, interval: 100ms }
"#,
    );
    stack.ready();
    let resolved = StackFile::path(&stack.paths, &stack.id).unwrap();
    std::os::unix::fs::symlink(&resolved, fixture.file("resolved-path")).unwrap();
    let mut updated = current(&stack, "api");
    updated.artifact = Some("/pinned/api.2".to_owned());
    stack
        .client()
        .restart_with(
            &["api".to_owned()],
            BTreeMap::from([("api".to_owned(), updated)]),
        )
        .unwrap();
    let seen = fixture.read("seen-at-stop");
    assert!(!seen.is_empty());
    assert!(!seen.contains("/pinned/api.2"), "{seen}");
    assert_eq!(
        current(&stack, "api").artifact.as_deref(),
        Some("/pinned/api.2")
    );
}
