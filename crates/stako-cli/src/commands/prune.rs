use std::time::{Duration, SystemTime};

use stako_state::{Liveness, StackEntry, liveness};

use crate::cli::PruneArgs;
use crate::context::{Ctx, last_activity};
use crate::error::{Exit, Result};
use crate::format::short_duration;
use crate::output::{PruneOutput, RemovalReason, RemovedStack, emit, print_json};
use crate::teardown::{self, Removal, poll_lock};

const CRASH_SETTLE: Duration = Duration::from_millis(500);

enum Reason {
    Crashed,
    Idle(Duration),
}

impl Reason {
    fn kind(&self) -> RemovalReason {
        match self {
            Reason::Crashed => RemovalReason::Crashed,
            Reason::Idle(_) => RemovalReason::Idle,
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
        let reason = match reason(ctx, entry, args.idle, now) {
            Ok(Some(reason)) => reason,
            Ok(None) => continue,
            Err(error) => {
                failed = true;
                if !args.json {
                    eprintln!("stako: could not check {}: {error}", entry.name);
                }
                continue;
            }
        };
        let mut result = RemovedStack {
            id: entry.id.clone(),
            name: entry.name.clone(),
            owner: entry.owner.clone(),
            reason: reason.kind(),
            removed: false,
            error: None,
            leftover_processes: 0,
        };
        if args.dry_run {
            if !args.json {
                let _ = emit(&format!(
                    "Would remove {} ({}, owner {})\n",
                    entry.name,
                    reason.describe(),
                    entry.owner
                ));
            }
            results.push(result);
            continue;
        }
        match remove(ctx, entry, &reason) {
            Ok(Outcome::Removed(removal)) => {
                result.removed = true;
                result.leftover_processes = removal.leftover_processes;
                if !args.json {
                    let leftovers = match removal.leftover_processes {
                        0 => String::new(),
                        1 => ", stopped 1 leftover process group".to_owned(),
                        count => format!(", stopped {count} leftover process groups"),
                    };
                    let by_another = if removal.already_removed {
                        ", by another stako"
                    } else {
                        ""
                    };
                    let _ = emit(&format!(
                        "Removed {} ({}{leftovers}{by_another})\n",
                        entry.name,
                        reason.describe()
                    ));
                }
            }
            Ok(Outcome::Busy) => {
                let message = "another stako is removing it".to_owned();
                if !args.json {
                    eprintln!("stako: skipped {}: {message}", entry.name);
                }
                result.error = Some(message);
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
        let _ = print_json(&PruneOutput {
            dry_run: args.dry_run,
            stacks: results,
        });
    } else if results.is_empty() && !failed {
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

enum Outcome {
    Removed(Removal),
    Busy,
}

fn remove(ctx: &Ctx, entry: &StackEntry, reason: &Reason) -> Result<Outcome> {
    let gone = || -> Result<bool> { Ok(ctx.registry()?.by_id(&entry.id).is_none()) };
    let already_removed = Removal {
        already_removed: true,
        ..Removal::default()
    };
    let removal = match reason {
        Reason::Crashed => match poll_lock(&ctx.paths, &entry.id, CRASH_SETTLE) {
            Ok(Some(lock)) => teardown::remove_crashed(&ctx.paths, entry, lock),
            Ok(None) => return Ok(Outcome::Busy),
            Err(error) => Err(error),
        },
        Reason::Idle(_) => teardown::remove(&ctx.paths, entry, None),
    };
    match removal {
        Ok(removal) => Ok(Outcome::Removed(removal)),
        Err(_) if gone()? => Ok(Outcome::Removed(already_removed)),
        Err(error) => Err(error),
    }
}

fn reason(
    ctx: &Ctx,
    entry: &StackEntry,
    idle: Option<Duration>,
    now: SystemTime,
) -> Result<Option<Reason>> {
    match liveness(&ctx.paths, &entry.id) {
        Ok(Liveness::Crashed) => return Ok(Some(Reason::Crashed)),
        Ok(Liveness::Alive) => {}
        Err(stako_state::Error::StackNotFound(_)) => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let Some(idle_limit) = idle else {
        return Ok(None);
    };
    let Some(last) = last_activity(&ctx.paths, entry) else {
        return Ok(None);
    };
    let idle_for = now.duration_since(last).unwrap_or_default();
    Ok((idle_for > idle_limit).then_some(Reason::Idle(idle_for)))
}
