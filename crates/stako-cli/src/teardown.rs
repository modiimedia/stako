use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use stako_state::{Paths, StackEntry, SupervisorLock, remove_stack, try_lock_supervisor};
use stako_supervisor::{
    COMMAND_STOP_GRACE, Client, ClientError, ErrorKind, StackFile, remove_compose_project,
    stop_leftover_processes,
};

use crate::cli::SUPERVISE_COMMAND;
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
    pub already_removed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisorPid {
    pid: i32,
    start_time: u64,
}

impl SupervisorPid {
    pub fn capture(pid: u32) -> Option<SupervisorPid> {
        let pid = i32::try_from(pid).ok()?;
        let info = stako_state::process_info(pid).ok()?;
        (!info.zombie).then_some(SupervisorPid {
            pid,
            start_time: info.start_time,
        })
    }

    pub fn pid(self) -> i32 {
        self.pid
    }

    fn is_same_process(self) -> bool {
        stako_state::process_info(self.pid).is_ok_and(|info| info.start_time == self.start_time)
    }

    pub fn signal(self, signal: libc::c_int) -> bool {
        self.is_same_process() && unsafe { libc::kill(self.pid, signal) } == 0
    }
}

pub fn find_supervisor(id: &str) -> Option<SupervisorPid> {
    let output = Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "command="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        let pid: u32 = words.next()?.parse().ok()?;
        let words: Vec<&str> = words.collect();
        let supervises = words
            .windows(2)
            .any(|pair| pair[0] == SUPERVISE_COMMAND && pair[1] == id);
        if supervises {
            SupervisorPid::capture(pid)
        } else {
            None
        }
    })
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

fn still_registered(paths: &Paths, id: &str) -> Result<bool> {
    Ok(stako_state::Registry::load(paths)?.by_id(id).is_some())
}

pub fn remove(paths: &Paths, entry: &StackEntry, known: Option<SupervisorPid>) -> Result<Removal> {
    let timeouts = timeouts(paths, &entry.id);
    match stop_supervisor(paths, entry, known, &timeouts) {
        Ok(lock) => finish(paths, entry, lock, timeouts.stop),
        Err(_) if !still_registered(paths, &entry.id)? => Ok(Removal {
            already_removed: true,
            ..Removal::default()
        }),
        Err(error) => Err(error),
    }
}

pub fn remove_crashed(paths: &Paths, entry: &StackEntry, lock: SupervisorLock) -> Result<Removal> {
    let timeouts = timeouts(paths, &entry.id);
    finish(paths, entry, lock, timeouts.stop)
}

fn try_lock(paths: &Paths, id: &str) -> Result<Option<SupervisorLock>> {
    match try_lock_supervisor(paths, id) {
        Err(stako_state::Error::StackNotFound(_)) => Err(CliError::failed(format!(
            "stack {id} was removed by another stako while this one was removing it"
        ))),
        other => Ok(other?),
    }
}

