use std::io;
use std::process::{Command, Stdio};

use crate::error::PortHolder;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Os {
    Linux,
    Macos,
    Other,
}

pub(crate) fn current_os() -> Os {
    if cfg!(target_os = "linux") {
        Os::Linux
    } else if cfg!(target_os = "macos") {
        Os::Macos
    } else {
        Os::Other
    }
}

const AIRPLAY_HINT: &str = "This is the macOS AirPlay Receiver. Turn it off in System Settings → General → AirDrop & Handoff.";

pub(crate) fn known_holder_hint(os: Os, port: u16, command: &str) -> Option<&'static str> {
    match (os, port, command) {
        (Os::Macos, 5000 | 7000, "ControlCenter") => Some(AIRPLAY_HINT),
        _ => None,
    }
}

pub fn find_port_holder(port: u16) -> PortHolder {
    let found = match current_os() {
        Os::Linux => {
            let filter = format!("sport = :{port}");
            run("ss", &["-ltnpH", filter.as_str()])
                .ok()
                .and_then(|out| parse_ss(&out, port))
        }
        Os::Macos => {
            let port_arg = format!("-iTCP:{port}");
            let args = ["+c", "0", "-nP", port_arg.as_str(), "-sTCP:LISTEN", "-Fpc"];
            let output = match run("lsof", &args) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    run("/usr/sbin/lsof", &args)
                }
                other => other,
            };
            output.ok().and_then(|out| parse_lsof(&out))
        }
        Os::Other => None,
    };
    match found {
        Some((pid, command)) => PortHolder::Process { pid, command },
        None => PortHolder::Unknown,
    }
}

pub fn holder_tool_available() -> bool {
    let probe = |program: &str| {
        Command::new(program)
            .arg("-h")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
    };
    match current_os() {
        Os::Linux => probe("ss"),
        Os::Macos => probe("lsof") || probe("/usr/sbin/lsof"),
        Os::Other => false,
    }
}

fn run(program: &str, args: &[&str]) -> io::Result<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn parse_ss(output: &str, port: u16) -> Option<(Option<u32>, String)> {
    let suffix = format!(":{port}");
    const USERS: &str = "users:((\"";
    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some(local) = fields.get(3) else {
            continue;
        };
        if !local.ends_with(&suffix) {
            continue;
        }
        let Some(users) = line.find(USERS) else {
            continue;
        };
        let rest = &line[users + USERS.len()..];
        let Some(end) = rest.find('"') else {
            continue;
        };
        let command = rest[..end].to_string();
        let after_command = &rest[end + 1..];
        let pid = after_command
            .find("pid=")
            .map(|at| &after_command[at + 4..])
            .map(|tail| {
                tail.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            })
            .and_then(|digits| digits.parse().ok());
        return Some((pid, command));
    }
    None
}

pub(crate) fn parse_lsof(output: &str) -> Option<(Option<u32>, String)> {
    let mut pid = None;
    for line in output.lines() {
        if let Some(value) = line.strip_prefix('p') {
            pid = value.parse().ok();
        } else if let Some(command) = line.strip_prefix('c') {
            return Some((pid, command.to_string()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ss_output() {
        let output = "LISTEN 0      4096       127.0.0.1:5432      0.0.0.0:*    users:((\"postgres\",pid=812,fd=6))\n\
                      LISTEN 0      511        [::]:8080            [::]:*    users:((\"node\",pid=99,fd=20),(\"node\",pid=100,fd=20))\n\
                      LISTEN 0      128        0.0.0.0:22           0.0.0.0:*\n";
        assert_eq!(
            parse_ss(output, 5432),
            Some((Some(812), "postgres".to_string()))
        );
        assert_eq!(parse_ss(output, 8080), Some((Some(99), "node".to_string())));
        assert_eq!(parse_ss(output, 22), None);
        assert_eq!(parse_ss(output, 543), None);
        let tricky = "LISTEN 0 5 127.0.0.1:9000 0.0.0.0:* users:((\"pid=7\",pid=42,fd=3))";
        assert_eq!(
            parse_ss(tricky, 9000),
            Some((Some(42), "pid=7".to_string()))
        );
    }

    #[test]
    fn parses_lsof_output() {
        let output = "p512\ncControlCenter\nf9\n";
        assert_eq!(
            parse_lsof(output),
            Some((Some(512), "ControlCenter".to_string()))
        );
        assert_eq!(parse_lsof(""), None);
    }

    #[test]
    fn airplay_hint_only_on_macos() {
        assert!(known_holder_hint(Os::Macos, 5000, "ControlCenter").is_some());
        assert!(known_holder_hint(Os::Macos, 7000, "ControlCenter").is_some());
        assert!(
            known_holder_hint(Os::Macos, 7000, "ControlCenter")
                .unwrap()
                .contains("AirDrop & Handoff")
        );
        assert!(known_holder_hint(Os::Macos, 5001, "ControlCenter").is_none());
        assert!(known_holder_hint(Os::Macos, 5000, "python3").is_none());
        assert!(known_holder_hint(Os::Linux, 5000, "ControlCenter").is_none());
    }

    #[test]
    fn names_the_holder_of_a_listening_port() {
        let _spawning = crate::test_support::spawning_children();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let holder = find_port_holder(port);
        if !holder_tool_available() {
            eprintln!("neither ss nor lsof is installed; skipping the holder check");
            return;
        }
        match holder {
            PortHolder::Process {
                pid: Some(pid),
                command,
            } => {
                assert_eq!(pid, std::process::id());
                assert!(!command.is_empty());
            }
            other => panic!("expected this process to hold port {port}, found {other:?}"),
        }
    }
}
