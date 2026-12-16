use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use stako_state::StackEntry;
use stako_supervisor::{Client, ClientError, LogFollower, StackFile};

use crate::cli::LogsArgs;
use crate::context::Ctx;
use crate::error::{CliError, Exit, Result};
use crate::format::rfc3339;
use crate::logread::{Entry, logged_services, merged_entries};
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
            Ok(client) => Some(client.follow_logs(&services_for_request(&args, &services))?),
            Err(ClientError::NotRunning { .. }) => None,
            Err(error) => return Err(error.into()),
        }
    } else {
        None
    };
    let entries = merged_entries(&ctx.paths, &entry.id, &services, since.as_deref(), limit)?;
    let printer = Printer {
        json: args.json,
        prefix: services.len() > 1,
        width: services.iter().map(String::len).max().unwrap_or(0),
    };
    let mut out = String::new();
    for line in &entries {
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
    follow(follower, &entries, &printer)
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
    match humantime::parse_rfc3339_weak(text) {
        Ok(time) => Ok(rfc3339(time)),
        Err(_) => Err(CliError::usage(format!(
            "invalid --since {text:?}: give a duration such as 30s, 5m or 2h, or an RFC 3339 time"
        ))),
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
        emit(out);
        out.clear();
        Ok(())
    }
}

fn follow(mut follower: LogFollower, printed: &[Entry], printer: &Printer) -> Result<Exit> {
    let mut seen: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for entry in printed {
        let last = seen
            .entry(entry.service.clone())
            .or_insert_with(|| (entry.time.clone(), Vec::new()));
        if entry.time > last.0 {
            *last = (entry.time.clone(), Vec::new());
        }
        if entry.time == last.0 {
            last.1.push(entry.text.clone());
        }
    }
    let mut out = String::new();
    loop {
        let line = match follower.next_line() {
            Ok(Some(line)) => line,
            Ok(None) => return Ok(Exit::Success),
            Err(error) => return Err(error.into()),
        };
        if let Some((time, texts)) = seen.get_mut(&line.service) {
            if line.time < *time {
                continue;
            }
            if line.time == *time {
                if let Some(position) = texts.iter().position(|text| *text == line.line) {
                    texts.remove(position);
                    continue;
                }
            } else {
                seen.remove(&line.service);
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
}