fn stop_supervisor(
    paths: &Paths,
    entry: &StackEntry,
    known: Option<SupervisorPid>,
    timeouts: &Timeouts,
) -> Result<SupervisorLock> {
    let listen_deadline = Instant::now() + LISTEN_WAIT;
    let mut supervisor = known;
    loop {
        if let Some(lock) = try_lock(paths, &entry.id)? {
            return Ok(lock);
        }
        match Client::connect(paths, &entry.id) {
            Ok(mut client) => {
                client.set_timeout(Some(STATUS_TIMEOUT))?;
                match client.status() {
                    Ok(status) => {
                        supervisor = SupervisorPid::capture(status.supervisor_pid).or(supervisor);
                    }
                    Err(error @ ClientError::VersionMismatch { .. }) => {
                        return stop_incompatible(paths, entry, supervisor, &error);
                    }
                    Err(_) => {}
                }
                client.set_timeout(Some(timeouts.shutdown))?;
                match client.shutdown() {
                    Ok(_) | Err(ClientError::Disconnected) => {}
                    Err(error) if error.kind() == Some(ErrorKind::ShuttingDown) => {}
                    Err(error @ ClientError::VersionMismatch { .. }) => {
                        return stop_incompatible(paths, entry, supervisor, &error);
                    }
                    Err(error) => {
                        if supervisor.is_none() {
                            return Err(CliError::failed(format!(
                                "could not stop the supervisor of stack {}: {error}",
                                entry.name
                            )));
                        }
                    }
                }
                return wait_for_exit(paths, entry, supervisor);
            }
            Err(ClientError::NotRunning { .. }) => {
                if Instant::now() >= listen_deadline {
                    let Some(found) = supervisor.or_else(|| find_supervisor(&entry.id)) else {
                        return Err(CliError::failed(format!(
                            "the supervisor of stack {} holds its lock but isn't listening on its socket, and no `stako {SUPERVISE_COMMAND} {}` process was found; see {}",
                            entry.name,
                            entry.id,
                            stako_supervisor::supervisor_log_path(paths, &entry.id)?.display()
                        )));
                    };
                    found.signal(libc::SIGTERM);
                    return wait_for_exit(paths, entry, Some(found));
                }
                thread::sleep(POLL);
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn stop_incompatible(
    paths: &Paths,
    entry: &StackEntry,
    known: Option<SupervisorPid>,
    error: &ClientError,
) -> Result<SupervisorLock> {
    let Some(supervisor) = known.or_else(|| find_supervisor(&entry.id)) else {
        return Err(CliError::failed(format!(
            "{error}\nNo `stako {SUPERVISE_COMMAND} {}` process was found to stop; stop the stack with the stako that started it.",
            entry.id
        )));
    };
    eprintln!(
        "stako: stack {} was started by a different stako, whose supervisor speaks another protocol; stopping it with SIGTERM (pid {})",
        entry.name,
        supervisor.pid()
    );
    if !supervisor.signal(libc::SIGTERM) {
        return Err(CliError::failed(format!(
            "{error}\nIts supervisor (pid {}) could not be signalled.",
            supervisor.pid()
        )));
    }
    wait_for_exit(paths, entry, Some(supervisor))
}

fn wait_for_exit(
    paths: &Paths,
    entry: &StackEntry,
    supervisor: Option<SupervisorPid>,
) -> Result<SupervisorLock> {
    if let Some(lock) = poll_lock(paths, &entry.id, EXIT_WAIT)? {
        return Ok(lock);
    }
    if let Some(supervisor) = supervisor
        && supervisor.signal(libc::SIGKILL)
        && let Some(lock) = poll_lock(paths, &entry.id, KILL_EXIT_WAIT)?
    {
        return Ok(lock);
    }
    Err(CliError::failed(format!(
        "the supervisor of stack {} did not exit, or another stako is cleaning the stack up; try again",
        entry.name
    )))
}

pub fn poll_lock(paths: &Paths, id: &str, timeout: Duration) -> Result<Option<SupervisorLock>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(lock) = try_lock(paths, id)? {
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
    if let Ok(socket) = paths.socket_path(&entry.id) {
        let _ = std::fs::remove_file(socket);
    }
    let already_removed = match remove_stack(paths, &entry.id) {
        Ok(_) => false,
        Err(stako_state::Error::StackNotFound(_)) => true,
        Err(error) => return Err(error.into()),
    };
    drop(lock);
    let leftover = cleanup.stopped.len() + cleanup.killed.len();
    Ok(Removal {
        leftover_processes: u32::try_from(leftover).unwrap_or(u32::MAX),
        already_removed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pid_is_verified_by_its_start_time() {
        let own = SupervisorPid::capture(std::process::id()).unwrap();
        assert!(own.is_same_process());
        let moved = SupervisorPid {
            start_time: own.start_time + 1,
            ..own
        };
        assert!(!moved.is_same_process());
        assert!(!moved.signal(0));
    }
}
