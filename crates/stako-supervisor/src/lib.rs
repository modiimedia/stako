mod cleanup;
mod client;
mod drivers;
mod error;
mod health;
mod logs;
mod process;
mod protocol;
mod server;
mod stack_file;
mod startup;
mod supervise;
mod supervisor;

pub use cleanup::{KILL_WAIT, LeftoverCleanup, remove_compose_project, stop_leftover_processes};
pub use client::{Client, ClientError, LogFollower};
pub use drivers::{
    COMPOSE_VARIABLE_PREFIX, ComposeDriver, DEFAULT_COMPOSE_COMMAND, DriverError, Drivers,
    LaunchCommand, RunDriver, ServiceDriver, StopAction, TEARDOWN_DIR, remove_compose_project,
};
pub use error::{Error, Result};
pub use health::{MIN_ATTEMPT_LIMIT, attempt_limit};
pub use logs::{
    DEFAULT_LOG_FILES, DEFAULT_LOG_MAX_BYTES, LOG_DIR, LogLimits, SUPERVISOR_LINE_PREFIX,
    SUPERVISOR_LOG, log_files, log_path, logs_dir, supervisor_log_path,
};
pub use protocol::{
    ErrorKind, ErrorReply, HealthState, LastExit, LogLine, PROTOCOL_VERSION, ProtocolError,
    Request, Response, ServiceState, ServiceStatus, StackStatus, StartupEvent, decode_message,
    encode_message,
};
pub use server::{MAX_REQUEST_LINE, REPLY_TIMEOUT};
pub use stack_file::{STACK_FILE, STACK_FILE_VERSION, StackFile};
pub use startup::{
    LOCK_FD, STARTUP_FD, StartupError, StartupReader, SupervisorProcess, spawn_supervisor,
};
pub use supervise::{SuperviseArgs, supervise};
pub use supervisor::{
    COMMAND_STOP_GRACE, MAX_BACKOFF, MAX_LOG_LINE, MIN_BACKOFF, STOP_COMMAND_DRAIN,
};
