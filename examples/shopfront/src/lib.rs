use std::io;
use std::process::ExitCode;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::signal::unix::{SignalKind, signal};
use tokio_postgres::{Client, NoTls};

pub struct Config {
    pub database_url: String,
    pub redis_addr: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigError {
    Missing(&'static str),
    InvalidRedisUrl(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Missing(name) => write!(
                f,
                "{name} is not set. Start this program through stako, or set {name} yourself"
            ),
            ConfigError::InvalidRedisUrl(url) => {
                write!(f, "REDIS_URL must look like redis://host:port, got {url:?}")
            }
        }
    }
}

pub fn required_env(name: &'static str) -> Result<String, ConfigError> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        _ => Err(ConfigError::Missing(name)),
    }
}

pub fn load_config() -> Result<Config, ConfigError> {
    let database_url = required_env("DATABASE_URL")?;
    let redis_url = required_env("REDIS_URL")?;
    let redis_addr = redis_addr(&redis_url)?;
    Ok(Config {
        database_url,
        redis_addr,
    })
}

pub fn fail(program: &str, message: impl std::fmt::Display) -> ExitCode {
    eprintln!("{program}: {message}");
    ExitCode::FAILURE
}

pub fn redis_addr(url: &str) -> Result<String, ConfigError> {
    let invalid = || ConfigError::InvalidRedisUrl(url.to_string());
    let rest = url.strip_prefix("redis://").ok_or_else(invalid)?;
    let authority = rest.split('/').next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let (host, port) = host_port.rsplit_once(':').ok_or_else(invalid)?;
    if host.is_empty() || port.parse::<u16>().is_err() {
        return Err(invalid());
    }
    Ok(host_port.to_string())
}

pub fn describe(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

pub async fn connect_postgres(database_url: &str) -> Result<Client, tokio_postgres::Error> {
    let (client, connection) = tokio_postgres::connect(database_url, NoTls).await?;
    tokio::spawn(async move {
        if let Err(error) = connection.await {
            eprintln!("postgres connection closed: {}", describe(&error));
        }
    });
    Ok(client)
}

pub async fn redis_ping(addr: &str) -> io::Result<()> {
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(b"PING\r\n").await?;
    let mut reply = [0u8; 7];
    stream.read_exact(&mut reply).await?;
    if &reply == b"+PONG\r\n" {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "unexpected reply to PING: {:?}",
            String::from_utf8_lossy(&reply)
        )))
    }
}

pub async fn shutdown_signal() {
    let mut terminate = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    let mut interrupt = signal(SignalKind::interrupt()).expect("install SIGINT handler");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redis_addr_takes_host_and_port() {
        assert_eq!(
            redis_addr("redis://127.0.0.1:6379").unwrap(),
            "127.0.0.1:6379"
        );
        assert_eq!(
            redis_addr("redis://127.0.0.1:6379/0").unwrap(),
            "127.0.0.1:6379"
        );
        assert_eq!(
            redis_addr("redis://user:pw@localhost:7000").unwrap(),
            "localhost:7000"
        );
    }

    #[test]
    fn redis_addr_rejects_bad_urls() {
        for url in [
            "127.0.0.1:6379",
            "redis://127.0.0.1",
            "redis://:6379",
            "redis://h:x",
        ] {
            assert_eq!(
                redis_addr(url),
                Err(ConfigError::InvalidRedisUrl(url.to_string()))
            );
        }
    }
}
