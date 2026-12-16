use std::fmt::Write as _;

use stako_state::{StackEntry, StackState};
use stako_supervisor::ServiceStatus;

use crate::cli::JsonArgs;
use crate::context::{Ctx, observe, stack_info};
use crate::error::{Exit, Result};
use crate::format::Table;
use crate::output::{StackInfo, emit, print_json};

pub fn status(ctx: &Ctx, entry: &StackEntry, args: JsonArgs) -> Result<Exit> {
    ctx.touch(entry);
    let observed = observe(&ctx.paths, entry);
    let info = stack_info(&ctx.paths, entry, &observed);
    if args.json {
        print_json(&info)?;
        return Ok(Exit::Success);
    }
    let mut out = render(&info);
    if let Some(note) = &observed.note {
        let _ = writeln!(out, "\nNote: {note}");
    }
    emit(&out)?;
    Ok(Exit::Success)
}

fn render(info: &StackInfo) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{} ({}): {}", info.name, info.id, info.state);
    let _ = writeln!(out, "  manifest {} ({})", info.manifest, info.manifest_path);
    let _ = writeln!(out, "  owner    {}", info.owner);
    if let Some(purpose) = &info.purpose {
        let _ = writeln!(out, "  purpose  {purpose}");
    }
    if let Some(profile) = &info.profile {
        let _ = writeln!(out, "  profile  {profile}");
    }
    if let Some(pid) = info.supervisor_pid {
        let _ = writeln!(out, "  supervisor pid {pid}");
    }
    if info.state == StackState::Crashed {
        let _ = writeln!(
            out,
            "\nIts supervisor is gone. Logs are still readable with `stako {name} logs`; remove it with `stako {name} down` or `stako prune`.",
            name = info.name
        );
        return out;
    }
    if info.services.is_empty() {
        return out;
    }
    out.push('\n');
    out.push_str(&services_table(&info.services));
    out
}

pub fn services_table(services: &[ServiceStatus]) -> String {
    let mut table = Table::new([
        "SERVICE", "STATE", "HEALTH", "PID", "RESTARTS", "PORTS", "URL", "MESSAGE",
    ]);
    for service in services {
        let ports: Vec<String> = service
            .ports
            .iter()
            .map(|(name, port)| format!("{name}={port}"))
            .collect();
        table.row(vec![
            service.name.clone(),
            service.state.to_string(),
            format!("{:?}", service.health).to_lowercase(),
            service
                .pid
                .map(|pid| pid.to_string())
                .unwrap_or_else(|| "—".to_owned()),
            service.restarts.to_string(),
            if ports.is_empty() {
                "—".to_owned()
            } else {
                ports.join(",")
            },
            service.url.clone().unwrap_or_else(|| "—".to_owned()),
            service.message.clone().unwrap_or_default(),
        ]);
    }
    table.render()
}
