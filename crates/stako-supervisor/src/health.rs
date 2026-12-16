use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use regex::Regex;
use stako_manifest::{Check, Expect, Health};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout};

use crate::drivers::LaunchCommand;
use crate::process::{self, GroupKiller};

pub const MIN_ATTEMPT_LIMIT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_HEAD: usize = 64 * 1024;
const MAX_DRAIN: usize = 64 * 1024;
const DRAIN_TIME: Duration = Duration::from_secs(1);

pub fn attempt_limit(interval: Duration) -> Duration {
    interval.max(MIN_ATTEMPT_LIMIT)
}

pub(crate) struct LogMatcher {
    pattern: Regex,
    matched: watch::Sender<bool>,
}

impl LogMatcher {
    pub(crate) fn new(pattern: &str) -> Result<LogMatcher, String> {
        let pattern = Regex::new(pattern).map_err(|error| {
            format!("the `log` pattern is not a valid regular expression: {error}")
        })?;
        Ok(LogMatcher {
            pattern,
            matched: watch::channel(false).0,
        })
    }

    pub(crate) fn observe(&self, line: &str) {
        if !*self.matched.borrow() && self.pattern.is_match(line) {
            self.matched.send_replace(true);
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<bool> {
        self.matched.subscribe()
    }
}

pub(crate) async fn wait_healthy(
    health: &Health,
    launch: &LaunchCommand,
    deadline: Instant,
    matched: Option<watch::Receiver<bool>>,
) -> Result<(), String> {
    let timed_out = || {
        format!(
            "the health check did not pass within {}",
            humantime::format_duration(health.timeout())
        )
    };
    if let Check::Log { pattern } = &health.check {
        let Some(mut matched) = matched else {
            return Err("the `log` check has no output to read".to_owned());
        };
        return match tokio::time::timeout_at(deadline, matched.wait_for(|matched| *matched)).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(_)) => Err(format!("no output line matched `{pattern}`")),
            Err(_) => Err(format!(
                "{}: no output line matched `{pattern}`",
                timed_out()
            )),
        };
    }
    let limit = attempt_limit(health.interval());
    let mut last_failure = String::from("no attempt finished");
    loop {
        let started = Instant::now();
        if started >= deadline {
            return Err(format!("{}: {last_failure}", timed_out()));
        }
        let budget = limit.min(deadline - started);
        match attempt(&health.check, launch, budget).await {
            Ok(()) => return Ok(()),
            Err(reason) => last_failure = reason,
        }
        let next = (started + health.interval()).min(deadline);
        sleep_until(next).await;
    }
}

fn too_slow(budget: Duration) -> String {
    format!(
        "the attempt took longer than {} and was cut off",
        humantime::format_duration(budget)
    )
}

async fn attempt(check: &Check, launch: &LaunchCommand, budget: Duration) -> Result<(), String> {
    match check {
        Check::Http {
            url,
            method,
            headers,
            body,
            expect,
        } => timeout(
            budget,
            http_attempt(url, method, headers, body.as_deref(), expect),
        )
        .await
        .unwrap_or_else(|_| Err(too_slow(budget))),
        Check::Tcp { port } => timeout(budget, TcpStream::connect(("127.0.0.1", *port)))
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other(too_slow(budget))))
            .map(drop)
            .map_err(|error| format!("could not connect to 127.0.0.1:{port}: {error}")),
        Check::Cmd { argv, cwd } => cmd_attempt(argv, cwd, launch, budget).await,
        Check::Log { .. } => Err("`log` checks don't make attempts".to_owned()),
    }
}

