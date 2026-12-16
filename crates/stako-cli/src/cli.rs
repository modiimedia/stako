use std::ffi::OsString;

use clap::{Args, Parser, Subcommand};

pub const STACK_COMMANDS: &[&str] = &[
    "status", "exec", "env", "logs", "restart", "stop", "start", "down",
];

pub const GLOBAL_COMMANDS: &[&str] = &["up", "run", "ls", "prune", "validate", "help"];

pub const SUPERVISE_COMMAND: &str = "__supervise";

const AFTER_HELP: &str = "\
Stack commands take the stack's name first: `stako <stack> <command>`.
Without a name they use the stack named in $STAKO_STACK, which `exec` and `run` set.

Owners come from $STAKO_OWNER, or the OS user if it isn't set.

Exit codes: 0 success, 1 failure, 2 usage error, 3 no such stack, 4 the stack belongs to
someone else (pass --force). `run` exits with its command's code; it and `exec` use
125 when stako itself fails, 126 when the command can't be run and 127 when it isn't found.";

/// Run many isolated copies of a dev stack on one machine.
#[derive(Debug, Parser)]
#[command(
    name = "stako",
    version,
    about,
    after_help = AFTER_HELP,
    arg_required_else_help = true,
    subcommand_value_name = "COMMAND"
)]
pub struct Cli {
    /// The command to run.
    #[command(subcommand)]
    pub command: Command,
}

/// A stako command.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start a stack from the manifest in this directory, and wait until it's ready.
    Up(UpArgs),
    /// Start a throwaway stack, run a command against it, then remove the stack.
    Run(RunArgs),
    /// List every stack on the machine.
    Ls(LsArgs),
    /// Remove your crashed stacks, and with --idle, your idle ones.
    Prune(PruneArgs),
    /// Check the manifest, and show what an example stack would get.
    Validate(ValidateArgs),
    /// Show the stack's state, and each service's state, process and ports.
    #[command(override_usage = "stako <STACK> status [OPTIONS]")]
    Status(JsonArgs),
    /// Run a local command with the stack's environment.
    #[command(override_usage = "stako <STACK> exec -- <COMMAND>...")]
    Exec(ExecArgs),
    /// Print the stack's environment as `export` lines for a POSIX shell.
    #[command(override_usage = "stako <STACK> env [OPTIONS]")]
    Env(JsonArgs),
    /// Show service logs, merged by time when no service is given.
    #[command(override_usage = "stako <STACK> logs [OPTIONS] [SERVICE]")]
    Logs(LogsArgs),
    /// Rebuild services, pin new copies of their artifacts, restart them and wait until they're ready. If a build fails, nothing is stopped.
    #[command(override_usage = "stako <STACK> restart [OPTIONS] <SERVICE>...")]
    Restart(RestartArgs),
    /// Stop services. Only the named services stop: services that depend on them keep running.
    #[command(override_usage = "stako <STACK> stop [OPTIONS] <SERVICE>...")]
    Stop(ServicesArgs),
    /// Start services, and anything they wait on that isn't running, and wait until they're ready.
    #[command(override_usage = "stako <STACK> start [OPTIONS] <SERVICE>...")]
    Start(ServicesArgs),
    /// Stop every service and remove the stack.
    #[command(override_usage = "stako <STACK> down [OPTIONS]")]
    Down(ForceArgs),
    /// Run a stack's supervisor. Started by `stako up`.
    #[command(name = "__supervise", hide = true)]
    Supervise(SuperviseArgs),
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::Up(_) => "up",
            Command::Run(_) => "run",
            Command::Ls(_) => "ls",
            Command::Prune(_) => "prune",
            Command::Validate(_) => "validate",
            Command::Status(_) => "status",
            Command::Exec(_) => "exec",
            Command::Env(_) => "env",
            Command::Logs(_) => "logs",
            Command::Restart(_) => "restart",
            Command::Stop(_) => "stop",
            Command::Start(_) => "start",
            Command::Down(_) => "down",
            Command::Supervise(_) => SUPERVISE_COMMAND,
        }
    }
}

/// How a new stack is started.
#[derive(Debug, Clone, Default, Args)]
pub struct StartArgs {
    /// Start only this profile's services, and what they depend on.
    #[arg(long, value_name = "PROFILE")]
    pub profile: Option<String>,
    /// Why the stack exists. Stored as the `purpose` label.
    #[arg(long, value_name = "TEXT")]
    pub purpose: Option<String>,
    /// A label for the stack. Repeat for more labels.
    #[arg(short = 'l', long = "label", value_name = "KEY=VALUE")]
    pub labels: Vec<String>,
}

