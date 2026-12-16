use std::collections::BTreeMap;

use arri::{Arri, Decode, Encode, Number, Value};
use stako_manifest::{Kind, ResolvedService};
use stako_state::StackState;

pub const PROTOCOL_VERSION: u32 = 2;

/// A request from a client to a stack's supervisor. Every request gets one reply, except `follow_logs`, which streams `log` replies until the client disconnects.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
#[arri(tag_key = "type", rename_all = "snake_case")]
pub enum Request {
    /// The stack's state and each service's state.
    Status,
    /// Start services, and anything they wait on that isn't running, then reply once they are ready.
    Start {
        /// The services to start.
        services: Vec<String>,
    },
    /// Stop services, dependents first, and reply once they have stopped.
    Stop {
        /// The services to stop.
        services: Vec<String>,
    },
    /// Stop services, then start them again, and reply once they are ready. Services in `updates` are replaced first, all together or not at all, and keep their new definition for crash restarts.
    Restart {
        /// The services to restart.
        services: Vec<String>,
        /// Service → its new resolved definition, such as one pointing at a new artifact copy. Each must be one of `services`, and keep its kind, driver, ports, `url` and `after`. Empty to restart with the current definitions.
        updates: BTreeMap<String, ResolvedService>,
    },
    /// Stream each new log line.
    FollowLogs {
        /// The services to follow. Empty means every service.
        services: Vec<String>,
    },
    /// Stop every service in reverse dependency order, reply, then exit.
    Shutdown,
}

/// A reply from a stack's supervisor.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
#[arri(tag_key = "type", rename_all = "snake_case")]
pub enum Response {
    /// The reply to `status`.
    Status(StackStatus),
    /// The reply to `start`, `stop`, `restart` and `shutdown` once they have finished.
    Done {
        /// The state of each service the request touched.
        services: Vec<ServiceStatus>,
    },
    /// The first reply to `follow_logs`; `log` replies follow.
    Following {
        /// The services being followed.
        services: Vec<String>,
    },
    /// One log line, streamed after `following`.
    Log(LogLine),
    /// The request failed.
    Error(ErrorReply),
}

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct ErrorReply {
    /// What kind of failure it was.
    pub kind: ErrorKind,
    /// A message for the user.
    pub message: String,
    /// The service that failed, if one did.
    pub service: Option<String>,
}

/// What kind of failure a request had.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Arri)]
#[arri(rename_all = "snake_case")]
pub enum ErrorKind {
    /// The request's protocol version isn't the supervisor's.
    VersionMismatch,
    /// The request couldn't be read.
    BadRequest,
    /// The request names a service the stack doesn't run.
    UnknownService,
    /// A service failed to start or become ready.
    ServiceFailed,
    /// The supervisor is shutting down.
    ShuttingDown,
}

/// The state of a stack and its services.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct StackStatus {
    /// The stack's id.
    pub id: String,
    /// The stack's name.
    pub name: String,
    /// The stack's state.
    pub state: StackState,
    /// The supervisor's process id.
    pub supervisor_pid: u32,
    /// When the supervisor started, RFC 3339 UTC.
    pub started_at: String,
    /// Every service the stack can run, sorted by name.
    pub services: Vec<ServiceStatus>,
}

/// The state of one service.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct ServiceStatus {
    /// The service's name.
    pub name: String,
    /// `service` or `task`.
    pub kind: Kind,
    /// The driver that runs it, such as `run` or `compose`.
    pub driver: String,
    /// What the service is doing.
    pub state: ServiceState,
    /// Its health check's progress.
    pub health: HealthState,
    /// The process id of its current process, while it has one.
    pub pid: Option<u32>,
    /// How many times it was restarted after exiting since it was last started.
    pub restarts: u32,
    /// How its last process ended.
    pub last_exit: Option<LastExit>,
    /// Port name → port number.
    pub ports: BTreeMap<String, u16>,
    /// The service's resolved `url`, if it has one.
    pub url: Option<String>,
    /// Why it is in its state, for failures, restarts and blocked services.
    pub message: Option<String>,
    /// When it entered its state, RFC 3339 UTC.
    pub since: String,
}

/// What a service is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Arri)]
#[arri(rename_all = "lowercase")]
pub enum ServiceState {
    /// Waiting for its `after` conditions.
    Waiting,
    /// Its process is running, and its health check hasn't passed yet.
    Starting,
    /// Its process is running and ready.
    Running,
    /// A task that exited with status 0.
    Completed,
    /// Waiting to be started again after its process exited.
    Restarting,
    /// It exited after it was ready and isn't being restarted.
    Exited,
    /// It couldn't start or become ready.
    Failed,
    /// Something it waits on failed, so it was never started.
    Blocked,
    /// Being stopped.
    Stopping,
    /// Stopped on request, or not started.
    Stopped,
}

impl ServiceState {
    pub fn as_str(self) -> &'static str {
        match self {
            ServiceState::Waiting => "waiting",
            ServiceState::Starting => "starting",
            ServiceState::Running => "running",
            ServiceState::Completed => "completed",
            ServiceState::Restarting => "restarting",
            ServiceState::Exited => "exited",
            ServiceState::Failed => "failed",
            ServiceState::Blocked => "blocked",
            ServiceState::Stopping => "stopping",
            ServiceState::Stopped => "stopped",
        }
    }
}

