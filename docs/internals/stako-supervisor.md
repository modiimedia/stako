# `stako-supervisor` internals

`stako-supervisor` runs one stack's services. It is the code behind the hidden `stako __supervise <id>` command, plus the pieces the CLI needs to start a supervisor, talk to it, and clean up after one that crashed. It builds on [`stako-manifest`](stako-manifest.md) (the resolved stack it runs) and [`stako-state`](stako-state.md) (paths, `supervisor.lock`, process records).

Source files carry no comments, so this page is the reference for the crate's public interface. Everything listed here is re-exported from the crate root.

## Overview

```
 stako up                                   supervisor (stako __supervise <id>)
 ─────────                                  ───────────────────────────────────
 create_stack → SupervisorLock
 StackFile::write  ──► <stack dir>/resolved.json ──► StackFile::read
 spawn_supervisor ──── fd 3: supervisor.lock ──────► SupervisorLock::adopt
                  ──── fd 4: startup pipe ◄───────── listening, service…, ready | failed
 StartupReader::wait_until_ready
 Client::connect ◄──── <socket dir>/<id>.sock ◄───── newline-delimited JSON
```

The supervisor is a single-threaded tokio runtime. Every service has a *session*: a task that waits for the service's `after` conditions, runs its process, runs its health check, restarts it according to its policy, and stops it on request. A session ends when the service completes, fails, exits for good, is blocked by a failed dependency, or is stopped.

## Starting a supervisor (the CLI side)

`stako up`, after `create_stack` and resolving the manifest:

