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
        Os::Linux => run(&["ss", "-ltnpH"]).and_then(|out| parse_ss(&out, port)),
        Os::Macos => {
            let port_arg = format!("-iTCP:{port}");
            let args = ["-nP", port_arg.as_str(), "-sTCP:LISTEN", "-Fpc"];
            ["lsof", "/usr/sbin/lsof"].iter().find_map(|program| {
                let mut command = vec![*program];
                command.extend(args);
                run(&command).and_then(|out| parse_lsof(&out))
            })
        }
        Os::Other => None,
    };
    match found {
        Some((pid, command)) => PortHolder::Process { pid, command },
        None => PortHolder::Unknown,
    }
}

fn run(command: &[&str]) -> Option<String> {
    let output = Command::new(command[0])
        .args(&command[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8(output.stdout).ok()
}

pub(crate) fn parse_ss(output: &str, port: u16) -> Option<(Option<u32>, String)> {
    let suffix = format!(":{port}");
    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some(local) = fields.get(3) else {
            continue;
        };
        if !local.ends_with(&suffix) {
            continue;
        }
        let Some(users) = line.find("users:((\"") else {
            continue;
        };
        let rest = &line[users + "users:((\"".len()..];
        let Some(end) = rest.find('"') else {
            continue;
        };
        let command = rest[..end].to_string();
        let pid = rest
            .find("pid=")
            .map(|at| &rest[at + 4..])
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
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        match find_port_holder(port) {
            PortHolder::Process { pid, .. } => {
                if let Some(pid) = pid {
                    assert_eq!(pid, std::process::id());
                }
            }
            PortHolder::Unknown => {
                eprintln!("no port holder tool available; skipping the holder check");
            }
            PortHolder::Stack { .. } => unreachable!(),
        }
    }
}
