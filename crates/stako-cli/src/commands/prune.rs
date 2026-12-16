use std::time::{Duration, SystemTime};

use stako_state::{StackEntry, StackState};

use crate::cli::PruneArgs;
use crate::context::{Ctx, last_activity, observe};
use crate::error::{CliError, Exit, Result};
use crate::format::short_duration;
use crate::output::{PruneOutput, RemovedStack, emit, print_json};
use crate::teardown::{self, poll_lock};

const CRASH_SETTLE: Duration = Duration::from_millis(500);

enum Reason {
    Crashed,
    Idle(Duration),
}

impl Reason {
    fn label(&self) -> &'static str {
        match self {
            Reason::Crashed => "crashed",
            Reason::Idle(_) => "idle",
        }
    }

    fn describe(&self) -> String {
        match self {
            Reason::Crashed => "crashed".to_owned(),
            Reason::Idle(idle) => format!("idle for {}", short_duration(*idle)),
        }
    }
}

pub fn prune(ctx: &Ctx, args: PruneArgs) -> Result<Exit> {
    let registry = ctx.registry()?;
    let now = SystemTime::now();
    let mut entries: Vec<&StackEntry> = registry
        .stacks
        .iter()
        .filter(|entry| args.all_owners || entry.owner == ctx.owner)
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let mut results = Vec::new();
    let mut failed = false;
    for entry in entries {
        let Some(reason) = reason(ctx, entry, args.idle, now) else {
            continue;
        };
        let mut result = RemovedStack {
            id: entry.id.clone(),
            name: entry.name.clone(),
            owner: entry.owner.clone(),
            reason: reason.label().to_owned(),
            removed: false,
            error: None,
            leftover_processes: 0,
        };
        if args.dry_run {
            if !args.json {
                emit(&format!(
                    "Would remove {} ({}, owner {})\n",
                    entry.name,
                    reason.describe(),
                    entry.owner
                ));
            }
            results.push(result);
            continue;
        }
        let removal = match reason {
            Reason::Crashed => match poll_lock(&ctx.paths, &entry.id, CRASH_SETTLE) {
                Ok(Some(lock)) => teardown::remove_crashed(&ctx.paths, entry, lock),
                Ok(None) => Err(CliError::failed(
                    "its supervisor started running again; left alone",
                )),
                Err(error) => Err(error),
            },
            Reason::Idle(_) => teardown::remove(&ctx.paths, entry, None),
        };
        match removal {
            Ok(removal) => {
                result.removed = true;
                result.leftover_processes = removal.leftover_processes;
                if !args.json {
                    let leftovers = match removal.leftover_processes {
                        0 => String::new(),
                        1 => ", stopped 1 leftover process group".to_owned(),
                        count => format!(", stopped {count} leftover process groups"),
                    };
                    emit(&format!(
                        "Removed {} ({}{leftovers})\n",
                        entry.name,
                        reason.describe()
                    ));
                }
            }
            Err(error) => {
                failed = true;
                if !args.json {
                    eprintln!("stako: could not remove {}: {error}", entry.name);
                }
                result.error = Some(error.message);
            }
        }
        results.push(result);
    }
    if args.json {
        print_json(&PruneOutput {
            dry_run: args.dry_run,
            stacks: results,
        })?;
    } else if results.is_empty() {
        let scope = if args.all_owners {
            "No stacks"
        } else {
            "None of your stacks"
        };
        let what = if args.idle.is_some() {
            "crashed or idle"
        } else {
            "crashed"
        };
        eprintln!("{scope} are {what}; nothing to prune.");
    }
    Ok(if failed { Exit::Failure } else { Exit::Success })
}

fn reason(
    ctx: &Ctx,
    entry: &StackEntry,
    idle: Option<Duration>,
    now: SystemTime,
) -> Option<Reason> {
    if observe(&ctx.paths, entry).state == StackState::Crashed {
        return Some(Reason::Crashed);
    }
    let idle_limit = idle?;
    let last = last_activity(&ctx.paths, entry)?;
    let idle_for = now.duration_since(last).unwrap_or_default();
    (idle_for > idle_limit).then_some(Reason::Idle(idle_for))
}
