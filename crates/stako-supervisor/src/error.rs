use std::io;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    State(#[from] stako_state::Error),
    #[error("{action} {}: {source}", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{action}: {source}")]
    Os {
        action: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("{} is not a valid stack file: {message}", path.display())]
    StackFile { path: PathBuf, message: String },
    #[error(
        "{} has format version {version}, which this stako does not understand; restart the stack with the stako that started it",
        path.display()
    )]
    UnsupportedStackFile { path: PathBuf, version: u64 },
    #[error("the stack file starts {service:?}, which the stack does not define")]
    UnknownStartService { service: String },
    #[error("removing the Compose project `{project}` failed: {message}")]
    Compose { project: String, message: String },
}

impl Error {
    pub(crate) fn io(action: &'static str, path: impl Into<PathBuf>, source: io::Error) -> Self {
        Error::Io {
            action,
            path: path.into(),
            source,
        }
    }

    pub(crate) fn os(action: &'static str, source: io::Error) -> Self {
        Error::Os { action, source }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
