use std::path::{Path, PathBuf};
use std::time::SystemTime;

use stako_manifest::Manifest;
use stako_state::{MachineConfig, PortPlan, StackEntry};

use crate::cli::LsArgs;
use crate::context::{Ctx, observe, stack_info};
use crate::error::{Exit, Result};
use crate::format::{Table, age, ago};
use crate::output::{StackInfo, StackList, emit, print_json};
use crate::owner::parse_labels;

pub fn ls(ctx: &Ctx, args: LsArgs) -> Result<Exit> {
    let labels = parse_labels(&args.labels)?;
    let here = if args.here {
        Some(canonical(&Manifest::find(&std::env::current_dir()?)?))
    } else {
        None
    };
    warn_about_ephemeral_overlap();
    let registry = ctx.registry()?;
    let mut entries: Vec<&StackEntry> = registry
        .stacks
        .iter()
        .filter(|entry| !args.mine || entry.owner == ctx.owner)
        .filter(|entry| {
            here.as_ref()
                .is_none_or(|path| canonical(Path::new(&entry.manifest_path)) == *path)
        })
        .filter(|entry| {
            labels
                .iter()
                .all(|(key, value)| entry.labels.get(key) == Some(value))
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let stacks = observe_all(ctx, &entries);
    if args.json {
        print_json(&StackList { stacks })?;
        return Ok(Exit::Success);
    }
    if stacks.is_empty() {
        eprintln!("No stacks. Start one with `stako up`.");
        return Ok(Exit::Success);
    }
    emit(&render(&stacks, args.long));
    Ok(Exit::Success)
}

pub fn warn_about_ephemeral_overlap() {
    if let Ok(config) = MachineConfig::load()
        && let Some(overlap) = PortPlan::for_machine(&config).ephemeral_overlap()
    {
        eprintln!(
            "stako: warning: the port pool {} overlaps the OS ephemeral port range at {overlap}, so those ports are never leased; move the pool in the machine config",
            config.ports.pool
        );
    }
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn observe_all(ctx: &Ctx, entries: &[&StackEntry]) -> Vec<StackInfo> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = entries
            .iter()
            .map(|entry| {
                scope.spawn(|| {
                    let observed = observe(&ctx.paths, entry);
                    stack_info(&ctx.paths, entry, &observed)
                })
            })
            .collect();
        handles
            .into_iter()
            .zip(entries)
            .map(|(handle, entry)| {
                handle.join().unwrap_or_else(|_| {
                    let observed = observe(&ctx.paths, entry);
                    stack_info(&ctx.paths, entry, &observed)
                })
            })
            .collect()
    })
}

fn time(text: &str) -> Option<SystemTime> {
    humantime::parse_rfc3339_weak(text).ok()
}

fn render(stacks: &[StackInfo], long: bool) -> String {
    let now = SystemTime::now();
    let mut table = if long {
        Table::new([
            "NAME", "ID", "MANIFEST", "OWNER", "STATE", "AGE", "ACTIVE", "PROFILE", "PORTS",
            "SOURCE", "LABELS", "PURPOSE",
        ])
    } else {
        Table::new([
            "NAME", "MANIFEST", "OWNER", "STATE", "AGE", "ACTIVE", "PURPOSE",
        ])
    };
    for stack in stacks {
        let purpose = stack.purpose.clone().unwrap_or_else(|| "—".to_owned());
        let created = age(time(&stack.created_at), now);
        let active = ago(time(&stack.last_activity), now);
        if long {
            let ports = match (stack.ports.first(), stack.ports.last()) {
                (Some(first), Some(last)) if stack.default_ports => {
                    format!("default ({}…{})", first.port, last.port)
                }
                (Some(_), Some(_)) => {
                    let low = stack.ports.iter().map(|port| port.port).min().unwrap_or(0);
                    let high = stack.ports.iter().map(|port| port.port).max().unwrap_or(0);
                    format!("{low}-{high}")
                }
                _ => "—".to_owned(),
            };
            let labels: Vec<String> = stack
                .labels
                .iter()
                .filter(|(key, _)| key.as_str() != crate::owner::PURPOSE_LABEL)
                .map(|(key, value)| format!("{key}={value}"))
                .collect();
            table.row(vec![
                stack.name.clone(),
                stack.id.clone(),
                stack.manifest.clone(),
                stack.owner.clone(),
                stack.state.to_string(),
                created,
                active,
                stack.profile.clone().unwrap_or_else(|| "—".to_owned()),
                ports,
                stack.source_dir.clone(),
                if labels.is_empty() {
                    "—".to_owned()
                } else {
                    labels.join(",")
                },
                purpose,
            ]);
        } else {
            table.row(vec![
                stack.name.clone(),
                stack.manifest.clone(),
                stack.owner.clone(),
                stack.state.to_string(),
                created,
                active,
                purpose,
            ]);
        }
    }
    table.render()
}