impl std::fmt::Display for ServiceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A health check's progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Arri)]
#[arri(rename_all = "lowercase")]
pub enum HealthState {
    /// The service has no health check.
    None,
    /// The check hasn't run yet in the current run.
    Pending,
    /// The check is running.
    Checking,
    /// The check passed in the current run.
    Passed,
    /// The check timed out.
    Failed,
}

/// How a process ended.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct LastExit {
    /// The exit status, if it exited.
    pub code: Option<i32>,
    /// The signal that ended it, if a signal did.
    pub signal: Option<i32>,
    /// When it ended, RFC 3339 UTC.
    pub at: String,
}

/// One line of a service's output.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
pub struct LogLine {
    /// The service that wrote it.
    pub service: String,
    /// When the supervisor read it, RFC 3339 UTC with milliseconds.
    pub time: String,
    /// The line, without its timestamp or line ending.
    pub line: String,
}

/// A progress report on the startup pipe, from the supervisor to `stako up`.
#[derive(Debug, Clone, PartialEq, Eq, Arri)]
#[arri(tag_key = "type", rename_all = "snake_case")]
pub enum StartupEvent {
    /// The socket is listening.
    Listening {
        /// The supervisor's process id.
        pid: u32,
    },
    /// A service changed state while the stack was starting.
    Service {
        /// The service's name.
        service: String,
        /// Its new state.
        state: ServiceState,
        /// Why, for failures and restarts.
        message: Option<String>,
    },
    /// Every selected service is ready. Nothing follows.
    Ready,
    /// Starting failed. Nothing follows. The supervisor keeps running if its socket is listening, so the stack can be inspected.
    Failed {
        /// The service that failed, if one did.
        service: Option<String>,
        /// What went wrong.
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    #[error("malformed message: {0}")]
    Malformed(String),
    #[error("protocol version {theirs} was received, but this stako speaks version {ours}")]
    VersionMismatch { theirs: u64, ours: u32 },
}

pub fn encode_message<T: Encode>(message: &T) -> Result<String, ProtocolError> {
    let malformed = |error: arri::EncodeError| ProtocolError::Malformed(error.to_string());
    let Value::Object(mut entries) = arri::to_value(message).map_err(malformed)? else {
        return Err(ProtocolError::Malformed(
            "a message must encode to an object".to_owned(),
        ));
    };
    entries.insert(
        0,
        (
            "version".to_owned(),
            Value::Number(Number::from(u64::from(PROTOCOL_VERSION))),
        ),
    );
    let mut line = arri::json::to_string(&Value::Object(entries)).map_err(malformed)?;
    line.push('\n');
    Ok(line)
}

pub fn decode_message<T: Decode>(line: &str) -> Result<T, ProtocolError> {
    let value: Value = arri::json::from_str(line.trim_end())
        .map_err(|error| ProtocolError::Malformed(error.to_string()))?;
    let Value::Object(mut entries) = value else {
        return Err(ProtocolError::Malformed(
            "a message must be a JSON object".to_owned(),
        ));
    };
    let version = entries
        .iter()
        .find(|(key, _)| key == "version")
        .and_then(|(_, value)| value.as_number())
        .and_then(|number| number.as_u64())
        .ok_or_else(|| ProtocolError::Malformed("missing or invalid \"version\"".to_owned()))?;
    if version != u64::from(PROTOCOL_VERSION) {
        return Err(ProtocolError::VersionMismatch {
            theirs: version,
            ours: PROTOCOL_VERSION,
        });
    }
    entries.retain(|(key, _)| key != "version");
    arri::from_value(Value::Object(entries))
        .map_err(|error| ProtocolError::Malformed(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_carry_the_version_and_a_type() {
        let line = encode_message(&Request::Start {
            services: vec!["api".to_owned()],
        })
        .unwrap();
        assert_eq!(
            line,
            "{\"version\":2,\"type\":\"start\",\"services\":[\"api\"]}\n"
        );
        assert_eq!(
            encode_message(&Request::Status).unwrap(),
            "{\"version\":2,\"type\":\"status\"}\n"
        );
        assert_eq!(
            decode_message::<Request>(&line).unwrap(),
            Request::Start {
                services: vec!["api".to_owned()]
            }
        );
        assert_eq!(
            decode_message::<Request>("{\"type\":\"follow_logs\",\"services\":[],\"version\":2}")
                .unwrap(),
            Request::FollowLogs { services: vec![] }
        );
    }

    #[test]
    fn a_different_version_is_reported_before_decoding() {
        assert_eq!(
            decode_message::<Request>("{\"version\":1,\"type\":\"teleport\"}"),
            Err(ProtocolError::VersionMismatch {
                theirs: 1,
                ours: PROTOCOL_VERSION
            })
        );
        assert!(matches!(
            decode_message::<Request>("{\"type\":\"status\"}"),
            Err(ProtocolError::Malformed(_))
        ));
    }

    #[test]
    fn replies_round_trip() {
        let reply = Response::Error(ErrorReply {
            kind: ErrorKind::ServiceFailed,
            message: "boom".to_owned(),
            service: Some("db".to_owned()),
        });
        let line = encode_message(&reply).unwrap();
        assert!(line.starts_with("{\"version\":2,\"type\":\"error\",\"kind\":\"service_failed\""));
        assert_eq!(decode_message::<Response>(&line).unwrap(), reply);
        let ready = encode_message(&StartupEvent::Ready).unwrap();
        assert_eq!(ready, "{\"version\":2,\"type\":\"ready\"}\n");
    }
}
