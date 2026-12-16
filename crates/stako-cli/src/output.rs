use std::collections::BTreeMap;
use std::io::Write;

use arri::{Arri, Encode};
use stako_manifest::{Problem, ResolvedStack};
use stako_state::{LeasedPort, StackState};
use stako_supervisor::{LogLine, ServiceStatus};

use crate::error::{CliError, Exit, Result};

/// One stack, as `stako ls --json` and `stako <stack> status --json` print it.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct StackInfo {
    /// The stack's generated id.
    pub id: String,
    /// The stack's name.
    pub name: String,
    /// The name of the manifest it was started from.
    pub manifest: String,
    /// The path of that manifest.
    pub manifest_path: String,
    /// The directory the stack was started from.
    pub source_dir: String,
    /// The profile it was started with, if any.
    pub profile: Option<String>,
    /// Who started it.
    pub owner: String,
    /// The stack's labels, `purpose` included.
    pub labels: BTreeMap<String, String>,
    /// The `purpose` label, if set.
    pub purpose: Option<String>,
    /// `starting`, `running`, `degraded`, `stopping` or `crashed`.
    pub state: StackState,
    /// When it was created, RFC 3339 UTC.
    pub created_at: String,
    /// When a command last targeted it, RFC 3339 UTC.
    pub last_activity: String,
    /// Whether it holds the manifest's declared ports.
    pub default_ports: bool,
    /// Every port it holds.
    pub ports: Vec<LeasedPort>,
    /// The stack's state directory.
    pub dir: String,
    /// The supervisor's process id, while it runs.
    pub supervisor_pid: Option<u32>,
    /// Each service's state. Empty when the supervisor isn't running.
    pub services: Vec<ServiceStatus>,
    /// Why the state or services may be incomplete, such as a supervisor that didn't answer.
    pub note: Option<String>,
}

/// The output of `stako ls --json`.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct StackList {
    /// The stacks that matched, sorted by name.
    pub stacks: Vec<StackInfo>,
}

/// Why a stack failed to start.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct StartFailure {
    /// The service that failed, if one did.
    pub service: Option<String>,
    /// What went wrong.
    pub message: String,
    /// The last lines of the failed service's log, or of the supervisor's log.
    pub log: Vec<String>,
}

/// The output of `stako up --json`.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct UpOutput {
    /// The stack's name. Pass it to stack commands, or set it as `STAKO_STACK`.
    pub name: String,
    /// The stack's generated id.
    pub id: String,
    /// Who started it.
    pub owner: String,
    /// The stack's labels, `purpose` included.
    pub labels: BTreeMap<String, String>,
    /// The stack's state once `up` finished.
    pub state: StackState,
    /// Every port the stack holds.
    pub ports: Vec<LeasedPort>,
    /// The environment `stako <stack> exec` gives commands.
    pub env: BTreeMap<String, String>,
    /// Each service's state.
    pub services: Vec<ServiceStatus>,
    /// The stack's state directory.
    pub dir: String,
    /// Why the stack failed to start. Absent when it is ready.
    pub failure: Option<StartFailure>,
}

/// The services a `start`, `stop` or `restart` touched.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct ServicesOutput {
    /// The stack's name.
    pub stack: String,
    /// Each service the request touched.
    pub services: Vec<ServiceStatus>,
}

/// The output of `stako <stack> down --json`.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct RemovedOutput {
    /// The stack that was removed.
    pub removed: RemovedStack,
}

/// A stack that was removed, or would be with `--dry-run`.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct RemovedStack {
    /// The stack's id.
    pub id: String,
    /// The stack's name.
    pub name: String,
    /// Who started it.
    pub owner: String,
    /// Why it was chosen.
    pub reason: RemovalReason,
    /// Whether it was removed. False with `--dry-run`, or when removing it failed.
    pub removed: bool,
    /// Why removing it failed, if it did.
    pub error: Option<String>,
    /// Process groups that were still running and had to be stopped.
    pub leftover_processes: u32,
}

/// Why a stack was chosen for removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Arri)]
#[arri(rename_all = "lowercase")]
pub enum RemovalReason {
    /// `stako <stack> down` was run.
    Down,
    /// Its supervisor was no longer running.
    Crashed,
    /// It was idle for longer than `prune --idle`.
    Idle,
}

/// The output of `stako prune --json`.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct PruneOutput {
    /// Whether this was a dry run.
    pub dry_run: bool,
    /// The stacks chosen for removal.
    pub stacks: Vec<RemovedStack>,
}

/// An example stack, as `stako validate` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct ExampleStack {
    /// An example name.
    pub name: String,
    /// The ports it would get, from the first eligible block of the pool.
    pub ports: Vec<LeasedPort>,
    /// The resolved stack: commands, environment and health checks.
    pub stack: ResolvedStack,
}

/// The output of `stako validate --json`.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct ValidateOutput {
    /// Whether the manifest is valid.
    pub valid: bool,
    /// The manifest file.
    pub path: String,
    /// The manifest's name, when it is valid.
    pub manifest: Option<String>,
    /// Every problem found.
    pub problems: Vec<Problem>,
    /// The manifest's profiles.
    pub profiles: Vec<String>,
    /// What an example stack would get, when the manifest is valid.
    pub example: Option<ExampleStack>,
    /// Warnings about the machine, such as the port pool overlapping the OS ephemeral range.
    pub warnings: Vec<String>,
}

/// One log line, as `stako <stack> logs --json` prints it.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct LogOutput {
    /// The service that wrote it.
    pub service: String,
    /// When it was written, RFC 3339 UTC with milliseconds.
    pub time: String,
    /// The line.
    pub line: String,
}

impl From<LogLine> for LogOutput {
    fn from(line: LogLine) -> LogOutput {
        LogOutput {
            service: line.service,
            time: line.time,
            line: line.line,
        }
    }
}

pub fn print_json<T: Encode>(value: &T) -> Result<()> {
    let mut text = arri::json::to_string(value)?;
    text.push('\n');
    emit(&text)
}

pub fn emit(text: &str) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    let written = stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush());
    match written {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {
            Err(CliError::silent(Exit::Success))
        }
        Err(error) => Err(CliError::failed(format!("writing to stdout: {error}"))),
    }
}
