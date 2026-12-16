use std::thread;
use std::time::{Duration, Instant};

use stako_state::{LeaderState, Paths, ProcessRecord, ProcessRecords, SignalOutcome};

pub const KILL_WAIT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeftoverCleanup {
    pub stopped: Vec<ProcessRecord>,
    pub killed: Vec<ProcessRecord>,
    pub stale: Vec<ProcessRecord>,
    pub failed: Vec<(ProcessRecord, String)>,
}

impl LeftoverCleanup {
    pub fn is_complete(&self) -> bool {
        self.failed.is_empty()
    }
}

fn wait_while(records: &[ProcessRecord], timeout: Duration, waiting: impl Fn(LeaderState) -> bool) {
    let deadline = Instant::now() + timeout;
    while records.iter().any(|record| waiting(record.leader_state())) {
        if Instant::now() >= deadline {
            return;
        }
        thread::sleep(POLL);
    }
}

pub fn stop_leftover_processes(
    paths: &Paths,
    id: &str,
    stop_timeout: Duration,
) -> stako_state::Result<LeftoverCleanup> {
    let records = ProcessRecords::load(paths, id)?;
    let mut report = LeftoverCleanup::default();
    let mut signalled = Vec::new();
    for record in records.processes {
        match record.signal_group(libc::SIGTERM) {
            Ok(SignalOutcome::Sent) => signalled.push(record),
            Ok(SignalOutcome::Stale) => report.stale.push(record),
            Err(error) => report.failed.push((record, error.to_string())),
        }
    }
    wait_while(&signalled, stop_timeout, |state| state != LeaderState::Gone);
    let mut killed = Vec::new();
    for record in signalled {
        if record.leader_state() == LeaderState::Gone {
            report.stopped.push(record);
            continue;
        }
        match record.signal_group(libc::SIGKILL) {
            Ok(SignalOutcome::Sent) => killed.push(record),
            Ok(SignalOutcome::Stale) => report.stopped.push(record),
            Err(error) => report.failed.push((record, error.to_string())),
        }
    }
    wait_while(&killed, KILL_WAIT, |state| state == LeaderState::Live);
    for record in killed {
        if record.leader_state() != LeaderState::Live {
            report.killed.push(record);
        } else {
            report
                .failed
                .push((record, "still running after SIGKILL".to_owned()));
        }
    }
    let remaining: Vec<ProcessRecord> = report
        .failed
        .iter()
        .map(|(record, _)| record.clone())
        .collect();
    ProcessRecords {
        processes: remaining,
        ..ProcessRecords::default()
    }
    .save(paths, id)?;
    Ok(report)
}

pub fn remove_compose_project(entry: &stako_state::StackEntry) -> Result<(), crate::Error> {
    let _ = entry;
    Ok(())
}
