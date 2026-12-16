use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::config::PortRange;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{action} {}: {source}", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{}: {message}", path.display())]
    Config { path: PathBuf, message: String },
    #[error("{} is corrupt: {message}", path.display())]
    Corrupt { path: PathBuf, message: String },
    #[error("could not encode {}: {message}", path.display())]
    Encode { path: PathBuf, message: String },
    #[error("{field} {} is not valid UTF-8; stako only records UTF-8 paths", path.display())]
    NonUtf8Path { field: &'static str, path: PathBuf },
    #[error("{0:?} is not a stack id: ids are 8 lowercase letters and digits")]
    InvalidStackId(String),
    #[error(
        "{} has format version {version}, which this stako does not understand; upgrade stako",
        path.display()
    )]
    UnsupportedVersion { path: PathBuf, version: u32 },
    #[error("refusing to use {}: {reason}", path.display())]
    UnsafeDirectory { path: PathBuf, reason: String },
    #[error(
        "socket path {} is {len} bytes, but must be under 104; set STAKO_HOME or XDG_RUNTIME_DIR to a shorter path",
        path.display()
    )]
    SocketPathTooLong { path: PathBuf, len: usize },
    #[error("{0}")]
    HomeNotSet(&'static str),
    #[error("invalid stack name {name:?}: {reason}")]
    InvalidName { name: String, reason: String },
    #[error(
        "the name {name:?} is already used by stack {holder_id}; pick another name or remove that stack"
    )]
    NameTaken { name: String, holder_id: String },
    #[error("no stack with id {0}")]
    StackNotFound(String),
    #[error("{0}")]
    InvalidPortRequest(String),
    #[error("{0}")]
    NoFreeBlock(NoFreeBlock),
    #[error("{0}")]
    DefaultPortsTaken(DefaultPortsTaken),
    #[error("stack {0} is already running: its supervisor.lock is held")]
    StackLocked(String),
    #[error(
        "the build finished, but service `{service}`'s artifact {} does not exist; check `artifact` in stako.yaml",
        path.display()
    )]
    ArtifactMissing { service: String, path: PathBuf },
    #[error(
        "service `{service}`'s artifact {} is neither a file nor a directory",
        path.display()
    )]
    ArtifactNotCopyable { service: String, path: PathBuf },
    #[error(
        "service `{service}`'s artifact {} contains {}, so copying it would copy stako's own state; point `artifact` at the directory the build produces",
        path.display(),
        state.display()
    )]
    ArtifactContainsState {
        service: String,
        path: PathBuf,
        state: PathBuf,
    },
    #[error("file descriptor {fd} is not the supervisor.lock of stack {id}")]
    NotSupervisorLock { fd: i32, id: String },
}

impl Error {
    pub(crate) fn io(action: &'static str, path: impl Into<PathBuf>, source: io::Error) -> Self {
        Error::Io {
            action,
            path: path.into(),
            source,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoFreeBlock {
    pub pool: PortRange,
    pub ephemeral_overlap: Option<PortRange>,
}

impl fmt::Display for NoFreeBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "no free block of 100 ports in the pool {}; remove stacks you no longer need (stako prune)",
            self.pool
        )?;
        if let Some(overlap) = self.ephemeral_overlap {
            write!(
                f,
                ", or move the pool out of the OS ephemeral range (it overlaps at {overlap}) in the machine config"
            )?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultPortsTaken {
    pub taken: Vec<TakenPort>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenPort {
    pub service: String,
    pub name: String,
    pub port: u16,
    pub holder: PortHolder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortHolder {
    Stack { id: String, name: String },
    Process { pid: Option<u32>, command: String },
    PermissionDenied,
    Unknown,
}

impl PortHolder {
    pub fn hint(&self, port: u16) -> Option<&'static str> {
        match self {
            PortHolder::Process { command, .. } => {
                crate::holder::known_holder_hint(crate::holder::current_os(), port, command)
            }
            _ => None,
        }
    }
}

impl fmt::Display for PortHolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PortHolder::Stack { id, name } => write!(f, "stack {name} ({id})"),
            PortHolder::Process {
                pid: Some(pid),
                command,
            } => write!(f, "{command} (pid {pid})"),
            PortHolder::Process { pid: None, command } => write!(f, "{command}"),
            PortHolder::PermissionDenied => write!(
                f,
                "the operating system: this user may not listen on it (ports below 1024 usually need root)"
            ),
            PortHolder::Unknown => write!(f, "an unknown process"),
        }
    }
}

impl fmt::Display for DefaultPortsTaken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "default ports are taken:")?;
        for taken in &self.taken {
            write!(
                f,
                "\n  {} ({}.{}) is held by {}",
                taken.port, taken.service, taken.name, taken.holder
            )?;
            if let Some(hint) = taken.holder.hint(taken.port) {
                write!(f, "\n    {hint}")?;
            }
        }
        write!(
            f,
            "\nFree these ports, or start the stack without --default-ports."
        )
    }
}