/// Arguments for `stako up`.
#[derive(Debug, Clone, Default, Args)]
pub struct UpArgs {
    /// The stack's name. Defaults to the manifest's name and 4 random characters.
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,
    /// Use each service's declared ports instead of leasing a block. Fails if any is taken.
    #[arg(long)]
    pub default_ports: bool,
    /// How to start the stack.
    #[command(flatten)]
    pub start: StartArgs,
    /// Print the result as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `stako run`.
#[derive(Debug, Clone, Args)]
pub struct RunArgs {
    /// How to start the stack.
    #[command(flatten)]
    pub start: StartArgs,
    /// Keep the stack if it fails to start or the command fails.
    #[arg(long)]
    pub keep: bool,
    /// The command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<OsString>,
}

/// Arguments for `stako ls`.
#[derive(Debug, Clone, Default, Args)]
pub struct LsArgs {
    /// Only your own stacks.
    #[arg(long)]
    pub mine: bool,
    /// Only stacks of the manifest in this directory.
    #[arg(long)]
    pub here: bool,
    /// Only stacks with this label. Repeat to require several.
    #[arg(short = 'l', long = "label", value_name = "KEY=VALUE")]
    pub labels: Vec<String>,
    /// Show more columns: id, profile, ports, source directory and labels.
    #[arg(long)]
    pub long: bool,
    /// Print the stacks as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `stako prune`.
#[derive(Debug, Clone, Default, Args)]
pub struct PruneArgs {
    /// Also remove stacks with no activity for this long, such as `2h` or `3d`.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub idle: Option<std::time::Duration>,
    /// Consider every owner's stacks, not only yours.
    #[arg(long)]
    pub all_owners: bool,
    /// Show what would be removed without removing it.
    #[arg(long)]
    pub dry_run: bool,
    /// Print the result as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `stako validate`.
#[derive(Debug, Clone, Default, Args)]
pub struct ValidateArgs {
    /// Show the example stack with only this profile's services.
    #[arg(long, value_name = "PROFILE")]
    pub profile: Option<String>,
    /// Print the result as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

/// Output options.
#[derive(Debug, Clone, Default, Args)]
pub struct JsonArgs {
    /// Print the result as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `stako <stack> exec`.
#[derive(Debug, Clone, Args)]
pub struct ExecArgs {
    /// The command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<OsString>,
}

/// Arguments for `stako <stack> logs`.
#[derive(Debug, Clone, Default, Args)]
pub struct LogsArgs {
    /// Only this service's log.
    #[arg(value_name = "SERVICE")]
    pub service: Option<String>,
    /// Show the last N lines.
    #[arg(long, value_name = "N", default_value_t = 200, conflicts_with = "all")]
    pub tail: usize,
    /// Show every line on disk.
    #[arg(long)]
    pub all: bool,
    /// Keep printing new lines until the stack stops or you interrupt.
    #[arg(short = 'f', long)]
    pub follow: bool,
    /// Only lines from this long ago, such as `5m`, or since an RFC 3339 time.
    #[arg(long, value_name = "DURATION")]
    pub since: Option<String>,
    /// Print each line as a JSON object on its own line.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for commands that act on services.
#[derive(Debug, Clone, Default, Args)]
pub struct ServicesArgs {
    /// The services to act on.
    #[arg(required = true, value_name = "SERVICE")]
    pub services: Vec<String>,
    /// Act on the stack even if someone else owns it.
    #[arg(long)]
    pub force: bool,
    /// Print the services' states as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `stako <stack> restart`.
#[derive(Debug, Clone, Default, Args)]
pub struct RestartArgs {
    /// The services to restart.
    #[arg(required = true, value_name = "SERVICE")]
    pub services: Vec<String>,
    /// Restart the same pinned copy without running the build.
    #[arg(long)]
    pub no_rebuild: bool,
    /// Act on the stack even if someone else owns it.
    #[arg(long)]
    pub force: bool,
    /// Print the services' states as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `stako <stack> down`.
#[derive(Debug, Clone, Default, Args)]
pub struct ForceArgs {
    /// Act on the stack even if someone else owns it.
    #[arg(long)]
    pub force: bool,
    /// Print the result as JSON on stdout.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for the hidden supervisor command.
#[derive(Debug, Clone, Args)]
pub struct SuperviseArgs {
    /// The stack's id.
    pub id: String,
}

pub fn parse_duration(text: &str) -> Result<std::time::Duration, String> {
    humantime::parse_duration(text)
        .map_err(|error| format!("{error}; use a duration such as 30s, 5m or 2h"))
}