async fn cmd_attempt(
    argv: &[String],
    cwd: &str,
    service: &LaunchCommand,
    budget: Duration,
) -> Result<(), String> {
    let shown = argv.first().cloned().unwrap_or_default();
    let launch = LaunchCommand {
        argv: argv.to_vec(),
        cwd: PathBuf::from(cwd),
        env: service.env.clone(),
        env_remove: service.env_remove.clone(),
    };
    let mut child = process::spawn(&launch, false)
        .map_err(|error| format!("could not run `{shown}`: {error}"))?;
    let guard = GroupKiller(child.id().map(|pid| pid as i32));
    let waited = timeout(budget, child.wait()).await;
    drop(guard);
    let status = match waited {
        Ok(status) => status.map_err(|error| format!("waiting for `{shown}`: {error}"))?,
        Err(_) => {
            let _ = child.wait().await;
            return Err(format!(
                "`{shown}` ran longer than {} and was killed with its process group",
                humantime::format_duration(budget)
            ));
        }
    };
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{shown}` {}", process::describe_exit(status)))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HttpTarget {
    pub host: String,
    pub port: u16,
    pub host_header: String,
    pub path: String,
}

pub(crate) fn parse_http_url(url: &str) -> Result<HttpTarget, String> {
    let lower = url.to_ascii_lowercase();
    let rest = if lower.starts_with("http://") {
        &url["http://".len()..]
    } else if lower.starts_with("https://") {
        return Err(format!(
            "`{url}`: https health checks are not supported; check an http:// address, or use a `tcp` or `cmd` check"
        ));
    } else {
        return Err(format!("`{url}` is not an http:// URL"));
    };
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split);
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let mut path = tail.split('#').next().unwrap_or_default().to_owned();
    if !path.starts_with('/') {
        path.insert(0, '/');
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let close = bracketed
            .find(']')
            .ok_or_else(|| format!("`{url}` has an unclosed `[`"))?;
        let host = &bracketed[..close];
        let port = match &bracketed[close + 1..] {
            "" => None,
            other => Some(
                other
                    .strip_prefix(':')
                    .ok_or_else(|| format!("`{url}` has an invalid address"))?,
            ),
        };
        (host, port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    if host.is_empty() {
        return Err(format!("`{url}` has no host"));
    }
    let port = match port {
        None => 80,
        Some("") => return Err(format!("`{url}` has an empty port")),
        Some(text) => text
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .ok_or_else(|| format!("`{url}` has an invalid port"))?,
    };
    Ok(HttpTarget {
        host: host.to_owned(),
        port,
        host_header: authority.to_owned(),
        path,
    })
}

pub(crate) fn http_request(
    target: &HttpTarget,
    method: &str,
    headers: &BTreeMap<String, String>,
    body: Option<&str>,
) -> Vec<u8> {
    let has = |name: &str| headers.keys().any(|key| key.eq_ignore_ascii_case(name));
    let mut request = format!("{method} {} HTTP/1.1\r\n", target.path);
    if !has("host") {
        request.push_str(&format!("Host: {}\r\n", target.host_header));
    }
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if !has("connection") {
        request.push_str("Connection: close\r\n");
    }
    let bodiless = method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD");
    if !has("content-length") && !has("transfer-encoding") && (body.is_some() || !bodiless) {
        request.push_str(&format!("Content-Length: {}\r\n", body.map_or(0, str::len)));
    }
    request.push_str("\r\n");
    let mut bytes = request.into_bytes();
    if let Some(body) = body {
        bytes.extend_from_slice(body.as_bytes());
    }
    bytes
}

pub(crate) fn parse_status_line(line: &[u8]) -> Option<u16> {
    let rest = line.strip_prefix(b"HTTP/")?;
    let [major, b'.', minor, b' ', a, b, c, tail @ ..] = rest else {
        return None;
    };
    if !major.is_ascii_digit() || !minor.is_ascii_digit() {
        return None;
    }
    if !tail.is_empty() && tail[0] != b' ' {
        return None;
    }
    let digits = [*a, *b, *c];
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let status = digits
        .iter()
        .fold(0u16, |status, digit| status * 10 + u16::from(digit - b'0'));
    (100..=599).contains(&status).then_some(status)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn is_interim(status: u16) -> bool {
    (100..200).contains(&status) && status != 101
}

async fn http_attempt(
    url: &str,
    method: &str,
    headers: &BTreeMap<String, String>,
    body: Option<&str>,
    expect: &Expect,
) -> Result<(), String> {
    let target = parse_http_url(url)?;
    let mut stream = TcpStream::connect((target.host.as_str(), target.port))
        .await
        .map_err(|error| format!("could not connect to {url}: {error}"))?;
    stream
        .write_all(&http_request(&target, method, headers, body))
        .await
        .map_err(|error| format!("sending the request to {url}: {error}"))?;
    let mut received = Vec::new();
    let mut buffer = [0u8; 4096];
    let status = loop {
        if let Some(end) = find(&received, b"\r\n") {
            let status = parse_status_line(&received[..end])
                .ok_or_else(|| format!("{url} sent an invalid status line"))?;
            if !is_interim(status) {
                break status;
            }
            if let Some(head_end) = find(&received, b"\r\n\r\n") {
                received.drain(..head_end + 4);
                continue;
            }
        }
        if received.len() > MAX_RESPONSE_HEAD {
            return Err(format!("{url} sent an overlong response head"));
        }
        let read = stream
            .read(&mut buffer)
            .await
            .map_err(|error| format!("reading the response from {url}: {error}"))?;
        if read == 0 {
            return Err(format!("{url} closed the connection without a response"));
        }
        received.extend_from_slice(&buffer[..read]);
    };
    let _ = timeout(DRAIN_TIME, async {
        let mut drained = 0;
        while drained < MAX_DRAIN {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => drained += read,
            }
        }
    })
    .await;
    if expect.accepts(status) {
        Ok(())
    } else {
        Err(format!("{method} {url} returned status {status}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_split_into_address_and_path() {
        assert_eq!(
            parse_http_url("http://127.0.0.1:4000/healthz?full=1#x").unwrap(),
            HttpTarget {
                host: "127.0.0.1".to_owned(),
                port: 4000,
                host_header: "127.0.0.1:4000".to_owned(),
                path: "/healthz?full=1".to_owned(),
            }
        );
        let ipv6 = parse_http_url("HTTP://[::1]:81").unwrap();
        assert_eq!((ipv6.host.as_str(), ipv6.port), ("::1", 81));
        assert_eq!(ipv6.path, "/");
        let plain = parse_http_url("http://localhost?x").unwrap();
        assert_eq!((plain.port, plain.path.as_str()), (80, "/?x"));
        assert!(
            parse_http_url("https://example.test/")
                .unwrap_err()
                .contains("https")
        );
        assert!(parse_http_url("http://:80/").is_err());
        assert!(parse_http_url("http://host:0/").is_err());
        assert!(parse_http_url("http://127.0.0.1:/").is_err());
    }

    #[test]
    fn requests_carry_method_headers_and_body() {
        let target = parse_http_url("http://127.0.0.1:9/graphql").unwrap();
        let headers = BTreeMap::from([("Content-Type".to_owned(), "application/json".to_owned())]);
        let request =
            String::from_utf8(http_request(&target, "POST", &headers, Some("{}"))).unwrap();
        assert_eq!(
            request,
            "POST /graphql HTTP/1.1\r\nHost: 127.0.0.1:9\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{}"
        );
        let get = String::from_utf8(http_request(&target, "GET", &BTreeMap::new(), None)).unwrap();
        assert_eq!(
            get,
            "GET /graphql HTTP/1.1\r\nHost: 127.0.0.1:9\r\nConnection: close\r\n\r\n"
        );
        let lower =
            String::from_utf8(http_request(&target, "get", &BTreeMap::new(), None)).unwrap();
        assert!(!lower.contains("Content-Length"));
        let chunked = BTreeMap::from([("Transfer-Encoding".to_owned(), "chunked".to_owned())]);
        let streamed =
            String::from_utf8(http_request(&target, "POST", &chunked, Some("0\r\n\r\n"))).unwrap();
        assert!(!streamed.contains("Content-Length"));
    }

    #[test]
    fn status_lines() {
        assert_eq!(parse_status_line(b"HTTP/1.1 302 Found"), Some(302));
        assert_eq!(parse_status_line(b"HTTP/1.0 200"), Some(200));
        assert_eq!(parse_status_line(b"SSH-2.0"), None);
        assert_eq!(parse_status_line(b"HTTP/1.1 2000 OK"), None);
        assert_eq!(parse_status_line(b"HTTP/garbage 200 OK"), None);
        assert_eq!(parse_status_line(b"HTTP/1.1 204 \xff\xfe"), Some(204));
        assert!(is_interim(100) && is_interim(103) && !is_interim(101) && !is_interim(200));
    }

    #[test]
    fn attempts_are_limited_to_the_interval_or_five_seconds() {
        assert_eq!(attempt_limit(Duration::from_millis(100)), MIN_ATTEMPT_LIMIT);
        assert_eq!(
            attempt_limit(Duration::from_secs(9)),
            Duration::from_secs(9)
        );
    }
}
