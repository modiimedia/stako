use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::Command;
use std::time::Duration;

use stako_state::SupervisorLock;
use stako_supervisor::{Client, spawn_supervisor};

use crate::support::Fixture;

const CLOSED_FDS_ENV: &str = "STAKO_TEST_CLOSED_FDS";

pub fn run_closed_fds_harness() {
    if std::env::var_os(CLOSED_FDS_ENV).is_none() {
        return;
    }
    let fixture = Fixture::new();
    let prepared = fixture.prepare(
        r#"
version: 1
name: fds
services:
  api:
    run: [sleep, "1000"]
"#,
        &BTreeMap::new(),
    );
    let paths = fixture.paths.clone();
    let id = prepared.id.clone();
    let original = prepared.lock.into_owned_fd();
    let high = unsafe { libc::fcntl(original.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 20) };
    assert!(high >= 20);
    drop(original);
    let lock = SupervisorLock::adopt(&paths, &id, unsafe { OwnedFd::from_raw_fd(high) }).unwrap();
    let command = fixture.harness_command(&id);
    for fd in 0..=4 {
        unsafe { libc::close(fd) };
    }

    let missing = spawn_supervisor(Command::new("/nonexistent/stako-test-program"), &lock);
    let code = if missing.is_ok() {
        10
    } else {
        match spawn_supervisor(command, &lock) {
            Err(_) => 11,
            Ok(mut process) => {
                drop(lock);
                let ready = process.startup.wait_until_ready(|_| {});
                let stopped = Client::connect(&paths, &id).and_then(|mut client| {
                    client.set_timeout(Some(Duration::from_secs(30)))?;
                    client.shutdown()
                });
                if stopped.is_err() {
                    let _ = process.child.kill();
                }
                let _ = process.child.wait();
                match (ready, stopped) {
                    (Ok(()), Ok(_)) => 0,
                    (Err(_), _) => 12,
                    (_, Err(_)) => 13,
                }
            }
        }
    };
    let _ = std::fs::remove_dir(paths.socket_dir());
    drop(fixture);
    std::process::exit(code);
}

#[test]
fn spawning_works_with_low_descriptors_closed() {
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "closed_fds_harness",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CLOSED_FDS_ENV, "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(0),
        "10: a failed exec looked like success; 11: spawning failed; 12: the supervisor didn't start; 13: shutdown failed"
    );
}
