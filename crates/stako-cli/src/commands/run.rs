use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, ExitStatus};
use std::sync::{Arc, Mutex, MutexGuard};

use stako_manifest::ResolvedStack;
use stako_state::StackEntry;

use crate::cli::RunArgs;
use crate::context::Ctx;
use crate::environment::with_stack_env;
use crate::error::{CliError, Exit, Result};
use crate::launch::{
    LaunchOptions, Phase, PhaseGuard, launch, park_forever, prepare, print_failure,
    remove_on_interrupt, start_failure, wait_until_ready,
};
use crate::signals;
use crate::teardown::{self, SupervisorPid};

pub const FORWARDED: [libc::c_int; 1] = [libc::SIGTERM];

#[derive(Debug, Default)]
struct Slot {
    pid: Option<libc::pid_t>,
    pending: Vec<libc::c_int>,
    exited: bool,
}

#[derive(Debug, Clone, Default)]
struct ChildSlot {
    slot: Arc<Mutex<Slot>>,
}

impl ChildSlot {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn forward(&self, signal: libc::c_int) {
        let mut slot = self.lock();
        match slot.pid {
            Some(pid) => unsafe {
                libc::kill(pid, signal);
            },
            None if !slot.exited => slot.pending.push(signal),
            None => {}
        }
    }

    fn started(&self, child: &Child) {
        let mut slot = self.lock();
        let pid = libc::pid_t::try_from(child.id()).ok();
        slot.pid = pid;
        if let Some(pid) = pid {
            for signal in std::mem::take(&mut slot.pending) {
                unsafe {
                    libc::kill(pid, signal);
                }
            }
        }
    }

    fn exited(&self) {
        let mut slot = self.lock();
        slot.pid = None;
        slot.exited = true;
        slot.pending.clear();
    }
}

pub fn run(ctx: &Ctx, args: RunArgs) -> Result<Exit> {
    let options = LaunchOptions {
        name: None,
        default_ports: false,
        start: args.start.clone(),
    };
    let prepared = prepare(&ctx.paths, &options)?;
    let mut launched = launch(ctx, &options, prepared)?;
    let entry = launched.entry.clone();
    let guard = PhaseGuard::new();
    let child = ChildSlot::default();
    let forwarding = child.clone();
    let forwarding_guard = guard.clone();
    let stack_name = entry.name.clone();
    remove_on_interrupt(
        &mut launched,
        &ctx.paths,
        &guard,
        move |signal| match forwarding_guard.get() {
            Phase::Running if FORWARDED.contains(&signal) => forwarding.forward(signal),
            Phase::Removing => eprintln!("stako: still removing stack {stack_name}"),
            _ => {}
        },
    )?;
    eprintln!(
        "Starting throwaway stack {} ({} services)",
        entry.name,
        launched.stack.services.len()
    );
    let supervisor = launched.supervisor;
    let ready = wait_until_ready(&mut launched, false);
    if let Err(error) = ready {
        if guard.advance(Phase::Finished) == Phase::Interrupted {
            park_forever();
        }
        let failure = start_failure(&ctx.paths, &entry, &error);
        print_failure(&entry, &failure);
        let _ = finish(
            ctx,
            &entry,
            supervisor,
            &guard,
            args.keep,
            "it failed to start",
        );
        return Err(CliError::silent(Exit::Code(Exit::STAKO_FAILED)));
    }
    if guard.advance(Phase::Running) == Phase::Interrupted {
        park_forever();
    }
    let status = run_child(&args, &launched.stack, &child);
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
    let removed = finish(
        ctx,
        &entry,
        supervisor,
        &guard,
        args.keep && failed,
        "the command failed",
    );
    if !removed && !failed {
        return Ok(Exit::Code(Exit::STAKO_FAILED));
    }
    Ok(Exit::Code(exit))
}

fn run_child(args: &RunArgs, stack: &ResolvedStack, slot: &ChildSlot) -> io::Result<ExitStatus> {
    let mut command = Command::new(&args.command[0]);
    command.args(&args.command[1..]);
    with_stack_env(&mut command, stack);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            slot.exited();
            return Err(error);
        }
    };
    slot.started(&child);
    let waited = wait_without_reaping(&child);
    slot.exited();
    let status = child.wait();
    waited.and(status)
}

fn wait_without_reaping(child: &Child) -> io::Result<()> {
    let pid = libc::id_t::from(child.id());
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result =
            unsafe { libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT) };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn exit_for(status: ExitStatus) -> u8 {
    match (status.code(), status.signal()) {
        (Some(code), _) => u8::try_from(code & 0xff).unwrap_or(1),
        (None, Some(signal)) => signals::exit_code_for(signal),
        (None, None) => 1,
    }
}

fn finish(
    ctx: &Ctx,
    entry: &StackEntry,
    supervisor: Option<SupervisorPid>,
    guard: &PhaseGuard,
    keep: bool,
    why: &str,
) -> bool {
    if keep {
        eprintln!(
            "stako: keeping stack {} because {why} (--keep); remove it with `stako {} down`",
            entry.name, entry.name
        );
        return true;
    }
    guard.advance(Phase::Removing);
    match teardown::remove(&ctx.paths, entry, supervisor) {
        Ok(_) => {
            eprintln!("Removed stack {}", entry.name);
            true
        }
        Err(error) => {
            eprintln!(
                "stako: could not remove stack {}: {error}\nRemove it with `stako {} down`, or `stako prune`.",
                entry.name, entry.name
            );
            false
        }
    }
}
