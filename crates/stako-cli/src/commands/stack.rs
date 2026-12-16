use std::fmt::Write as _;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;

use stako_manifest::ResolvedStack;
use stako_state::StackEntry;
use stako_supervisor::{Client, ClientError, ErrorKind, ServiceStatus, StackFile};

use crate::cli::{ExecArgs, ForceArgs, JsonArgs, ServicesArgs};
use crate::commands::status::services_table;
use crate::context::{Ctx, observe};
use crate::environment::{check_env, with_stack_env};
use crate::error::{CliError, Exit, Result};
use crate::format::shell_quote;
use crate::launch::FAILURE_LOG_LINES;
use crate::logread::last_lines;
use crate::output::{RemovalReason, RemovedOutput, RemovedStack, ServicesOutput, emit, print_json};
use crate::teardown;

pub fn stack_env(ctx: &Ctx, entry: &StackEntry) -> Result<ResolvedStack> {
    let file = StackFile::read(&ctx.paths, &entry.id).map_err(|error| {
        CliError::failed(format!(
            "could not read the environment of stack {}: {error}",
            entry.name
        ))
    })?;
    check_env(&file.stack.client_env).map_err(|problem| {
        CliError::failed(format!(
            "the environment of stack {} is damaged: {problem}",
            entry.name
        ))
    })?;
    Ok(file.stack)
}

pub fn exec(ctx: &Ctx, entry: &StackEntry, args: ExecArgs) -> Result<Exit> {
    let stack = stack_env(ctx, entry)?;
    ctx.touch(entry);
    let mut command = Command::new(&args.command[0]);
    command.args(&args.command[1..]);
    with_stack_env(&mut command, &stack);
    let error = command.exec();
    let code = if error.kind() == io::ErrorKind::NotFound {
        Exit::NOT_FOUND
    } else {
        Exit::CANNOT_RUN
    };
    Err(CliError::new(
        Exit::Code(code),
        format!(
            "could not run {}: {error}",
            args.command[0].to_string_lossy()
        ),
    ))
}

pub fn env(ctx: &Ctx, entry: &StackEntry, args: JsonArgs) -> Result<Exit> {
    let env = stack_env(ctx, entry)?.client_env;
    ctx.touch(entry);
    if args.json {
        return print_json(&env).map(|_| Exit::Success);
    }
    let mut out = String::new();
    for (name, value) in &env {
        let _ = writeln!(out, "export {name}={}", shell_quote(value));
    }
    emit(&out)?;
    Ok(Exit::Success)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
}

impl Action {
    fn verb(self) -> &'static str {
        match self {
            Action::Start => "Started",
            Action::Stop => "Stopped",
            Action::Restart => "Restarted",
        }
    }
}

pub fn connect(ctx: &Ctx, entry: &StackEntry) -> Result<Client> {
    match Client::connect(&ctx.paths, &entry.id) {
        Ok(client) => Ok(client),
        Err(ClientError::NotRunning { .. }) => {
            let state = observe(&ctx.paths, entry).state;
            Err(CliError::failed(format!(
                "stack {} is {state}, so its services can't be changed; see `stako {} status`",
                entry.name, entry.name
            )))
        }
        Err(error) => Err(error.into()),
    }
}

pub fn control(ctx: &Ctx, entry: &StackEntry, action: Action, args: ServicesArgs) -> Result<Exit> {
    ctx.check_owner(entry, args.force)?;
    ctx.touch(entry);
    let mut client = connect(ctx, entry)?;
    let result = match action {
        Action::Start => client.start(&args.services),
        Action::Stop => client.stop(&args.services),
        Action::Restart => client.restart(&args.services),
    };
    report(ctx, entry, action, &args.services, args.json, result)
}

pub fn report(
    ctx: &Ctx,
    entry: &StackEntry,
    action: Action,
    names: &[String],
    json: bool,
    result: Result<Vec<ServiceStatus>, ClientError>,
) -> Result<Exit> {
    let services = match result {
        Ok(services) => services,
        Err(ClientError::Rejected(reply)) if reply.kind == ErrorKind::ServiceFailed => {
            eprintln!("stako: {}", reply.message);
            if let Some(service) = &reply.service {
                let lines = last_lines(&ctx.paths, &entry.id, service, FAILURE_LOG_LINES);
                if !lines.is_empty() {
                    eprintln!("\nLast {} lines of {service}'s log:", lines.len());
                    for line in lines {
                        eprintln!("  {line}");
                    }
                }
            }
            return Err(CliError::silent(Exit::Failure));
        }
        Err(ClientError::Rejected(reply)) if reply.kind == ErrorKind::UnknownService => {
            return Err(CliError::usage(reply.message));
        }
        Err(error) => return Err(error.into()),
    };
    if json {
        print_json(&ServicesOutput {
            stack: entry.name.clone(),
            services,
        })?;
        return Ok(Exit::Success);
    }
    eprintln!(
        "{} {} in stack {}",
        action.verb(),
        names.join(", "),
        entry.name
    );
    emit(&services_table(&services))?;
    Ok(Exit::Success)
}

pub fn down(ctx: &Ctx, entry: &StackEntry, args: ForceArgs) -> Result<Exit> {
    ctx.check_owner(entry, args.force)?;
    ctx.touch(entry);
    if !args.json {
        eprintln!("Stopping stack {}", entry.name);
    }
    let removal = teardown::remove(&ctx.paths, entry, None)?;
    if removal.already_removed {
        return Err(CliError::new(
            Exit::NotFound,
            format!("stack {} was removed by another stako", entry.name),
        ));
    }
    if args.json {
        print_json(&RemovedOutput {
            removed: RemovedStack {
                id: entry.id.clone(),
                name: entry.name.clone(),
                owner: entry.owner.clone(),
                reason: RemovalReason::Down,
                removed: true,
                error: None,
                leftover_processes: removal.leftover_processes,
            },
        })?;
    } else {
        emit(&format!("Removed stack {}\n", entry.name))?;
    }
    Ok(Exit::Success)
}
