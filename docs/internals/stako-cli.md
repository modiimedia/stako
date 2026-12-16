# `stako-cli` internals

`stako-cli` is the `stako` binary. It parses the command line, finds the stack a command targets, and maps each command onto [`stako-manifest`](stako-manifest.md), [`stako-state`](stako-state.md) and [`stako-supervisor`](stako-supervisor.md). It holds no state of its own: everything it knows comes from the registry, the stack directory and the supervisor's socket.

The crate is a library (`stako_cli`) plus a two-line `main.rs`, so the end-to-end tests can decode `--json` output into the same arri types the binary prints. Only `cli`, `error` and `output` are public.

## Command line

The grammar is `stako <command>` for global commands and `stako <stack> <command>` for stack commands. clap can't parse a leading free word, so `grammar::split` runs first:

1. If the first word is an option or a known command, nothing is taken off. For a stack command, the first argument that isn't an option or an option's value (found from the clap definition, up to `--`) is checked: if it is a registered stack (and not a service of the `$STAKO_STACK` stack), or any bare word after `status`, `env` or `down`, it fails with the corrected command line: `` `x` is a stack, and the stack name goes first: run `stako x logs --tail 5` ``.
2. Otherwise the first word is the stack, and the rest goes to clap. A global command after a stack name, a missing command, and an unknown word each get their own message.

clap then parses `stako <rest>` into `cli::Command`, one enum for every command, so `stako --help` lists them all; stack commands override their usage line to show `<STACK>`. Doc comments on the clap types are the `--help` text.

A stack command's target is the explicit name, then `$STAKO_STACK`; an id or a name is accepted, the id first. `stako-state` keeps names and ids apart: a name can't be another stack's id, and a new id is never another stack's name. With neither, the command fails and lists the stacks on the machine.

`__supervise <id>` is handled in `main` before any parsing: it calls `SuperviseArgs::from_inherited_fds` first thing, then `supervise`.

## Commands and the crates behind them

