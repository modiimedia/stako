use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};

use stako_state::StackEntry;

use crate::cli::RunArgs;
use crate::context::Ctx;
use crate::error::{CliError, Exit, Result};
use crate::launch::{
    LaunchOptions, Phase, PhaseGuard, launch, park_forever, prepare, print_failure,
    remove_on_interrupt, start_failure, wait_until_ready,
};
use crate::signals;
use crate::teardown;

pub fn run(ctx: &Ctx, args: RunArgs) -> Result<Exit> {
    let stako_failed = |error: CliError| error.with_exit(Exit::Code(Exit::STAKO_FAILED));
    let options = LaunchOptions {
        name: None,
        default_ports: false,
        start: args.start.clone(),
    };
    let prepared = prepare(&options).map_err(stako_failed)?;
    let signals = signals::install().map_err(|error| stako_failed(error.into()))?;
    let mut launched = launch(ctx, &options, prepared).map_err(stako_failed)?;
    let entry = launched.entry.clone();
    let guard = PhaseGuard::new();
    let child_pid = Arc::new(AtomicI32::new(0));
    let forward_to = child_pid.clone();
    let forwarding_guard = guard.clone();
    let stack_name = entry.name.clone();
    remove_on_interrupt(
        signals,
        ctx.paths.clone(),
        entry.clone(),
        launched.process.child.id(),
        guard.clone(),
        move |received| match forwarding_guard.get() {
            Phase::Running => {
                let pid = forward_to.load(Ordering::SeqCst);
                if pid > 0 && received.sent_by_a_process() {
                    unsafe {
                        libc::kill(pid, received.signal);
                    }
                }
            }
            _ => eprintln!("stako: still removing stack {stack_name}"),
        },
    )
    .map_err(|error| stako_failed(error.into()))?;
    eprintln!(
        "Starting throwaway stack {} ({} services)",
        entry.name,
        launched.stack.services.len()
    );
    let ready = wait_until_ready(&mut launched, false);
    if let Err(error) = ready {
        if guard.advance(Phase::Finished) == Phase::Interrupted {
            park_forever();
        }
        let failure = start_failure(&ctx.paths, &entry, &error);
        print_failure(&entry, &failure);
        finish(ctx, &entry, args.keep, "it failed to start");
        return Err(CliError::silent(Exit::Code(Exit::STAKO_FAILED)));
    }
    if guard.advance(Phase::Running) == Phase::Interrupted {
        park_forever();
    }
    let status = run_child(&args, &launched.stack.client_env, &child_pid);
    guard.advance(Phase::Finished);
    let exit = match status {
        Ok(status) => exit_for(status),
        Err(error) => {
            let code = if error.kind() == io::ErrorKind::NotFound {
                Exit::NOT_FOUND
            } else {
                Exit::CANNOT_RUN
            };
            eprintln!(
                "stako: could not run {}: {error}",
                args.command[0].to_string_lossy()
            );
            code
        }
    };
    let failed = exit != 0;
    finish(ctx, &entry, args.keep && failed, "the command failed");
    Ok(Exit::Code(exit))
}

fn run_child(
    args: &RunArgs,
    env: &std::collections::BTreeMap<String, String>,
    child_pid: &AtomicI32,
) -> io::Result<ExitStatus> {
    let mut command = Command::new(&args.command[0]);
    command.args(&args.command[1..]).envs(env);
    let mut child = command.spawn()?;
    child_pid.store(i32::try_from(child.id()).unwrap_or(0), Ordering::SeqCst);
    let status = child.wait();
    child_pid.store(0, Ordering::SeqCst);
    status
}

fn exit_for(status: ExitStatus) -> u8 {
    match (status.code(), status.signal()) {
        (Some(code), _) => u8::try_from(code & 0xff).unwrap_or(1),
        (None, Some(signal)) => signals::exit_code_for(signal),
        (None, None) => 1,
    }
}

fn finish(ctx: &Ctx, entry: &StackEntry, keep: bool, why: &str) {
    if keep {
        eprintln!(
            "stako: keeping stack {} because {why} (--keep); remove it with `stako {} down`",
            entry.name, entry.name
        );
        return;
    }
    match teardown::remove(&ctx.paths, entry, None) {
        Ok(_) => eprintln!("Removed stack {}", entry.name),
        Err(error) => eprintln!(
            "stako: could not remove stack {}: {error}\nRemove it with `stako {} down`, or `stako prune`.",
            entry.name, entry.name
        ),
    }
}