1. Writes the resolved stack with `StackFile::new(id, name, resolved, selected).write(&paths)`.
2. Builds a `std::process::Command` for `stako __supervise <id>` (the CLI's own argument parsing), and calls `spawn_supervisor(command, &created.lock)`.
3. Drops its own `SupervisorLock` once the call returns; the supervisor now holds the lock.
4. Calls `process.startup.wait_until_ready(|event| …)`, printing progress from the events, until the stack is ready or fails.

| Item | Purpose |
|---|---|
| `spawn_supervisor(Command, &SupervisorLock) -> io::Result<SupervisorProcess>` | Sets stdin, stdout and stderr to `/dev/null`, and in `pre_exec` calls `setsid`, places the lock at fd `LOCK_FD` (3) and the write end of a new startup pipe at fd `STARTUP_FD` (4), and marks both inheritable with `stako_state::set_inheritable`. Every other descriptor stays close-on-exec. Returns the child and a `StartupReader`. |
| `SupervisorProcess { child, startup }` | The detached supervisor is still this process's child: it can be waited for, or left to be reparented when `up` exits. |
| `StartupReader::next_event() -> Result<Option<StartupEvent>, StartupError>` | One event; `None` when the pipe closes. |
| `StartupReader::wait_until_ready(progress)` | Reads until `ready` (returns `Ok`), `failed` (`StartupError::Failed { service, message }`), or the pipe closing without either (`StartupError::Exited`: the supervisor died early; its reason is in `supervisor.log`). |

The descriptors are placed by duplicating them to fds of 10 or more with close-on-exec first, then `dup2` onto 3 and 4, so it works whatever numbers the parent's descriptors had. Before creating the pipe and spawning, `spawn_supervisor` fills any free descriptor numbers from 0 to 4 with close-on-exec `/dev/null` descriptors, and closes them after the spawn. Without that, the pipe std uses to report a failed `exec` could get number 3 or 4 in a parent that has those closed, be overwritten by the `dup2`, and turn a failed spawn into an apparent success.

## Running a supervisor (`stako __supervise <id>`)

```rust
let paths = Paths::from_env()?;
let args = unsafe { SuperviseArgs::from_inherited_fds(paths, id) }?;
stako_supervisor::supervise(args)?;
```

| Item | Purpose |
|---|---|
| `SuperviseArgs { paths, id, lock, startup, log_limits }` | Everything the supervisor needs. `lock` is the inherited `supervisor.lock`, `startup` the startup pipe if there is one. |
| `unsafe SuperviseArgs::from_inherited_fds(paths, id)` | Takes ownership of fds 3 and 4 and sets close-on-exec on them. It is `unsafe` because it takes ownership of raw descriptors: call it once, first thing in `__supervise`, in a process started by `spawn_supervisor`. A missing fd 4 means no startup pipe. |
| `supervise(SuperviseArgs) -> Result<()>` | Runs the stack until it is shut down. Returns `Ok` after an orderly shutdown and `Err` if the supervisor couldn't start; W5 maps that to the exit code. |

`supervise`, in order:

1. `SupervisorLock::adopt` the lock, which turns close-on-exec back on, so no service ever inherits it.
2. Opens `supervisor.log` and points stderr at it, so panics land there too.
3. Reads `resolved.json`, opens every service's log file and builds the services.
4. Installs handlers for `SIGTERM`, `SIGINT` and `SIGHUP`, creates the socket directory with `Paths::ensure_socket_dir`, removes any stale socket and listens on `Paths::socket_path` (mode `0600`).
5. Sends `listening` on the startup pipe, then starts the `start` services and everything they wait on, sending a `service` event for each state change, and finally `ready` or `failed`, and closes the pipe.
6. Serves the socket until it is shut down by a `shutdown` request or one of the signals.

The supervisor makes its end of the startup pipe non-blocking and close-on-exec. If a write would block (the CLI stopped reading) or fails, it drops the pipe and carries on, so a stuck reader can never stall the supervisor; the CLI then sees `StartupError::Exited` and can ask the socket for status. An error from `accept` is logged and followed by a 100 ms pause, so a persistent error such as running out of descriptors doesn't spin.

A failure in steps 1 to 4 is written to `supervisor.log` and sent as `failed` on the startup pipe, and `supervise` returns the error. A service failing in step 5 does not stop the supervisor: the stack stays up, degraded, so it can be inspected, and `stako <stack> down` removes it.

## The stack directory

| Path | Written by | Contents |
|---|---|---|
| `resolved.json` (`STACK_FILE`) | the CLI, before spawning; afterwards only the supervisor, when a `restart` updates services | `StackFile`: `{ "version": 1, "id", "name", "stack": <ResolvedStack>, "start": [service…] }`. arri JSON, `#[arri(strict)]`. `stack.services` holds every service the supervisor can run; `start` the ones to start at launch (normally all of them). `StackFile::read(paths, id)` checks the version before decoding, then that `id` matches and every `start` entry is a service. |
| `supervisor.lock` | `stako-state` | Held by the supervisor for its whole life. |
| `processes.json` | the supervisor | One `ProcessRecord` per running process group, saved as soon as a process is spawned and again when it exits; emptied on shutdown. |
| `supervisor.log` | the supervisor | Its own diagnostics: start, socket, signals, prepare commands, shutdown. One `<timestamp> <message>` per line. |
| `logs/<service>.log` | the supervisor | The service's stdout and stderr, line by line. |
| `logs/<service>.log.1`, `.2` | rotation | Older output, `.2` oldest. |

### Log files

Each line is `<RFC 3339 UTC timestamp with milliseconds> <text>`, for example `2026-12-16T12:00:00.123Z listening on 4000`. The timestamp is always 24 characters, so logs from several services can be merged by sorting on it. stdout and stderr are interleaved as they are read. A trailing `\r` is removed, and bytes that aren't UTF-8 are replaced with U+FFFD. Output lines longer than `MAX_LOG_LINE` (64 KiB) are split into lines of at most that length. A supervisor note that spans several lines is written as several timestamped lines, here and in `supervisor.log`.

The supervisor writes its own lines about a service into that service's log with the prefix `[stako] ` (`SUPERVISOR_LINE_PREFIX`): `started process <pid>: <argv>`, `health check passed`, `health check failed: <reason>`, `process <pid> exited with status <n>`, `… restarting in 2s`, `stopping with SIGTERM`, `still running after 10s; sending SIGKILL`, and `not started: <reason>` for blocked services. `up` printing the last 30 lines of a failed service's log therefore shows why it failed.

Rotation happens before a line is written that would take the current file past `LogLimits::max_bytes` (default `DEFAULT_LOG_MAX_BYTES`, 10 MiB): `.1` becomes `.2` (replacing the old `.2`), the current file becomes `.1`, and a new current file is started. `LogLimits::files` (default `DEFAULT_LOG_FILES`, 3) counts the current file, so at most 30 MiB per service is kept. A single line longer than the limit is still written whole.

For `stako logs --tail N`, W5 reads the files from disk: `log_files(paths, id, service)` lists the logs directory and returns every `<service>.log.<n>` and the current file, oldest first (`.2`, `.1`, current), so a gap in the numbers doesn't hide older files. `log_path`, `logs_dir` and `supervisor_log_path` give the individual paths. The files are written only by the supervisor, with `O_APPEND`, so they can be read at any time, including after a crash.

## Socket protocol

Newline-delimited JSON over `<socket dir>/<id>.sock`. Every message, in both directions and on the startup pipe, is one JSON object on one line, with `"version"` (`PROTOCOL_VERSION`, 2) and `"type"`:

```json
{"version":2,"type":"start","services":["api"]}
```

`encode_message` and `decode_message` add and check the version. Decoding reads the line as an `arri::Value` first and compares `version` before decoding anything else, so a message from another version is always reported as `ProtocolError::VersionMismatch`, never as a confusing decode error. The message types are arri unions, internally tagged with `#[arri(tag_key = "type")]`; their arri type definitions come from `arri::type_def_of::<Request>()` and so on.

Requests (`Request`):

| `type` | Fields | Reply |
|---|---|---|
| `status` | — | `status` |
| `start` | `services` | `done` once every named service, and everything it waits on, is ready; `error` if one fails |
| `stop` | `services` | `done` once they have stopped |
| `restart` | `services`, `updates` (service → `ResolvedService`, may be empty) | stop, then apply `updates`, then start; `done` once ready |
| `follow_logs` | `services` (empty for all) | `following`, then a `log` for every new line, until the client disconnects or the supervisor shuts down |
| `shutdown` | — | `done` once every service has stopped; the supervisor then exits |

A connection can carry any number of requests, one at a time. A request line may be at most `MAX_REQUEST_LINE` (1 MiB, because a `restart` can carry whole resolved services): a longer one gets `bad_request` and the connection is closed. A line that isn't UTF-8 gets `bad_request` and the connection stays open. Each reply must be written within `REPLY_TIMEOUT` (5 s), or the connection is dropped, so a client that stops reading can't hold a request open. `start`, `stop` and `restart` sent while the supervisor is shutting down get `shutting_down`. Replies (`Response`):

| `type` | Fields |
|---|---|
| `status` | `StackStatus`: `id`, `name`, `state` (`starting`, `running`, `degraded`, `stopping`), `supervisor_pid`, `started_at`, `services` |
| `done` | `services`: a `ServiceStatus` for each service the request touched |
| `following` | `services` being followed |
| `log` | `LogLine`: `service`, `time`, `line` |
| `error` | `ErrorReply`: `kind`, `message`, `service` |

Error kinds: `version_mismatch`, `bad_request`, `unknown_service`, `service_failed`, `shutting_down`. A request with another protocol version gets a `version_mismatch` error and the connection is closed. A line that isn't a valid request gets `bad_request` and the connection stays open.

`ServiceStatus` fields: `name`, `kind`, `driver` (`run` or `compose`), `state`, `health` (`none`, `pending`, `checking`, `passed`, `failed`), `pid` (while it has a process), `restarts` (since it was last started), `last_exit` (`code`, `signal`, `at`), `ports`, `url`, `message` (why it failed, is blocked or is restarting) and `since` (when it entered its state). `stako status` and `stako ls` need nothing else; `crashed` never comes from the supervisor, because a crashed stack has no supervisor to ask: W5 uses `stako_state::liveness` for that.

Service states (`ServiceState`):

| State | Meaning |
|---|---|
| `waiting` | Waiting for its `after` conditions. |
| `starting` | Its process runs and its health check hasn't passed yet in this run (tasks: running). |
| `running` | Its process runs and is ready. |
| `completed` | A task that exited with status 0. |
| `restarting` | Waiting out the backoff after its process exited. |
| `exited` | Exited after it was ready, and its policy doesn't restart it. |
| `failed` | Couldn't start, a task exited non-zero, its health check timed out, or it exited before it was ready and won't be restarted. |
| `blocked` | Something it waits on failed, so it was never started. |
| `stopping`, `stopped` | Being stopped; stopped on request or never started. |

The stack's state is `stopping` while shutting down; otherwise `degraded` if any service is `failed`, `blocked`, `exited` or `restarting`, or is `starting` again after a crash restart; otherwise `starting` if any is `waiting` or `starting`; otherwise `running`.

Startup events (`StartupEvent`), on the pipe only: `listening { pid }`, `service { service, state, message }`, then exactly one of `ready` or `failed { service, message }`.

### Client

`Client` is blocking (no tokio needed in the CLI):

| Item | Purpose |
|---|---|
| `Client::connect(&paths, id)`, `Client::connect_path(path)` | Connects. `ClientError::NotRunning` if nothing listens; check `stako_state::liveness` to tell a crashed stack from a stopped one. |
| `set_timeout(Option<Duration>)` | Read and write timeout. None by default, because `start` and `restart` wait for health checks. |
| `status()`, `start(&[…])`, `stop(&[…])`, `restart(&[…])`, `restart_with(&[…], updates)`, `shutdown()` | Send one request and read its reply. `restart` sends no updates. |
| `follow_logs(&[…]) -> LogFollower` | Consumes the client. `LogFollower::next_line()` returns `Ok(None)` when the supervisor closes the stream; it is also an `Iterator`. |
| `request(&Request) -> Response`, `send`, `receive` | The raw protocol. |

`ClientError::VersionMismatch { supervisor, client }` prints *"this stack's supervisor speaks protocol version N, but this stako speaks version M; restart the stack with the current stako (`stako <stack> down`, then `stako up`)"*. `ClientError::Rejected(ErrorReply)` carries the supervisor's error; `ClientError::kind()` gives its kind.

## Behaviour

**Readiness.** A service is *ready* while its current process runs and its health check has passed in this run (or it has no check). It stops being ready the moment that process exits, while it waits out a backoff, and while a restarted process's check hasn't passed again. The supervisor also remembers whether it has *ever* been ready since it was last started; that decides `exited` versus `failed`, the health deadline, and whether a `starting` service makes the stack `degraded`. Both are cleared when the service is stopped.

**Order.** A session first waits until every `after` condition holds: `started` while the dependency has a running process, `healthy` while it is ready, `completed` once a task exited 0. A dependency that is restarting is waited for, not treated as ready. If a dependency's session ends without meeting the condition (failed, blocked, exited, stopped), the service becomes `blocked` and never starts. Unrelated services keep starting.

**Concurrent requests.** Every lifecycle change of a service (claiming it for a start, stopping it) holds that service's lock, so changes to one service happen one at a time. A `stop` signals the service's session and waits until the session has ended and its process group is gone before it marks the service `stopped`; a second `stop`, or a `shutdown` that arrives during a `stop`, waits for the same thing. A `restart` is a `stop` followed by a `start`, so it never starts a second process while the first is still stopping. Each check of the stop signal comes before the step it guards: before a service is reported ready, before a backoff, and before a spawn; the session's selects are `biased` towards the stop signal.

**`start`** starts the named services, plus every dependency that isn't running (a completed task counts as running for its dependents, and is only run again if named). A service already running is left alone. The reply comes once all of them are ready, or with the first failure (a `failed` service is reported before one `blocked` by it), or with `shutting_down` if a shutdown starts meanwhile.

**Updates on `restart`.** Protocol 2 added `updates` to `restart`, which is how a rebuild reaches a running stack. Before anything stops, the supervisor checks every update: the service must exist (`unknown_service` otherwise) and be named in `services`, and must keep its `kind`, driver type, `ports`, `url` and `after` (`bad_request` otherwise, naming what changed). An update must also be valid on its own: a `run` driver needs a non-empty program and an absolute working directory, a Compose service keeps its Compose service name, the stop timeout is not zero, environment names are valid and no value holds a NUL byte, a task has no health check, a health check has a non-zero interval and timeout and a valid target (an `http://` URL and statuses from 100 to 599, a non-zero port, a non-empty command, a regular expression that compiles), and the artifact is an absolute path. These checks are in `updates.rs`. Then the supervisor takes the lifecycle lock of every updated service (in name order) and keeps it through stop, swap and start: it re-checks for shutdown, stops the services with their old definitions, writes `resolved.json` with all the updates (`write_atomic`) and swaps each definition in memory, then claims the services for the start and releases the locks before waiting for readiness. If the write fails, the services are started again with their old definitions and the request fails with `service_failed`. Each session reads its service's definition once when it starts, so a process is always stopped with the definition it was started with; every process started after the swap, crash restarts included, runs the new definition, and a `start` racing with the restart can't start the old one. Each updated service's log gets `[stako] now runs <artifact>`. The supervisor knows nothing about builds.

**`stop`** stops only the named services, dependents first among them; services outside the set that depend on them keep running. **Shutdown** stops every service the same way: a service is stopped only once everything that waits on it has stopped, and services with no order between them stop at the same time.

**Stopping a process** asks the driver for a `StopAction`. For `Signal(sig)` the signal goes to the process group, and after `stop.timeout` the group gets `SIGKILL`. For `Command(cmd)` the command is run with its output captured, racing the service's process:

- the process exits first: done; the command gets up to `COMMAND_STOP_GRACE` (5 s) more to finish, then its group is killed, and its output is written to the service's log;
- the command fails (or can't be run): its last output lines (stderr, or stdout if stderr is empty) go to the service's log as `[stako] stop command: …` lines, and the group gets `SIGTERM`, then `SIGKILL` after `stop.timeout`;
- the command succeeds but the process is still running `STOP_COMMAND_DRAIN` (2 s) later, as when `compose stop` reached Docker before the attached `up` started the container: the group gets `SIGTERM`, then `SIGKILL` after `stop.timeout`;
- neither finishes within `stop.timeout + COMMAND_STOP_GRACE`: the group gets `SIGKILL`.

Either way the group gets `SIGKILL` once the leader has exited, so nothing in it outlives the service.

**Environment.** A service's process, its health check `cmd`, its stop command and a driver's `prepare` commands inherit the supervisor's own environment, which is the environment of whoever ran `stako up`, with the command's `env` added on top (a variable in both takes the value from `env`). This is intended: tools found through `PATH`, `HOME`, proxy and locale settings and the like work the same as in the user's shell. The exception is a stack that uses Compose: there every one of those processes first drops every inherited `COMPOSE_*` variable (`Drivers::env_remove`, applied as `LaunchCommand::env_remove`), so `COMPOSE_PROFILES`, `COMPOSE_ENV_FILES`, `COMPOSE_PATH_SEPARATOR` and the like from the user's shell can't change what Compose does; the stack's own `COMPOSE_PROJECT_NAME` and `COMPOSE_FILE` come back with `env`. A stack started from a different shell can therefore see different values for variables the manifest doesn't set; anything a service depends on should be in the manifest's `env`.

**Processes.** Every process runs in its own process group (`process_group(0)`), with stdin on `/dev/null`, stdout and stderr piped to the log, the environment above, and `supervisor.lock` closed. As soon as it is spawned its `ProcessRecord::capture(service, pid, pid)` is added to `processes.json`. When the leader exits on its own, the rest of its group gets `SIGKILL` and the record is removed. (After a stop, the group was already killed while the leader was known to be unreaped, so no signal is sent to a group id that may have been reused.) (The group id can't be reused while any member is alive; between the leader being reaped and that `killpg` there is a window of microseconds in which the id could only be reused if every pid on the system were cycled through.)

**Health checks** run once per run of the process, until they pass:

- each `http`, `tcp` and `cmd` attempt is limited to `attempt_limit(interval)` = max(interval, `MIN_ATTEMPT_LIMIT` = 5 s), and is also cut off at the check's deadline; attempts start `interval` apart and never overlap;
- `http` is a minimal HTTP/1.1 client over a plain TCP connection: it sends the method, the headers, `Host` and `Connection: close` unless given, `Content-Length` when there is a body or the method isn't `GET` or `HEAD` (compared without case, and never alongside a `Transfer-Encoding` header), and the body. It reads the response head (at most 64 KiB), skipping `1xx` responses other than `101`, takes the status from the status line, then reads and discards up to 64 KiB of the body for up to a second so the server doesn't see a reset. Redirects are never followed; `Expect::accepts` decides. `https://` URLs fail with a message suggesting `tcp` or `cmd`;
- `tcp` connects to `127.0.0.1:<port>`;
- `cmd` runs in its own process group with the service's environment; one that runs over its limit is killed with its whole group;
- `log` matches each output line of the current run against the regular expression. A new run has a new matcher, so a match from before a restart doesn't count.

The deadline is `timeout` from when the session started, across crash restarts, until the service has been ready once; a service that crash-loops before it is ready therefore fails after `timeout`. The backoff before a restart is cut short by that deadline: once it passes, the service fails with *"the health check did not pass within …: the process …"* instead of being spawned again. After it has been ready, each new run gets its own `timeout`. A check that times out marks the service `failed`, and its process is stopped.

**Restarts.** When a process exits, its `restart` policy decides: `always` restarts it (except a task that succeeded), `on-failure` restarts it unless it exited 0, `never` doesn't. The delay starts at `MIN_BACKOFF` (1 s) and doubles up to `MAX_BACKOFF` (30 s); it goes back to 1 s after a run that lasted at least 30 s. Restarts reuse the service's current resolved command (the one a `restart` last swapped in), never rebuild, and count in `restarts`. A `restart` request starts a new session, which resets the count.

## Drivers

```rust
pub trait ServiceDriver: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn prepare(&self, services: &[(&str, &ResolvedService)]) -> Result<Vec<LaunchCommand>, DriverError> { Ok(vec![]) }
    fn launch(&self, name: &str, service: &ResolvedService) -> Result<LaunchCommand, DriverError>;
    fn stop(&self, name: &str, service: &ResolvedService) -> StopAction { StopAction::Signal(service.stop.signal) }
}

pub struct LaunchCommand { pub argv: Vec<String>, pub cwd: PathBuf, pub env: BTreeMap<String, String>, pub env_remove: Vec<String> }
pub enum StopAction { Signal(Signal), Command(LaunchCommand) }
```

A driver only describes commands; the core runs them. It spawns the `launch` command as the service's process, with everything above (groups, records, logs, health, restarts) applied the same way to every driver.

- `prepare` is called once per start operation (the initial start, and each `start` or `restart` request) with every service of that driver about to start, before any of them is launched. Start operations run their `prepare` one at a time. Its commands run one after another to completion, each in its own process group, with output in `supervisor.log`; a non-zero exit fails that driver's services with the command's last stderr lines, and other drivers' services carry on. A `stop` of a service waiting for its `prepare` stops it at once. On shutdown a running `prepare` command is killed with its whole group, and its services end as `stopped`, not `failed`. It must be safe to call again.
- `launch` returns the long-running command. Its stdout and stderr become the service's log, its exit is the service's exit.
- `stop` says how to stop it (see Behaviour).
- `name` is what `status` reports as `driver`.

`env_remove` names inherited variables the process must not get; they are removed before `env` is applied. Drivers normally leave it empty: the core adds `Drivers::env_remove()` to every command it runs.

`Drivers::for_stack(&ResolvedStack)` builds the drivers for a stack, and `Drivers::for_service(&ResolvedService)` picks one by `service.driver`. `Drivers::env_remove()` lists the supervisor's inherited `COMPOSE_*` variables (names starting with `COMPOSE_VARIABLE_PREFIX`) when the stack uses Compose, and nothing otherwise. The run driver, `RunDriver`, launches `Driver::Run { argv, cwd }` with the service's `env`, and stops with the service's `stop.signal`.

### The Compose driver

`ComposeDriver::new(&ResolvedCompose, &client_env)` is what `Drivers::for_stack` uses for `compose:` services when the stack has a Compose project. (A stack without one gets a placeholder whose `launch` fails with "service `x` uses `compose:`, but the manifest has no `compose` section"; validation already rules that out.)

Every command it builds starts with the manifest's `compose.command` (default `docker compose`, `DEFAULT_COMPOSE_COMMAND`), then `-p <project> -f <file>…` with the stack's project (`stako-<id>`) and absolute Compose files, so the project never depends on the inherited environment, a `.env` file, or whether the Compose implementation reads `COMPOSE_FILE`. Each runs in the directory of the first Compose file, which is Compose's own project directory (relative paths in the file resolve against it either way).

Every command runs with the stack's `client_env` (the top-level `env` plus the built-in variables, `COMPOSE_PROJECT_NAME` and `COMPOSE_FILE` among them), so Compose interpolates the file the same way for each and never sees a changed configuration. Validation forbids `env` on `compose:` services, so a Compose service's resolved `env` is the same as `client_env`. A command is refused (`DriverError`) when the Compose command, the project or the file list is empty; `stop` then falls back to the service's stop signal.

| Method | Command |
|---|---|
| `prepare` | `<compose> -p <project> -f … up --no-start --no-deps <svc…>`: one command for every Compose service being started, in the order given, each Compose service once. Nothing when no service is passed. It creates the project's network and named volumes and the named services' containers, pulling missing images, but unlike `create` doesn't follow `depends_on`, so services a profile leaves out are never created. |
| `launch` | `<compose> -p <project> -f … up --no-deps --no-log-prefix --no-color --exit-code-from <svc> <svc>` |
| `stop` | `StopAction::Command(<compose> -p <project> -f … stop -t <seconds> <svc>)`, with `stop.timeout` rounded up to whole seconds (at least 1), so Compose never gets less time than the manifest asked for. |

`<svc>` is the Compose service (`compose: postgres`), not the stako service's name. `prepare` runs once per start operation, so concurrent `up`s never race to create the network. The launch command's `env` is what the service's health check gets, so a `cmd` check such as `docker compose exec -T postgres pg_isready`, and a task such as the example's `migrate` (whose own `env` also holds the built-ins), reach the stack's own project.

The attached `compose up` is an ordinary process group with a process record, so restarts, logs, health checks and crash cleanup work as for run services. `stop_leftover_processes` sends it `SIGTERM`, on which Compose stops the service's container; a `SIGKILL`ed `compose up` leaves its container running. Either way the containers, volumes and networks remain until `remove_compose_project` runs.

### Removing a Compose project

```rust
pub fn remove_compose_project(entry: &stako_state::StackEntry) -> Result<(), stako_supervisor::Error>
```

`down` and `prune` call it after the supervisor has stopped (or `stop_leftover_processes` has run), before `remove_stack`. It needs only the registry entry, and runs

```
<compose_command> -p <compose_project> down -v --remove-orphans
```

- **No `-f`, ever.** Compose finds the project's containers, networks and named volumes by their `com.docker.compose.project` label, so `down` by project name removes everything whether or not the source directory and Compose files still exist. With `-f`, Compose would interpolate the file, and a file written as the manifest docs recommend (`${POSTGRES_PORT:?run via stako}`) fails without the stack's environment, which the registry entry doesn't hold.
- **From `/`** (`TEARDOWN_DIR`), with every inherited `COMPOSE_*` variable removed, and with no other environment: with no Compose file read, nothing needs interpolating. A `.env` file in the source directory, or a `COMPOSE_FILE` inherited from `stako exec`, would otherwise make Compose load a Compose file and fail the same way.
- A stack uses Compose when its entry has a `compose_command` or any `compose_files`; otherwise the function returns `Ok(())` without running anything. `up` should therefore record `compose_command` (the resolved `compose.command`, default included) and `compose_files` for every Compose stack. A missing `compose_command` with files recorded falls back to `docker compose`.
- For a stack that uses Compose it refuses (`Error::Compose`) an invalid stack id, a `compose_project` that isn't `stako-<id>` (an empty one included), and an empty `compose_command`, so a damaged entry can neither remove another project's volumes nor be skipped silently.
- It is safe to call again: removing a project that is already gone succeeds.
- A command that can't be run, or exits non-zero, gives `Error::Compose { project, message }` with the command and its last stderr lines (stdout's, if stderr is empty). Keep the registry entry in that case, so `prune` can try again.

## Crash cleanup

```rust
pub fn stop_leftover_processes(paths: &Paths, id: &str, stop_timeout: Duration) -> stako_state::Result<LeftoverCleanup>
```

For `down` and `prune` on a crashed stack. Hold the stack's lock first (`stako_state::try_lock_supervisor`), so no supervisor can be writing `processes.json`. It loads the records and:

1. sends `SIGTERM` to each group with `ProcessRecord::signal_group`, which refuses stale records (rebooted machine, reused pid, leader in another group);
2. waits up to `stop_timeout` for every signalled leader to be gone;
3. sends `SIGKILL` to the groups still alive, and waits up to `KILL_WAIT` (2 s);
4. saves `processes.json` with only the records it failed to stop.

`LeftoverCleanup` lists the records `stopped` by `SIGTERM`, `killed`, `stale` (nothing to signal) and `failed` (with a reason); `is_complete()` is true when nothing failed. A record whose leader is gone can't be signalled safely even if other members of its group remain, so they are left alone. Records carry no stop signal, so cleanup always uses `SIGTERM`; pass the largest `stop.timeout` from the stack's `resolved.json` if it is still there, or the default 10 s.

For a stack with Compose services, follow it with `remove_compose_project(&entry)`: stopping the attached `compose up` processes stops (or, after `SIGKILL`, leaves running) the containers, but only `down` removes them, their volumes and the network.

## The lock

The supervisor owns `supervisor.lock` from `up` handing it over (fd 3, inheritable only across that one `exec`) until it exits; `adopt` makes it close-on-exec again before any service starts. Services are spawned by tokio, which only passes stdio, so no service ever holds a copy, and a killed supervisor makes the stack `crashed` at once. The exception is the fork window described in [stako-state](stako-state.md): another thread forking just as the supervisor dies can hold a copy for a moment, so a check right after a `SIGKILL` can see the stack alive for a few milliseconds. Tests that wait for `crashed` retry for a few seconds.

## Example

```rust
use std::process::Command;

use stako_state::{Paths, liveness, Liveness};
use stako_supervisor::{Client, StackFile, StartupEvent, spawn_supervisor};

fn start(paths: &Paths, created: stako_state::CreatedStack, stack: stako_manifest::ResolvedStack,
         selected: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let id = created.entry.id.clone();
    StackFile::new(&id, &created.entry.name, stack, selected).write(paths)?;

    let mut command = Command::new(std::env::current_exe()?);
    command.arg("__supervise").arg(&id);
    let mut process = spawn_supervisor(command, &created.lock)?;
    drop(created.lock);

    process.startup.wait_until_ready(|event| {
        if let StartupEvent::Service { service, state, .. } = event {
            eprintln!("{service}: {state}");
        }
    })?;

    let mut client = Client::connect(paths, &id)?;
    let status = client.status()?;
    println!("{} is {}", status.name, status.state);
    client.restart(&["api".to_owned()])?;
    for line in Client::connect(paths, &id)?.follow_logs(&[])?.take(10) {
        let line = line?;
        println!("{} {} {}", line.time, line.service, line.line);
    }
    client.shutdown()?;
    while liveness(paths, &id)? == Liveness::Alive {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Ok(())
}
```

## Tests

`tests/supervisor/` runs the supervisor as a real separate process. The test binary is its own harness: `supervisor_harness` is a test that does nothing unless `STAKO_TEST_SUPERVISE=<id>` is set, in which case it calls `SuperviseArgs::from_inherited_fds` and `supervise` and exits. `support::Fixture::launch` writes a manifest to a temporary directory, resolves it, creates the stack under a temporary `STAKO_HOME`, and starts the test binary through `spawn_supervisor` with `supervisor_harness --exact`. `STAKO_TEST_LOG_MAX_BYTES` sets the rotation size. Dropping a `Stack` kills its supervisor and runs `stop_leftover_processes`, so no test leaves processes behind. It also removes the stack's socket. `closed_fds_harness` is a second harness: with `STAKO_TEST_CLOSED_FDS` set, it closes descriptors 0 to 4 and checks that `spawn_supervisor` still reports a failed `exec` and still starts a working supervisor. `compose.rs` needs Docker and Compose: each test checks `docker info` and `docker compose version` first and returns early, printing why (visible with `--nocapture`), when either fails, as on GitHub's macOS runners. It copies `examples/shopfront` into a temporary directory, leases ports through `create_stack` from a pool of its own (so parallel tests never lease the same block), runs the `test` profile, and covers two stacks' Postgres data staying apart, one `up --no-start` per start operation for both Compose services, `compose stop`, a `stop` arriving while `compose up` is still starting the container (no container left running), and a `SIGKILL`ed supervisor whose source directory is deleted leaving no containers, volumes or networks after `stop_leftover_processes` and `remove_compose_project`. A drop guard calls `remove_compose_project` for every project a test creates, even when it fails, and prints any failure. `compose_commands.rs` needs no Docker: it runs a stack whose `compose.command` is a small shell script that records its arguments and environment, and checks that every process of a Compose stack drops inherited `COMPOSE_*` variables, that a stack without Compose keeps them, and both stop-command fallbacks (a failing stop command, and one that succeeds while the process stays attached). `Fixture::env` adds variables to the supervisor's environment. `concurrency.rs` covers overlapping `stop`, `restart` and `shutdown` requests and readiness during a dependency's restart. `updates.rs` covers a `restart` with an update (the new definition runs, is kept for a crash restart and in `resolved.json`), the old process being stopped before `resolved.json` changes, and rejected updates changing nothing (kind, driver, `url`, `after`, an empty command, a relative working directory, a zero stop timeout, a bad variable name, a zero health interval, a bad regular expression, port 0, a relative artifact). A unit test in `src/updates.rs` covers renaming a Compose service. Tests wait by polling (`eventually`, `wait_for_state`), never by fixed sleeps alone, and `ReservedPort` holds a bound but not yet listening socket so no other process can take a port a test is about to use.

## Layout

| File | Holds |
|---|---|
| `supervise.rs` | `supervise`, `SuperviseArgs`, the socket, signals, startup reporting. |
| `supervisor.rs` | The core: sessions, ordering, health and restart loop, stopping, status. |
| `server.rs` | One socket connection: requests and `follow_logs`. |
| `client.rs` | The blocking client. |
| `startup.rs` | `spawn_supervisor`, the fixed descriptors and the startup pipe. |
| `protocol.rs` | Every message type and the versioned codec. |
| `stack_file.rs` | `resolved.json`. |
| `drivers/` | The driver trait, `RunDriver`, and `ComposeDriver` with `remove_compose_project` (`drivers/compose.rs`). |
| `health.rs` | Health checks and the HTTP client. |
| `logs.rs` | Log files, rotation and paths. |
| `process.rs` | Spawning, signalling groups, process records. |
| `cleanup.rs` | `stop_leftover_processes`. |
