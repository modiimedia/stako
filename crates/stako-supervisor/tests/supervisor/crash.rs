use std::time::Duration;

use stako_state::{Liveness, ProcessRecords, is_crashed, liveness, try_lock_supervisor};
use stako_supervisor::stop_leftover_processes;

use crate::support::{Fixture, eventually, process_exists};

fn read_pid(fixture: &Fixture, name: &str) -> i32 {
    let mut pid = None;
    assert!(eventually(Duration::from_secs(5), || {
        pid = fixture.read(name).trim().parse().ok();
        pid.is_some()
    }));
    pid.unwrap()
}

#[cfg(target_os = "linux")]
fn holds_file(pid: i32, target: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .any(|link| link == target)
}

#[test]
fn a_killed_supervisor_leaves_a_crashed_stack_whose_processes_cleanup_stops() {
    let fixture = Fixture::new();
    let mut stack = fixture.launch(
        r#"
version: 1
name: crash
services:
  web:
    run: [sh, -c, "sleep 1000 & echo $! > web-child.pid; exec sleep 1000"]
  stubborn:
    run: [sh, -c, "trap '' TERM; echo $$ > stubborn.pid; exec sleep 1000"]
"#,
    );
    stack.ready();
    let web = stack.service("web").pid.unwrap() as i32;
    let stubborn = stack.service("stubborn").pid.unwrap() as i32;
    let web_child = read_pid(&fixture, "web-child.pid");
    assert_eq!(read_pid(&fixture, "stubborn.pid"), stubborn);
    assert_eq!(liveness(&stack.paths, &stack.id).unwrap(), Liveness::Alive);
    assert_eq!(
        ProcessRecords::load(&stack.paths, &stack.id)
            .unwrap()
            .processes
            .len(),
        2
    );

    #[cfg(target_os = "linux")]
    {
        let lock = stack.paths.supervisor_lock_path(&stack.id).unwrap();
        assert!(holds_file(stack.supervisor_pid(), &lock));
        for pid in [web, stubborn, web_child] {
            assert!(
                !holds_file(pid, &lock),
                "process {pid} inherited supervisor.lock"
            );
        }
    }

    stack.kill_supervisor();
    assert!(
        eventually(Duration::from_secs(5), || is_crashed(
            &stack.paths,
            &stack.id
        )
        .unwrap()),
        "the stack still looks alive after its supervisor was killed"
    );
    for pid in [web, stubborn, web_child] {
        assert!(
            process_exists(pid),
            "process {pid} should outlive the supervisor"
        );
    }

    let lock = try_lock_supervisor(&stack.paths, &stack.id)
        .unwrap()
        .expect("a crashed stack's lock can be taken");
    let report = stop_leftover_processes(&stack.paths, &stack.id, Duration::from_secs(1)).unwrap();
    assert!(report.is_complete(), "{report:?}");
    let services = |records: &[stako_state::ProcessRecord]| {
        records
            .iter()
            .map(|record| record.service.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(services(&report.stopped), ["web"]);
    assert_eq!(services(&report.killed), ["stubborn"]);
    for pid in [web, stubborn, web_child] {
        assert!(
            eventually(Duration::from_secs(5), || !process_exists(pid)),
            "process {pid} survived cleanup"
        );
    }
    assert!(
        ProcessRecords::load(&stack.paths, &stack.id)
            .unwrap()
            .processes
            .is_empty()
    );
    let again = stop_leftover_processes(&stack.paths, &stack.id, Duration::from_secs(1)).unwrap();
    assert_eq!(again, Default::default());
    drop(lock);
}
