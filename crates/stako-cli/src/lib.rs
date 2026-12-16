pub mod cli;
mod commands;
mod context;
mod environment;
pub mod error;
mod format;
mod grammar;
mod launch;
mod logread;
pub mod output;
mod owner;
mod signals;
mod teardown;

use std::ffi::OsString;
use std::process::ExitCode;

use clap::Parser;
use stako_state::{Paths, Registry};
use stako_supervisor::{StackFile, SuperviseArgs, supervise};

use crate::cli::{Cli, Command, SUPERVISE_COMMAND};
use crate::commands::stack::Action;
use crate::context::{Ctx, find_stack};
use crate::error::{CliError, Exit, Result};
use crate::grammar::Names;
use crate::owner::{STACK_ENV, non_empty_env};

pub fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == SUPERVISE_COMMAND) {
        return run_supervisor(&args);
    }
    match run(args) {
        Ok(exit) => exit.into(),
        Err(error) => {
            if !error.message.is_empty() {
                eprintln!("stako: {}", error.message);
            }
            error.exit.into()
        }
    }
}

fn run_supervisor(args: &[OsString]) -> ExitCode {
    let Some(id) = args.get(1).and_then(|id| id.to_str()) else {
        eprintln!("stako: {SUPERVISE_COMMAND} needs a stack id");
        return Exit::Usage.into();
    };
    let paths = match Paths::from_env() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("stako: {error}");
            return Exit::Failure.into();
        }
    };
    let supervised = unsafe { SuperviseArgs::from_inherited_fds(paths, id) }.and_then(supervise);
    match supervised {
        Ok(()) => Exit::Success.into(),
        Err(error) => {
            eprintln!("stako: {error}");
            Exit::Failure.into()
        }
    }
}

struct RegistryNames {
    paths: Option<Paths>,
    registry: Option<Registry>,
}

impl RegistryNames {
    fn load() -> RegistryNames {
        let paths = Paths::from_env().ok();
        let registry = paths.as_ref().and_then(|paths| Registry::load(paths).ok());
        RegistryNames { paths, registry }
    }
}

impl Names for RegistryNames {
    fn is_stack(&self, word: &str) -> bool {
        self.registry
            .as_ref()
            .is_some_and(|registry| find_stack(registry, word).is_some())
    }

    fn is_service_of_current_stack(&self, word: &str) -> bool {
        let (Some(paths), Some(registry), Some(current)) =
            (&self.paths, &self.registry, non_empty_env(STACK_ENV))
        else {
            return false;
        };
        let Some(entry) = find_stack(registry, &current) else {
            return false;
        };
        StackFile::read(paths, &entry.id).is_ok_and(|file| file.stack.services.contains_key(word))
    }
}

fn run(args: Vec<OsString>) -> Result<Exit> {
    let split = grammar::split(args, &RegistryNames::load())?;
    let cli = match Cli::try_parse_from(std::iter::once(OsString::from("stako")).chain(split.rest))
    {
        Ok(cli) => cli,
        Err(error) => {
            let _ = error.print();
            return Ok(if error.use_stderr() {
                Exit::Usage
            } else {
                Exit::Success
            });
        }
    };
    let runs_a_command = matches!(cli.command, Command::Run(_) | Command::Exec(_));
    dispatch(split.stack, cli.command).map_err(|error| {
        if runs_a_command && error.exit == Exit::Failure {
            error.with_exit(Exit::Code(Exit::STAKO_FAILED))
        } else {
            error
        }
    })
}

fn dispatch(stack: Option<String>, command: Command) -> Result<Exit> {
    let ctx = Ctx::from_env()?;
    let global = |name: &str| -> Result<()> {
        match &stack {
            Some(stack) => Err(CliError::usage(format!(
                "`{name}` isn't a stack command; run `stako {name}` without `{stack}`"
            ))),
            None => Ok(()),
        }
    };
    let target = |command: &Command| ctx.target(stack.as_deref(), command.name());
    match command {
        Command::Up(args) => {
            global("up")?;
            commands::up::up(&ctx, args)
        }
        Command::Run(args) => {
            global("run")?;
            commands::run::run(&ctx, args)
        }
        Command::Ls(args) => {
            global("ls")?;
            commands::ls::ls(&ctx, args)
        }
        Command::Prune(args) => {
            global("prune")?;
            commands::prune::prune(&ctx, args)
        }
        Command::Validate(args) => {
            global("validate")?;
            commands::validate::validate(&ctx, args)
        }
        Command::Supervise(_) => Err(CliError::usage(format!(
            "`{SUPERVISE_COMMAND}` is started by `stako up`"
        ))),
        ref stack_command => {
            let entry = target(stack_command)?;
            match command {
                Command::Status(args) => commands::status::status(&ctx, &entry, args),
                Command::Exec(args) => commands::stack::exec(&ctx, &entry, args),
                Command::Env(args) => commands::stack::env(&ctx, &entry, args),
                Command::Logs(args) => commands::logs::logs(&ctx, &entry, args),
                Command::Restart(args) => {
                    commands::stack::control(&ctx, &entry, Action::Restart, args)
                }
                Command::Stop(args) => commands::stack::control(&ctx, &entry, Action::Stop, args),
                Command::Start(args) => commands::stack::control(&ctx, &entry, Action::Start, args),
                Command::Down(args) => commands::stack::down(&ctx, &entry, args),
                _ => unreachable!("global commands are handled above"),
            }
        }
    }
}
