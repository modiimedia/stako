use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use stako_manifest::ResolvedService;
use stako_state::Paths;

use crate::protocol::{
    ErrorKind, ErrorReply, LogLine, ProtocolError, Request, Response, ServiceStatus, StackStatus,
    decode_message, encode_message,
};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error(transparent)]
    State(#[from] stako_state::Error),
    #[error("the stack's supervisor is not listening on {}: {source}", path.display())]
    NotRunning {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("talking to the stack's supervisor: {0}")]
    Io(#[from] io::Error),
    #[error(
        "this stack's supervisor speaks protocol version {supervisor}, but this stako speaks version {client}; restart the stack with the current stako (`stako <stack> down`, then `stako up`)"
    )]
    VersionMismatch { supervisor: u64, client: u32 },
    #[error("the stack's supervisor sent an unreadable reply: {0}")]
    Protocol(String),
    #[error("the stack's supervisor closed the connection before replying")]
    Disconnected,
    #[error("{}", .0.message)]
    Rejected(ErrorReply),
    #[error("the stack's supervisor sent an unexpected reply: {0:?}")]
    Unexpected(Box<Response>),
}

impl ClientError {
    pub fn kind(&self) -> Option<ErrorKind> {
        match self {
            ClientError::Rejected(reply) => Some(reply.kind),
            ClientError::VersionMismatch { .. } => Some(ErrorKind::VersionMismatch),
            _ => None,
        }
    }
}

impl From<ProtocolError> for ClientError {
    fn from(error: ProtocolError) -> Self {
        match error {
            ProtocolError::VersionMismatch { theirs, ours } => ClientError::VersionMismatch {
                supervisor: theirs,
                client: ours,
            },
            ProtocolError::Malformed(message) => ClientError::Protocol(message),
        }
    }
}

#[derive(Debug)]
pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Client {
    pub fn connect(paths: &Paths, id: &str) -> Result<Client, ClientError> {
        Client::connect_path(&paths.socket_path(id)?)
    }

    pub fn connect_path(path: &Path) -> Result<Client, ClientError> {
        let stream = UnixStream::connect(path).map_err(|source| ClientError::NotRunning {
            path: path.to_path_buf(),
            source,
        })?;
        let writer = stream.try_clone()?;
        Ok(Client {
            reader: BufReader::new(stream),
            writer,
        })
    }

    pub fn set_timeout(&self, timeout: Option<Duration>) -> Result<(), ClientError> {
        self.writer.set_read_timeout(timeout)?;
        self.writer.set_write_timeout(timeout)?;
        Ok(())
    }

    pub fn send(&mut self, request: &Request) -> Result<(), ClientError> {
        let line = encode_message(request)?;
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()?;
        Ok(())
    }

    pub fn receive(&mut self) -> Result<Response, ClientError> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(ClientError::Disconnected);
        }
        match decode_message::<Response>(&line)? {
            Response::Error(reply) => Err(ClientError::Rejected(reply)),
            response => Ok(response),
        }
    }

    pub fn request(&mut self, request: &Request) -> Result<Response, ClientError> {
        self.send(request)?;
        self.receive()
    }

    pub fn status(&mut self) -> Result<StackStatus, ClientError> {
        match self.request(&Request::Status)? {
            Response::Status(status) => Ok(status),
            other => Err(ClientError::Unexpected(Box::new(other))),
        }
    }

    pub fn start(&mut self, services: &[String]) -> Result<Vec<ServiceStatus>, ClientError> {
        self.done(&Request::Start {
            services: services.to_vec(),
        })
    }

    pub fn stop(&mut self, services: &[String]) -> Result<Vec<ServiceStatus>, ClientError> {
        self.done(&Request::Stop {
            services: services.to_vec(),
        })
    }

    pub fn restart(&mut self, services: &[String]) -> Result<Vec<ServiceStatus>, ClientError> {
        self.restart_with(services, BTreeMap::new())
    }

    pub fn restart_with(
        &mut self,
        services: &[String],
        updates: BTreeMap<String, ResolvedService>,
    ) -> Result<Vec<ServiceStatus>, ClientError> {
        self.done(&Request::Restart {
            services: services.to_vec(),
            updates,
        })
    }

    pub fn shutdown(&mut self) -> Result<Vec<ServiceStatus>, ClientError> {
        self.done(&Request::Shutdown)
    }

    pub fn follow_logs(mut self, services: &[String]) -> Result<LogFollower, ClientError> {
        match self.request(&Request::FollowLogs {
            services: services.to_vec(),
        })? {
            Response::Following { services } => Ok(LogFollower {
                client: self,
                services,
            }),
            other => Err(ClientError::Unexpected(Box::new(other))),
        }
    }

    fn done(&mut self, request: &Request) -> Result<Vec<ServiceStatus>, ClientError> {
        match self.request(request)? {
            Response::Done { services } => Ok(services),
            other => Err(ClientError::Unexpected(Box::new(other))),
        }
    }
}

#[derive(Debug)]
pub struct LogFollower {
    client: Client,
    services: Vec<String>,
}

impl LogFollower {
    pub fn services(&self) -> &[String] {
        &self.services
    }

    pub fn set_timeout(&self, timeout: Option<Duration>) -> Result<(), ClientError> {
        self.client.set_timeout(timeout)
    }

    pub fn next_line(&mut self) -> Result<Option<LogLine>, ClientError> {
        match self.client.receive() {
            Ok(Response::Log(line)) => Ok(Some(line)),
            Ok(other) => Err(ClientError::Unexpected(Box::new(other))),
            Err(ClientError::Disconnected) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

impl Iterator for LogFollower {
    type Item = Result<LogLine, ClientError>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_line().transpose()
    }
}
