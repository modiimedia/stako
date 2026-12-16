use std::fmt;
use std::process::ExitCode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Success,
    Failure,
    Usage,
    NotFound,
    NotOwner,
    Code(u8),
}

impl Exit {
    pub const STAKO_FAILED: u8 = 125;
    pub const CANNOT_RUN: u8 = 126;
    pub const NOT_FOUND: u8 = 127;

    pub fn code(self) -> u8 {
        match self {
            Exit::Success => 0,
            Exit::Failure => 1,
            Exit::Usage => 2,
            Exit::NotFound => 3,
            Exit::NotOwner => 4,
            Exit::Code(code) => code,
        }
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> ExitCode {
        ExitCode::from(exit.code())
    }
}

#[derive(Debug)]
pub struct CliError {
    pub exit: Exit,
    pub message: String,
}

impl CliError {
    pub fn new(exit: Exit, message: impl Into<String>) -> CliError {
        CliError {
            exit,
            message: message.into(),
        }
    }

    pub fn failed(message: impl Into<String>) -> CliError {
        CliError::new(Exit::Failure, message)
    }

    pub fn usage(message: impl Into<String>) -> CliError {
        CliError::new(Exit::Usage, message)
    }

    pub fn silent(exit: Exit) -> CliError {
        CliError::new(exit, String::new())
    }

    pub fn with_exit(mut self, exit: Exit) -> CliError {
        self.exit = exit;
        self
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

macro_rules! from_display {
    ($($error:ty),* $(,)?) => {
        $(
            impl From<$error> for CliError {
                fn from(error: $error) -> CliError {
                    CliError::failed(error.to_string())
                }
            }
        )*
    };
}

from_display!(
    stako_state::Error,
    stako_supervisor::Error,
    stako_supervisor::ClientError,
    stako_supervisor::StartupError,
    stako_manifest::LoadError,
    stako_manifest::ResolveError,
    stako_manifest::UnknownProfile,
    std::io::Error,
    arri::EncodeError,
);

pub type Result<T, E = CliError> = std::result::Result<T, E>;
