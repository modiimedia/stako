use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, SystemTime};

use stako_state::StackEntry;
use stako_supervisor::{Client, ClientError, LogFollower, LogLine, StackFile};

use crate::cli::LogsArgs;
use crate::context::Ctx;
use crate::error::{CliError, Exit, Result};
use crate::format::rfc3339;
use crate::logread::{Entry, LastRead, logged_services, merged_entries};
use crate::output::{LogOutput, emit};

pub fn logs(ctx: &Ctx, entry: &StackEntry, args: LogsArgs) -> Result<Exit> {
    ctx.touch(entry);
    let known = known_services(ctx, entry);
    let services = match &args.service {
        Some(service) => {
            if !known.contains(service) {
                return Err(CliError::usage(format!(
                    "stack {} has no service {service:?}; its services are: {}",
                    entry.name,
                    known.iter().cloned().collect::<Vec<_>>().join(", ")
                )));
            }
            vec![service.clone()]
        }
        None => known.iter().cloned().collect(),
    };
    let since = args.since.as_deref().map(parse_since).transpose()?;
    let limit = if args.all { None } else { Some(args.tail) };
    let follower = if args.follow {
        match Client::connect(&ctx.paths, &entry.id) {
            Ok(client) => Some(drain(
                client.follow_logs(&services_for_request(&args, &services))?,
            )?),
            Err(ClientError::NotRunning { .. }) => None,
            Err(error) => return Err(error.into()),
        }
    } else {
        None
    };
    let merged = merged_entries(&ctx.paths, &entry.id, &services, since.as_deref(), limit)?;
    let printer = Printer {
        json: args.json,
        prefix: services.len() > 1,
        width: services.iter().map(String::len).max().unwrap_or(0),
    };
    let mut out = String::new();
    for line in &merged.entries {
        printer.push(&mut out, line);
        if out.len() > 64 * 1024 {
            printer.flush(&mut out)?;
        }
    }
    printer.flush(&mut out)?;
    if !args.follow {
        return Ok(Exit::Success);
    }
    let Some(follower) = follower else {
        eprintln!(
            "stako: stack {} isn't running, so there are no new lines to follow",
            entry.name
        );
        return Ok(Exit::Failure);
    };
    follow(follower, merged.last_read, since.as_deref(), &printer)
}

type Followed = std::result::Result<LogLine, ClientError>;

fn drain(mut follower: LogFollower) -> Result<Receiver<Followed>> {
    follower.set_timeout(None)?;
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("follow-logs".to_owned())
        .spawn(move || {
            loop {
                let next = match follower.next_line() {
                    Ok(Some(line)) => Ok(line),
                    Ok(None) => return,
                    Err(error) => Err(error),
                };
                let failed = next.is_err();
                if sender.send(next).is_err() || failed {
                    return;
                }
            }
        })?;
    Ok(receiver)
}

fn services_for_request(args: &LogsArgs, services: &[String]) -> Vec<String> {
    if args.service.is_some() {
        services.to_vec()
    } else {
        Vec::new()
    }
}

fn known_services(ctx: &Ctx, entry: &StackEntry) -> BTreeSet<String> {
    let mut known: BTreeSet<String> = logged_services(&ctx.paths, &entry.id).into_iter().collect();
    if let Ok(file) = StackFile::read(&ctx.paths, &entry.id) {
        known.extend(file.stack.services.into_keys());
    }
    known
}

fn parse_since(text: &str) -> Result<String> {
    if let Ok(duration) = humantime::parse_duration(text) {
        let since = SystemTime::now()
            .checked_sub(duration)
            .unwrap_or(SystemTime::UNIX_EPOCH);
        return Ok(rfc3339(since));
    }
    parse_time(text).map(rfc3339).ok_or_else(|| {
        CliError::usage(format!(
            "invalid --since {text:?}: give a duration such as 30s, 5m or 2h, or an RFC 3339 time such as 2026-12-16T09:30:00Z or 2026-12-16T09:30:00+02:00"
        ))
    })
}

fn parse_time(text: &str) -> Option<SystemTime> {
    let offset_at = text.len().checked_sub(6)?;
    let (local, offset) = match (text.get(offset_at..), text.get(..offset_at)) {
        (Some(offset), Some(local))
            if offset.starts_with(['+', '-']) && offset.as_bytes()[3] == b':' =>
        {
            (local, offset)
        }
        _ => return humantime::parse_rfc3339_weak(text).ok(),
    };
    let hours: u64 = offset.get(1..3)?.parse().ok()?;
    let minutes: u64 = offset.get(4..6)?.parse().ok()?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    let shift = Duration::from_secs(hours * 3600 + minutes * 60);
    let time = humantime::parse_rfc3339_weak(local).ok()?;
    if offset.starts_with('+') {
        time.checked_sub(shift)
    } else {
        time.checked_add(shift)
    }
}

struct Printer {
    json: bool,
    prefix: bool,
    width: usize,
}

impl Printer {
    fn push(&self, out: &mut String, entry: &Entry) {
        if self.json {
            let line = LogOutput {
                service: entry.service.clone(),
                time: entry.time.clone(),
                line: entry.text.clone(),
            };
            if let Ok(text) = arri::json::to_string(&line) {
                out.push_str(&text);
                out.push('\n');
            }
        } else if self.prefix {
            out.push_str(&format!(
                "{} {:<width$}  {}\n",
                entry.time,
                entry.service,
                entry.text,
                width = self.width
            ));
        } else {
            out.push_str(&format!("{} {}\n", entry.time, entry.text));
        }
    }

    fn flush(&self, out: &mut String) -> Result<()> {
        emit(out)?;
        out.clear();
        Ok(())
    }
}

fn follow(
    lines: Receiver<Followed>,
    mut last_read: BTreeMap<String, LastRead>,
    since: Option<&str>,
    printer: &Printer,
) -> Result<Exit> {
    let mut out = String::new();
    for line in lines {
        let line = line?;
        if since.is_some_and(|since| line.time.as_str() < since) {
            continue;
        }
        if let Some(read) = last_read.get_mut(&line.service) {
            if line.time < read.time {
                continue;
            }
            if line.time == read.time {
                if let Some(position) = read.texts.iter().position(|text| *text == line.line) {
                    read.texts.remove(position);
                    continue;
                }
            } else {
                last_read.remove(&line.service);
            }
        }
        printer.push(
            &mut out,
            &Entry {
                service: line.service,
                time: line.time,
                text: line.line,
            },
        );
        printer.flush(&mut out)?;
    }
    Ok(Exit::Success)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_with_offsets_are_converted_to_utc() {
        let utc = |text: &str| parse_time(text).map(rfc3339);
        assert_eq!(
            utc("2026-12-16T09:30:00Z").as_deref(),
            Some("2026-12-16T09:30:00.000Z")
        );
        assert_eq!(
            utc("2026-12-16T11:30:00+02:00").as_deref(),
            Some("2026-12-16T09:30:00.000Z")
        );
        assert_eq!(
            utc("2026-12-16T03:30:00-06:00").as_deref(),
            Some("2026-12-16T09:30:00.000Z")
        );
        assert_eq!(utc("2026-12-16T09:30:00+25:00"), None);
        assert_eq!(utc("yesterday"), None);
    }
}
