use std::io;
use std::process::ExitCode;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::signal::unix::{SignalKind, signal};
use tokio_postgres::{Client, NoTls};

pub const VERSION: &str = "1";

pub const JOBS_KEY: &str = "shopfront:jobs";

pub struct Config {
    pub database_url: String,
    pub redis: redis::Client,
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
    Ok(Config {
        database_url,
        redis: redis_client(&redis_url)?,
    })
}

pub fn redis_client(url: &str) -> Result<redis::Client, ConfigError> {
    if !url.starts_with("redis://") {
        return Err(ConfigError::InvalidRedisUrl(url.to_string()));
    }
    redis::Client::open(url).map_err(|_| ConfigError::InvalidRedisUrl(url.to_string()))
}

pub fn fail(program: &str, message: impl std::fmt::Display) -> ExitCode {
    eprintln!("{program}: {message}");
    ExitCode::FAILURE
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

pub async fn shutdown_signal() {
    let mut terminate = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    let mut interrupt = signal(SignalKind::interrupt()).expect("install SIGINT handler");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
}

pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

pub fn http_authority(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("http://")?;
    let authority = rest.split('/').next()?;
    authority.rsplit_once(':')?.1.parse::<u16>().ok()?;
    Some(authority)
}

pub async fn http_request(
    base_url: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> io::Result<HttpResponse> {
    let authority = http_authority(base_url).ok_or_else(|| {
        io::Error::other(format!(
            "API_URL must look like http://host:port, got {base_url:?}"
        ))
    })?;
    let exchange = async {
        let mut stream = TcpStream::connect(authority).await?;
        let body = body.unwrap_or_default();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await?;
        parse_response(&raw)
    };
    tokio::time::timeout(Duration::from_secs(10), exchange)
        .await
        .map_err(|_| io::Error::other(format!("{method} {path} timed out")))?
}

fn parse_response(raw: &[u8]) -> io::Result<HttpResponse> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| io::Error::other("incomplete HTTP response"))?;
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| io::Error::other(format!("bad status line in {head:?}")))?;
    let chunked = head
        .lines()
        .any(|line| line.eq_ignore_ascii_case("transfer-encoding: chunked"));
    let body = if chunked {
        dechunk(body)?
    } else {
        body.to_owned()
    };
    Ok(HttpResponse { status, body })
}

fn dechunk(mut rest: &str) -> io::Result<String> {
    let mut body = String::new();
    loop {
        let (size, after) = rest
            .split_once("\r\n")
            .ok_or_else(|| io::Error::other("bad chunked body"))?;
        let size = usize::from_str_radix(size.trim(), 16)
            .map_err(|_| io::Error::other("bad chunk size"))?;
        if size == 0 {
            return Ok(body);
        }
        let chunk = after
            .get(..size)
            .ok_or_else(|| io::Error::other("short chunk"))?;
        body.push_str(chunk);
        rest = after
            .get(size + 2..)
            .ok_or_else(|| io::Error::other("short chunk"))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redis_urls_must_use_the_redis_scheme() {
        assert!(redis_client("redis://127.0.0.1:6379").is_ok());
        assert!(redis_client("redis://127.0.0.1:6379/0").is_ok());
        for url in ["127.0.0.1:6379", "http://127.0.0.1:6379"] {
            assert_eq!(
                redis_client(url).err(),
                Some(ConfigError::InvalidRedisUrl(url.to_string()))
            );
        }
    }

    #[test]
    fn http_authority_takes_host_and_port() {
        assert_eq!(
            http_authority("http://127.0.0.1:4000"),
            Some("127.0.0.1:4000")
        );
        assert_eq!(
            http_authority("http://127.0.0.1:4000/x"),
            Some("127.0.0.1:4000")
        );
        assert_eq!(http_authority("http://127.0.0.1"), None);
        assert_eq!(http_authority("https://127.0.0.1:4000"), None);
    }

    #[test]
    fn responses_are_parsed_plain_and_chunked() {
        let plain = parse_response(b"HTTP/1.1 201 Created\r\ncontent-length: 2\r\n\r\nok").unwrap();
        assert_eq!((plain.status, plain.body.as_str()), (201, "ok"));
        let chunked = parse_response(
            b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n",
        )
        .unwrap();
        assert_eq!((chunked.status, chunked.body.as_str()), (200, "abcde"));
    }
}
