use std::thread;
use std::time::{Duration, Instant};

use stako_state::{Paths, StackEntry, SupervisorLock, remove_stack, try_lock_supervisor};
use stako_supervisor::{
    COMMAND_STOP_GRACE, Client, ClientError, ErrorKind, StackFile, remove_compose_project,
    stop_leftover_processes,
};

use crate::context::STATUS_TIMEOUT;
use crate::error::{CliError, Result};

pub const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(10);
const LISTEN_WAIT: Duration = Duration::from_secs(5);
const EXIT_WAIT: Duration = Duration::from_secs(10);
const KILL_EXIT_WAIT: Duration = Duration::from_secs(5);
const SHUTDOWN_MARGIN: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Removal {
    pub leftover_processes: u32,
}

struct Timeouts {
    stop: Duration,
    shutdown: Duration,
}

fn timeouts(paths: &Paths, id: &str) -> Timeouts {
    let Ok(file) = StackFile::read(paths, id) else {
        return Timeouts {
            stop: DEFAULT_STOP_TIMEOUT,
            shutdown: DEFAULT_STOP_TIMEOUT + COMMAND_STOP_GRACE + SHUTDOWN_MARGIN,
        };
    };
    let stops = file
        .stack
        .services
        .values()
        .map(|service| service.stop.timeout());
    let stop = stops.clone().max().unwrap_or(DEFAULT_STOP_TIMEOUT);
    let shutdown = stops
        .map(|timeout| timeout + COMMAND_STOP_GRACE)
        .sum::<Duration>()
        + SHUTDOWN_MARGIN;
    Timeouts { stop, shutdown }
}

pub fn remove(paths: &Paths, entry: &StackEntry, known_pid: Option<u32>) -> Result<Removal> {
    let timeouts = timeouts(paths, &entry.id);
    let lock = stop_supervisor(paths, entry, known_pid, &timeouts)?;
    finish(paths, entry, lock, timeouts.stop)
}

pub fn remove_crashed(paths: &Paths, entry: &StackEntry, lock: SupervisorLock) -> Result<Removal> {
    let timeouts = timeouts(paths, &entry.id);
    finish(paths, entry, lock, timeouts.stop)
}

fn stop_supervisor(
    paths: &Paths,
    entry: &StackEntry,
    known_pid: Option<u32>,
    timeouts: &Timeouts,
) -> Result<SupervisorLock> {
    let listen_deadline = Instant::now() + LISTEN_WAIT;
    let mut pid = known_pid;
    loop {
        if let Some(lock) = try_lock_supervisor(paths, &entry.id)? {
            return Ok(lock);
        }
        match Client::connect(paths, &entry.id) {
            Ok(mut client) => {
                client.set_timeout(Some(STATUS_TIMEOUT))?;
                if let Ok(status) = client.status() {
                    pid = Some(status.supervisor_pid);
                }
                client.set_timeout(Some(timeouts.shutdown))?;
                match client.shutdown() {
                    Ok(_) | Err(ClientError::Disconnected) => {}
                    Err(error) if error.kind() == Some(ErrorKind::ShuttingDown) => {}
                    Err(error) => {
                        if pid.is_none() {
                            return Err(CliError::failed(format!(
                                "could not stop the supervisor of stack {}: {error}",
                                entry.name
                            )));
                        }
                    }
                }
                return wait_for_exit(paths, entry, pid);
            }
            Err(ClientError::NotRunning { .. }) => {
                if Instant::now() >= listen_deadline {
                    if pid.is_some() {
                        return wait_for_exit(paths, entry, pid);
                    }
                    return Err(CliError::failed(format!(
                        "the supervisor of stack {} holds its lock but isn't listening on its socket; see {}",
                        entry.name,
                        stako_supervisor::supervisor_log_path(paths, &entry.id)?.display()
                    )));
                }
                thread::sleep(POLL);
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn wait_for_exit(paths: &Paths, entry: &StackEntry, pid: Option<u32>) -> Result<SupervisorLock> {
    if let Some(lock) = poll_lock(paths, &entry.id, EXIT_WAIT)? {
        return Ok(lock);
    }
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
        if let Some(lock) = poll_lock(paths, &entry.id, KILL_EXIT_WAIT)? {
            return Ok(lock);
        }
    }
    Err(CliError::failed(format!(
        "the supervisor of stack {} did not exit; try again, or stop it by hand",
        entry.name
    )))
}

pub fn poll_lock(paths: &Paths, id: &str, timeout: Duration) -> Result<Option<SupervisorLock>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(lock) = try_lock_supervisor(paths, id)? {
            return Ok(Some(lock));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(POLL);
    }
}

fn finish(
    paths: &Paths,
    entry: &StackEntry,
    lock: SupervisorLock,
    stop_timeout: Duration,
) -> Result<Removal> {
    let cleanup = stop_leftover_processes(paths, &entry.id, stop_timeout)?;
    if !cleanup.is_complete() {
        let reasons: Vec<String> = cleanup
            .failed
            .iter()
            .map(|(record, reason)| {
                format!(
                    "{} (process group {}): {reason}",
                    record.service, record.pgid
                )
            })
            .collect();
        return Err(CliError::failed(format!(
            "could not stop every process of stack {}, so it was not removed:\n  {}\nRun `stako prune` to try again.",
            entry.name,
            reasons.join("\n  ")
        )));
    }
    remove_compose_project(entry).map_err(|error| {
        CliError::failed(format!(
            "could not remove the Compose project {} of stack {}, so the stack was kept: {error}\nFix the problem, then run `stako {} down` or `stako prune` again.",
            entry.compose_project, entry.name, entry.name
        ))
    })?;
    remove_stack(paths, &entry.id)?;
    drop(lock);
    let leftover = cleanup.stopped.len() + cleanup.killed.len();
    Ok(Removal {
        leftover_processes: u32::try_from(leftover).unwrap_or(u32::MAX),
    })
}