| Command | What it uses |
|---|---|
| `up` | `Manifest::discover`, `profile_services`, `check_name_available` (with `--name`), the builds (below), then `MachineConfig::load` + `PortPlan::for_machine`, `signals::block`, `create_stack` (which leases ports and takes `supervisor.lock`), `record_activity`, a copy of `stako.yaml` into the stack directory, `pin_artifact` for each artifact, `Manifest::resolve`, `StackFile::write`, `spawn_supervisor` with `current_exe() __supervise <id>` (without inherited `STAKO_STACK*`), then `signals::install`, then `StartupReader::wait_until_ready` for progress and `Client::status` for the result. |
| `run` | The same as `up`, then the command as a child with the stack's environment (see `environment.rs`), then the teardown below. |
| `ls` | `Registry::load`, then per stack (in parallel threads) `liveness` and `Client::status`, `last_activity`. |
| `prune` | `liveness` alone (it never asks a live supervisor for its status), `last_activity` with `--idle`, then the teardown below. |
| `validate` | `Manifest::find` + `load`, `PortPlan` for an example block (no probing, no lease), `Manifest::resolve` with example facts. |
| `status` | `liveness` and `Client::status`. |
| `exec`, `env` | `StackFile::read` for `client_env`, checked for valid names and values without NUL; `exec` drops inherited `STAKO_STACK*` (and `COMPOSE_*` in a Compose stack) and replaces itself with `CommandExt::exec`. |
| `logs` | `log_files` and `log_path` read from disk; with `-f`, `Client::follow_logs`. |
| `start`, `stop` | `Client::start` / `stop`. |
| `restart` | With `--no-rebuild`, `Client::restart`. Otherwise see [Rebuilding](#rebuilding). |
| `down` | The teardown below. |

Every stack command calls `record_activity` before it acts (errors ignored). `start`, `stop`, `restart` and `down` first check the owner: a different owner needs `--force`, and the error names the owner and the purpose.

### Stack state

`context::observe` decides a stack's state: `liveness` says `crashed` (the supervisor never does); otherwise `Client::status` gives `starting`, `running`, `degraded` or `stopping`. A stack whose lock is held but whose socket doesn't answer is re-checked for up to 500 ms, which covers both a supervisor that is still starting and the fork window after one died (see [stako-state](stako-state.md)); after that it is shown as `starting`. Whenever the state isn't from the supervisor's own answer (not listening yet, a timeout, another protocol version), `StackInfo.note` says why, and `status` prints it.

### Teardown (`down`, `prune`, `run`, an interrupted `up`)

`teardown::remove`:

1. If `try_lock_supervisor` succeeds, the stack is crashed: go to step 3.
2. Otherwise connect, ask for `status` to learn the supervisor's pid, and send `shutdown`, with a timeout of every service's stop timeout plus `COMMAND_STOP_GRACE`, plus 10 s. Then wait up to 10 s for the lock.
   - The supervisor's pid is kept as a `SupervisorPid`: the pid plus its start time from `process_info`. It is only ever signalled after checking the start time again, so a reused pid is never hit. It comes from `status`, from `up`'s or `run`'s own child, or, failing both, from `ps`, looking for `__supervise <id>`.
   - A supervisor that speaks another protocol version (`ClientError::VersionMismatch`) gets `SIGTERM`, with a message saying so; a supervisor that holds its lock but doesn't listen within 5 s also gets `SIGTERM`. Either way the lock is then awaited.
   - A supervisor that doesn't exit within 10 s gets `SIGKILL`, and the lock is awaited 5 s more.
3. Holding the lock: `stop_leftover_processes` with the largest `stop.timeout` from `resolved.json` (10 s without it). If any process group couldn't be stopped, the stack is kept and the error says so.
4. `remove_compose_project`. If it fails, the stack is kept and the error says so, so a later `down` or `prune` retries and volumes are never forgotten.
5. The socket file is removed (a supervisor that was killed leaves it behind), then `remove_stack`, then the lock is dropped.

If the stack disappears from the registry while this runs, another stako removed it: `Removal::already_removed` says so, `down` exits with 3, and `prune` reports it as removed. `prune` on a crashed stack polls `try_lock_supervisor` for up to 500 ms first, for the same fork window; if the lock stays taken, another stako is cleaning it up, and `prune` skips it without failing.

### `up` and `run` around the supervisor

Until `create_stack`, nothing is installed, so a signal has its default action and leaves nothing behind. Then:

1. `signals::block` blocks `SIGINT`, `SIGTERM` and `SIGHUP` on the main thread, the only thread, right before `create_stack`. A signal from here on waits.
2. `create_stack`, then `spawn_supervisor`. The supervisor's command restores the original signal mask in `pre_exec` (Rust's `Command` keeps the parent's mask), and is spawned before the CLI starts any thread, so no other thread can fork while the lock descriptor is open. If anything fails, the stack is removed with the lock still held, and dropping the block then delivers a waiting signal with its default action.
3. `launch::remove_on_interrupt` installs the handlers (`signals::install`, which leaves a signal alone if it was ignored when stako started, as under `nohup`), which only write the signal number to a non-blocking pipe, then starts the thread that reads it, then unblocks. The pipe's descriptors are moved to 10 or above, clear of the descriptors 3 and 4 that `spawn_supervisor` hands over, although they are created after the spawn anyway. If the handlers can't be installed, the stack is removed and `up` fails.
4. The thread acts on each signal by the phase in `launch::PhaseGuard`:
   - `Starting`: remove the stack and exit with `128 + signal`. The main thread, seeing the phase is `Interrupted`, parks instead of racing the exit.
   - `up` after that: the signal is remembered, and `up` finishes printing and exits with `128 + signal`.
   - `run`, while the command runs (`Running`): `SIGTERM` is forwarded to the command; `SIGINT` and `SIGHUP` aren't, because the command shares `run`'s process group and gets them from the terminal or a group kill itself. The command's pid sits in a mutex with a list of signals that came before it started; those are sent as soon as it starts. `run` waits for it with `waitid(WEXITED | WNOWAIT)`, clears the pid under the mutex, and only then reaps it, so its pid is never signalled after it could have been reused.
   - `run`'s teardown (`Removing`): signals are ignored with a note, so the stack is still removed. Between the command's exit and the teardown, and with `--keep`, they are ignored silently.

Every process `run` and `exec` start drops inherited `STAKO_STACK`, `STAKO_STACK_ID` and `STAKO_STACK_DIR`, and in a stack that uses Compose every inherited `COMPOSE_*` variable, before the stack's environment is applied (`environment.rs`).

### Builds

`launch::prepare`, which `up` and `run` share, runs the builds after the name check and before anything is leased or any signal handling is installed: `build::builds_for` keeps the builds from `Manifest::builds` that have a target among the services that will start, and drops the targets of services that won't (they are named in the build message and get no copy), and `build::run_builds` runs each once in its `cwd` (the source directory), with stdin on `/dev/null`, stdout redirected to stako's stderr and stderr inherited, without inherited `STAKO_STACK*` variables. A build that can't run (a missing program, or a missing source directory, reported as such) or exits non-zero fails the command with exit 1 (125 for `run`), saying which build and services, before any stack exists. `build::artifact_sources` gives each started service's artifact source path; `write_stack` writes the manifest snapshot from `Manifest::source()` (the text that was validated, not the file as it is after the build), then pins them with `build::pin_artifacts`, which refuses an artifact whose canonical path is the manifest's directory or contains it, and resolves with the pinned paths. A failure there goes through the same path as any other failure after `create_stack`: `remove_stack` with the lock still held, which deletes the copies with the directory.

### Rebuilding

`commands::restart`:

1. Checks the owner and records activity. With `--no-rebuild`, it sends a plain `restart` and stops here.
2. Takes `lock_artifacts` for the rest of the command, then connects and sends `status` with `STATUS_TIMEOUT`, so a crashed stack or one whose supervisor speaks another protocol fails before anything is built. Then it reads `resolved.json`, and fails with a usage error (2) for a service the stack doesn't run.
3. Loads the manifest snapshot `<stack dir>/stako.yaml` with `Manifest::parse(snapshot, entry.manifest_path)`, so builds run in the source directory and artifact paths resolve there, even though the text is the snapshot's.
4. Runs the named services' builds. On failure: exit 1 with the build's error and "Nothing was restarted"; the supervisor is never asked.
5. Pins a new copy for each named service with an artifact, and resolves the snapshot again with the entry's ports and the current artifacts (from `resolved.json`) overlaid with the new ones, for every service in `resolved.json`. The named services' resolved definitions become the `updates` of `Client::restart_with`. If resolving fails, the new copies are deleted.
6. Only after the supervisor replies that the restart finished, reads `resolved.json` again and calls `remove_old_copies` for each service it pinned, with that service's current artifact, so the current copy and the one before it stay. After a definitive refusal (`Rejected` or `VersionMismatch`) it deletes only its own new copies that `resolved.json` doesn't reference. Without a reply (a broken connection) nothing is deleted; the next restart or `down` cleans up.

### `logs`

Each line on disk starts with a 24-character timestamp (`YYYY-MM-DDTHH:MM:SS.mmmZ`, checked character by character), so merging is a stable sort on it and `--since` is a string comparison with the cutoff formatted the same way. `--since` takes a duration, or an RFC 3339 time with `Z` or a numeric offset, converted to UTC.

Each service's files are opened newest first (the current file, then `.1`, `.2`, …), skipping a file already opened under another name by device and inode, and the current file is opened once more at the end in case it rotated meanwhile. A rotation while opening therefore never skips a file. The open files are then read backwards from the end in 64 KiB chunks, newest line first, until `--tail N` lines (200 by default) or a line older than `--since` is reached, so a tail of a large log reads only its end. A line without a timestamp takes the time of the line before it. The merge then keeps the last N lines overall.

With `-f`, the CLI subscribes with `follow_logs` before reading the files, and a thread drains the subscription into a channel while the files are read and printed, so the supervisor never sees a full socket. Streamed lines are then skipped if they were already read from disk: per service, lines older than the last line read from disk, and lines at that timestamp that were read. That record is taken per service before the merge keeps the last N, so a line that the merge dropped isn't printed again later. Streamed lines older than `--since` are skipped too. A crashed stack's logs are still printed, followed by an error saying there is nothing to follow.

## Output

Results go to stdout, progress and errors to stderr. Every `--json` output is one line of arri JSON, from types in `output.rs` (and `ServiceStatus`, `LeasedPort`, `ResolvedStack` and `Problem` from the other crates):

| Command | Type |
|---|---|
| `up --json` | `UpOutput`: `name`, `id`, `owner`, `labels`, `state`, `ports`, `env`, `services`, `dir`, and `failure` (`service`, `message`, `log`) when it failed. Printed on failure too. |
| `ls --json` | `StackList { stacks: [StackInfo] }` |
| `status --json` | `StackInfo`: registry fields, `state`, `last_activity`, `supervisor_pid`, `services`, and `note` when the state isn't the supervisor's own answer |
| `env --json` | an object of variable → value |
| `logs --json` | one `LogOutput` (`service`, `time`, `line`) per line |
| `start`, `stop`, `restart --json` | `ServicesOutput { stack, services }` |
| `down --json` | `RemovedOutput { removed }` |
| `prune --json` | `PruneOutput { dry_run, stacks }`, each with `reason` (`RemovalReason`: `down`, `crashed` or `idle`), `removed`, `error`, `leftover_processes` |
| `validate --json` | `ValidateOutput`: `valid`, `path`, `problems`, `profiles`, `example`, `warnings` |

`env` prints `export NAME='value'` lines: every value is single-quoted, with `'` written as `'\''`, which every POSIX shell reads back exactly. A name that isn't a shell variable name, or a value with a NUL byte, can only come from a damaged `resolved.json`; `env` and `exec` refuse it.

A closed stdout (`stako ls | head`) ends the command quietly with the exit code it would have had otherwise: `output::emit` returns a silent error with exit 0, and a command that is already failing (`up --json`, `validate --json`, `prune --json`) ignores it and still exits 1.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success. |
| 1 | The command failed, including a stack that failed to start. |
| 2 | Usage: bad arguments, no stack given, or the wrong word order. |
| 3 | No such stack. |
| 4 | The stack belongs to someone else; pass `--force`. |
| 125 | `run` and `exec`: stako itself failed, for example the stack didn't start, the registry couldn't be read, or the stack's environment couldn't be read. Usage errors stay 2, a missing stack 3, and another owner's stack 4. `run` also exits with 125 when its command succeeded but the stack couldn't be removed. |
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
| `build.rs` | Choosing and running builds, pinning artifacts, deleting copies. |
| `teardown.rs` | Removing a stack, live or crashed, and `SupervisorPid`. |
| `signals.rs` | Blocking signals around the lease, the handlers, and the pipe that carries signals to a thread. |
| `environment.rs` | The variables removed from `exec`, `run` and the supervisor, and the check on a stack's environment. |
| `logread.rs` | Reading log files: tails, merging, `--since`. |
| `format.rs` | Shell quoting, short durations, tables. |
| `output.rs` | The `--json` types and writing to stdout. |
| `commands/` | One function per command. |

## Tests

`tests/e2e/` runs the real binary (`CARGO_BIN_EXE_stako`) against small manifests of `sh -c`, `sleep` and an HTTP listener. The listener is the test binary itself: the `listener_harness` test serves HTTP on `$STAKO_TEST_LISTEN` and does nothing without it. Each `Fixture` has its own `STAKO_HOME`, and its own port pool through `STAKO_CONFIG`: one of 25 slots of 500 ports from 20000, below Linux's ephemeral range, claimed with a `flock` on a file under `CARGO_TARGET_TMPDIR` and held until the fixture drops. Tests in one run, and several runs of the suite at once, therefore never lease the same block. Each stako the tests start has `SIGINT`, `SIGTERM` and `SIGHUP` reset to their default action, because a shell running the suite in the background starts it with `SIGINT` ignored, and stako keeps ignored signals ignored. The listener lets the client close each connection first, so `TIME_WAIT` lands on the client's ephemeral port and never on a pool port that a later fixture reuses. Every spawned process is killed on drop, and dropping a fixture kills every stack's supervisor, stops its leftover processes and removes its socket directory.

`tests/e2e/builds.rs` covers builds and artifacts with a small `sh` build script that writes an executable script into a `target` directory shared by two checkouts in the fixture's temporary directory, like a shared Cargo target: two stacks from two checkouts keep their own copies through a rebuild and a crash restart, a broken build on `restart` leaves the service running on its old copy, `--no-rebuild` keeps the copy, a shared build runs once with a copy per service, crash restarts never rebuild (the script counts its runs), old copies are removed by the rule and none survive `down`, a failing build or a failed copy during `up` leaves no stack and no lease, `run` builds too, the snapshot is the manifest that was validated even if the build edits `stako.yaml`, a restart whose source directory is gone says so, a restart of one service of a shared build copies only that service's artifact, and four concurrent restarts never delete the copy a running process was started from.
