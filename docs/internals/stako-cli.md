# `stako-cli` internals

`stako-cli` is the `stako` binary. It parses the command line, finds the stack a command targets, and maps each command onto [`stako-manifest`](stako-manifest.md), [`stako-state`](stako-state.md) and [`stako-supervisor`](stako-supervisor.md). It holds no state of its own: everything it knows comes from the registry, the stack directory and the supervisor's socket.

The crate is a library (`stako_cli`) plus a two-line `main.rs`, so the end-to-end tests can decode `--json` output into the same arri types the binary prints. Only `cli`, `error` and `output` are public.

## Command line

The grammar is `stako <command>` for global commands and `stako <stack> <command>` for stack commands. clap can't parse a leading free word, so `grammar::split` runs first:

1. If the first word is an option or a known command, nothing is taken off. For a stack command whose next word is a registered stack (and not a service of the `$STAKO_STACK` stack), or any bare word after `status`, `env` or `down`, it fails with the corrected command line: `` `x` is a stack, and the stack name goes first: run `stako x logs --tail 5` ``.
2. Otherwise the first word is the stack, and the rest goes to clap. A global command after a stack name, a missing command, and an unknown word each get their own message.

clap then parses `stako <rest>` into `cli::Command`, one enum for every command, so `stako --help` lists them all; stack commands override their usage line to show `<STACK>`. Doc comments on the clap types are the `--help` text.

A stack command's target is the explicit name, then `$STAKO_STACK`; a name or an id is accepted. With neither, the command fails and lists the stacks on the machine.

`__supervise <id>` is handled in `main` before any parsing: it calls `SuperviseArgs::from_inherited_fds` first thing, then `supervise`.

## Commands and the crates behind them

| Command | What it uses |
|---|---|
| `up` | `Manifest::discover`, `profile_services`, `check_name_available` (with `--name`), then `signals::install`, `MachineConfig::load` + `PortPlan::for_machine`, `create_stack` (which leases ports and takes `supervisor.lock`), `record_activity`, a copy of `stako.yaml` into the stack directory, `Manifest::resolve`, `StackFile::write`, `spawn_supervisor` with `current_exe() __supervise <id>`, then `StartupReader::wait_until_ready` for progress and `Client::status` for the result. |
| `run` | The same as `up`, then the command as a child with `client_env`, then the teardown below. |
| `ls` | `Registry::load`, then per stack (in parallel threads) `liveness` and `Client::status`, `last_activity`. |
| `prune` | The same state check, then the teardown below for crashed stacks (and with `--idle`, idle ones). |
| `validate` | `Manifest::find` + `load`, `PortPlan` for an example block (no probing, no lease), `Manifest::resolve` with example facts. |
| `status` | `liveness` and `Client::status`. |
| `exec`, `env` | `StackFile::read` for `client_env`; `exec` replaces itself with `CommandExt::exec`. |
| `logs` | `log_files` read from disk; with `-f`, `Client::follow_logs`. |
| `start`, `stop`, `restart` | `Client::start` / `stop` / `restart`. |
| `down` | The teardown below. |

Every stack command calls `record_activity` before it acts (errors ignored). `start`, `stop`, `restart` and `down` first check the owner: a different owner needs `--force`, and the error names the owner and the purpose.

### Stack state

`context::observe` decides a stack's state: `liveness` says `crashed` (the supervisor never does); otherwise `Client::status` gives `starting`, `running`, `degraded` or `stopping`. A stack whose lock is held but whose socket doesn't answer is re-checked for up to 500 ms, which covers both a supervisor that is still starting and the fork window after one died (see [stako-state](stako-state.md)); after that it is shown as `starting`.

### Teardown (`down`, `prune`, `run`, an interrupted `up`)

`teardown::remove`:

1. If `try_lock_supervisor` succeeds, the stack is crashed: go to step 3.
2. Otherwise connect and send `shutdown`, with a timeout of every service's stop timeout plus `COMMAND_STOP_GRACE`, plus 10 s. Then wait up to 10 s for the lock. A supervisor that doesn't answer or doesn't exit is killed with `SIGKILL` (its pid comes from `status`, or from `up`'s child), and the lock is awaited again. A supervisor that holds its lock but never listens is waited on for 5 s.
3. Holding the lock: `stop_leftover_processes` with the largest `stop.timeout` from `resolved.json` (10 s without it). If any process group couldn't be stopped, the stack is kept and the error says so.
4. `remove_compose_project`. If it fails, the stack is kept and the error says so, so a later `down` or `prune` retries and volumes are never forgotten.
5. `remove_stack`, then the lock is dropped.

`prune` on a crashed stack polls `try_lock_supervisor` for up to 500 ms first, for the same fork window.

### `up` and `run` around the supervisor

The supervisor is spawned before the CLI starts any thread, so no other thread can fork while the lock descriptor is open. `signals::install` sets `SIGINT`, `SIGTERM` and `SIGHUP` handlers right before `create_stack`; they only write the signal and its sender's pid to a non-blocking pipe. After the spawn, a thread reads that pipe:

- while the stack is starting (`launch::Phase::Starting`), a signal removes the stack and exits with `128 + signal`. The main thread, seeing the phase is `Interrupted`, parks instead of racing the exit;
- in `run`, while the command runs, a signal is forwarded to the command, but only if another process sent it (`si_pid > 0`). A terminal's Ctrl-C already reaches the command, which is in the same process group, so forwarding it again would deliver it twice;
- during `run`'s teardown, signals are ignored with a note, so the stack is still removed.

If anything fails after `create_stack` and before the spawn, the stack is removed with the lock still held.

Until builds land (W6), `up` passes each service's source `artifact` path, from `Manifest::builds`, as its pinned artifact.

### `logs`

Each line on disk starts with a 24-character timestamp, so merging is a stable sort on it and `--since` is a string comparison with the cutoff formatted the same way. `--tail N` (200 by default) keeps at most N lines per service while reading, then the last N of the merge. With `-f`, the CLI subscribes with `follow_logs` before reading the files, then skips streamed lines it already printed: per service, lines older than the last printed timestamp, and lines at that timestamp that were printed. A crashed stack's logs are still printed, followed by an error saying there is nothing to follow.

## Output

Results go to stdout, progress and errors to stderr. Every `--json` output is one line of arri JSON, from types in `output.rs` (and `ServiceStatus`, `LeasedPort`, `ResolvedStack` and `Problem` from the other crates):

| Command | Type |
|---|---|
| `up --json` | `UpOutput`: `name`, `id`, `owner`, `labels`, `state`, `ports`, `env`, `services`, `dir`, and `failure` (`service`, `message`, `log`) when it failed. Printed on failure too. |
| `ls --json` | `StackList { stacks: [StackInfo] }` |
| `status --json` | `StackInfo`: registry fields, `state`, `last_activity`, `supervisor_pid`, `services` |
| `env --json` | an object of variable → value |
| `logs --json` | one `LogOutput` (`service`, `time`, `line`) per line |
| `start`, `stop`, `restart --json` | `ServicesOutput { stack, services }` |
| `down --json` | `RemovedOutput { removed }` |
| `prune --json` | `PruneOutput { dry_run, stacks }`, each with `reason`, `removed`, `error`, `leftover_processes` |
| `validate --json` | `ValidateOutput`: `valid`, `path`, `problems`, `profiles`, `example`, `warnings` |

`env` prints `export NAME='value'` lines: every value is single-quoted, with `'` written as `'\''`, which every POSIX shell reads back exactly.

A closed stdout (`stako ls | head`) ends the command quietly.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success. |
| 1 | The command failed, including a stack that failed to start. |
| 2 | Usage: bad arguments, no stack given, or the wrong word order. |
| 3 | No such stack. |
| 4 | The stack belongs to someone else; pass `--force`. |
| 125 | `run`: stako itself failed, for example the stack didn't start. `exec`: the stack's environment couldn't be read. |
| 126, 127 | `run` and `exec`: the command couldn't be run, or wasn't found. |

`run` otherwise exits with its command's code, or `128 + signal` if a signal ended it. `exec` has the command's exit code because it becomes the command.

## Layout

| File | Holds |
|---|---|
| `cli.rs` | The clap types: every command and its arguments. |
| `grammar.rs` | Taking the leading stack name off, and the wrong-order hint. |
| `context.rs` | `Ctx` (paths and owner), finding the target stack, the owner check, observing a stack's state. |
| `owner.rs` | `$STAKO_OWNER` or the OS user (`getpwuid_r`), labels and `purpose`. |
| `launch.rs` | Creating a stack and starting its supervisor, startup progress and failure output, the start phase shared with the signal thread. |
| `teardown.rs` | Removing a stack, live or crashed. |
| `signals.rs` | The handlers and the pipe that carries signals to a thread. |
| `logread.rs` | Reading log files: tails, merging, `--since`. |
| `format.rs` | Shell quoting, short durations, tables. |
| `output.rs` | The `--json` types and writing to stdout. |
| `commands/` | One function per command. |

## Tests

`tests/e2e/` runs the real binary (`CARGO_BIN_EXE_stako`) against small manifests of `sh -c`, `sleep` and an HTTP listener. The listener is the test binary itself: the `listener_harness` test serves HTTP on `$STAKO_TEST_LISTEN` and does nothing without it. Each `Fixture` has its own `STAKO_HOME`, and its own port pool through `STAKO_CONFIG`, so tests running in parallel never lease the same block; the HTTP test has a pool of its own, because a listener stopped with connections open leaves its port in `TIME_WAIT` for a while, which makes the next lease skip that block. Every spawned process is killed on drop, and dropping a fixture kills every stack's supervisor, stops its leftover processes and removes its socket directory.
