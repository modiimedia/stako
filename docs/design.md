# stako design and plan

> **Living document.** This is the plan for getting stako to a first usable version. It changes as we learn: decisions are recorded in the [decision log](#decision-log), and progress in [Status](#status).
>
> Last updated: 2026-12-17

## Summary

stako runs many isolated copies of a dev stack on one machine. Each copy, a **stack**, gets its own ports, data, containers, processes and logs, all derived from a single manifest. Agents and people can start stacks in parallel, run commands against a specific stack, and see who started each one and why.

The first version, **v0.1**, has one job: prove that this works in real use. It covers the core loop (declare, start, use, stop, clean up) on macOS and Linux, and nothing beyond what that needs.

## Problem

Local dev setups usually assume one stack per machine. When several stacks run at once, for example two coding agents plus a person, they collide:

- **Ports.** Two Postgres containers can't both listen on 5432.
- **Data.** One stack's background workers act on rows another stack's tests created.
- **Control plane.** A second `up` silently attaches to the first stack's supervisor and runs the wrong code.
- **Names and paths.** Fixed container names, log files and job directories get overwritten.
- **Binaries.** A rebuild for one stack swaps the binary under another.

Port clashes are the visible symptom. Data and control-plane sharing cause the confusing failures, so isolating ports alone isn't enough.

## Goals for v0.1

1. **Isolation.** Any number of stacks from the same manifest run at once without sharing ports, data, containers, processes, logs or binaries.
2. **One source of truth.** Every service's ports, dependencies, health check and addresses are declared once, in `stako.yaml`.
3. **Commands against a stack.** `stako <stack> exec -- <cmd>` runs any local command with that stack's addresses.
4. **Throwaway stacks.** `stako run -- <cmd>` starts a stack, runs a command against it, and always tears it down.
5. **Ownership.** Every stack records its owner, purpose and labels. Agents can find their own stacks, and changing someone else's needs `--force`.
6. **Cleanup.** Stacks whose supervisor died, or that sat idle too long, can be found and removed.
7. **macOS and Linux**, with the same behaviour on both.
8. **The default stack is unchanged.** A stack started with `--default-ports` uses each service's usual ports, so adopting stako doesn't change anyone's normal workflow.
9. **Agent-friendly.** Every command has `--json` output, no command hangs a caller that captures its output, and errors say what to do next.

## Non-goals for v0.1

- A Kubernetes driver, warm pools, data snapshots, imports and exports between manifests, per-stack hostnames.
- A lint for hard-coded ports.
- Ongoing health monitoring. Health checks only decide when a service is ready.
- Memory reporting per stack.
- A TUI, Windows support, or running across machines.
- Automatically stopping stacks when their owner's process exits. v0.1 only reports idle and crashed stacks; `prune` removes them.
- Isolating build caches. Builds are the user's; stako only pins what a stack runs.
- Caring how a stack's source got there: worktrees, clones and test runners are all the same to stako.

Each of these is worth revisiting once v0.1 has been used for real. See [After v0.1](#after-v01).

## Concepts

| Term | Meaning |
|---|---|
| **Manifest** | `stako.yaml`: the services, their ports, health checks, dependencies and environment. Specified in [manifest.md](manifest.md). |
| **Stack** | One running copy of a manifest. It has an ID, a name, a set of ports, a state directory and one supervisor. |
| **Source directory** | The directory a stack was started from. Its manifest, as it was at `up`, is what the stack runs. |
| **Port block** | A range of 100 ports leased to one stack from the machine-wide pool. |
| **Default stack** | A stack started with `--default-ports`, which uses the manifest's declared ports. |
| **Registry** | The machine-wide record of every stack. |
| **Supervisor** | The background process that runs one stack's services. |
| **Owner** | Who started a stack: `$STAKO_OWNER`, or the OS user if that isn't set. |
| **Labels** | `key=value` pairs on a stack. `purpose` is a built-in label, set with `--purpose`. |

## How it works

### Architecture

```
  stako CLI ──────────────► registry.json   (changed only while holding registry.lock)
      │                        every stack: id, name, ports, owner, labels, paths
      │ Unix socket
      ▼
  supervisor (one per stack, detached, holds the stack's supervisor.lock)
      ├── run driver ──────► host processes (own process groups)
      ├── compose driver ──► docker compose, one service each, own project
      ├── health checks
      └── logs ────────────► <stack dir>/logs/<service>.log
```

There is one binary, `stako`. It acts as the CLI, and as a stack's supervisor when started with a hidden `stako __supervise <id>` command. Drivers implement one shared trait, so the Compose driver and any later driver plug in without changing the supervisor's core.

### State on disk

| What | Where |
|---|---|
| State root | `$STAKO_HOME`, default `~/.local/state/stako` on both platforms |
| Registry | `<root>/registry.json`, plus `<root>/registry.lock`, which is never replaced |
| Stack directory | `<root>/stacks/<id>/`: manifest snapshot (`stako.yaml`), the resolved stack (`resolved.json`), logs, `supervisor.log`, pinned artifacts (`artifacts/<service>.<n>`), `artifacts.lock`, `supervisor.lock`, `processes.json`, `last_activity` |
| Machine config | `~/.config/stako/config.toml`, optional. See [Machine config](#machine-config). |
| Supervisor sockets | `$XDG_RUNTIME_DIR/stako/` on Linux, falling back to `/tmp/stako-<uid>/`; `/tmp/stako-<uid>/` on macOS. If `$STAKO_HOME` is set, the directory name gets a short hash of it (`stako-<hash>`, `stako-<uid>-<hash>`), so isolated test setups don't share sockets. Each stack's socket is `<id>.sock`. |

**The registry** is only changed while holding an exclusive lock on `registry.lock`, and only read while holding at least a shared one. Writes go to a temporary file, are flushed, then renamed over `registry.json`. The file has a format `version`, and a stako that doesn't know the version refuses it. Locking a separate file matters: renaming over a locked file would let two processes each believe they hold the lock.

**Socket directories** are created with mode `0700`, and stako refuses to use one that is a symlink, isn't owned by the current user, or that anyone else can access. The state root and stack directories are also created with mode `0700`. Socket paths are kept under 104 bytes, the macOS limit.

### The registry

Each stack's entry holds everything commands need, so they work from any directory:

| Field | Meaning |
|---|---|
| `id` | Generated, 8 lowercase letters and digits. |
| `name` | Unique on the machine. See naming rules below. |
| `manifest_name`, `manifest_path`, `source_dir` | Where the stack came from. |
| `profile` | The profile it was started with, if any. |
| `ports` | Every port the stack holds: service, port name and number. |
| `default_ports` | Whether it holds the manifest's declared ports. |
| `compose_project`, `compose_files`, `compose_command` | For cleanup, even if the source directory is gone later. |
| `owner`, `labels`, `created_at` | Ownership and metadata. |

**Stack names** are lowercase letters, digits and `-`, start with a letter, and are at most 63 characters. They can't be the name of any stako command, global or per-stack. A name stays taken until its stack is removed, including while the stack is crashed. If `up --name` is given a name in use, it fails and says which stack holds it.

The Compose project is always `stako-<id>`, never derived from the name, so it is always a valid project name.

**Stack state** isn't stored; it's worked out when needed:

| State | Meaning |
|---|---|
| `starting` | `up` is building or starting services. |
| `running` | Every started service is running, and every health check has passed. |
| `degraded` | A service has exited and isn't being restarted, or is restarting after a crash. |
| `stopping` | `down` is in progress. |
| `crashed` | The supervisor is gone but the stack wasn't removed. |

### Liveness

A stack's supervisor holds an exclusive lock on its `supervisor.lock` for as long as it runs. `stako up` takes that lock first and hands it to the supervisor, so a stack is never without it while starting. The operating system releases the lock when the holder dies, even from `SIGKILL`, so a stack is `crashed` exactly when its lock can be taken. That avoids trusting process IDs, which get reused. Commands that only read, like `stako ls`, never change the registry.

The lock is a `flock` lock, which belongs to the open file, so `up` and the supervisor share it across `exec`, and it stays held until the last copy of the descriptor closes. Checking liveness tries a shared lock on a separate descriptor, which never disturbs the holder, and two checks at once never make each other see a crashed stack as alive. The supervisor sets the descriptor close-on-exec as soon as it starts, so the services it runs never inherit the lock: if they did, a stack whose supervisor died would still look alive.

### Ports

- The pool is **20000–32767** by default, in blocks of 100 starting at the pool's first port, which gives up to 127 stacks per machine. Only whole blocks inside the pool are leased.
- Every port any stack holds is recorded in the registry. A block lease, or a `--default-ports` claim, is refused if it overlaps a port held by **any** stack on the machine, from any manifest.
- Inside a block, ports are numbered by service name, then port name. A stack's ports are fixed for its lifetime and stored in its registry entry.

#### Ports that something else holds

stako doesn't own the machine's ports, so it has to work around three kinds of other users.

**The operating system's ephemeral range.** Outgoing connections borrow ports from it, so a port in that range can be taken at any moment. Linux defaults to 32768–60999 and macOS to 49152–65535, but both can be changed. stako reads the current range when it allocates (`/proc/sys/net/ipv4/ip_local_port_range` on Linux, the `net.inet.ip.portrange.first` and `.last` sysctls on macOS) and never leases a block that overlaps it. If the pool and the range overlap, `stako ls` and `stako validate` say so and suggest a different pool.

**Programs that are already listening.** Before leasing a block, stako tries binding every port in it on `127.0.0.1`, `::1`, `0.0.0.0` and `::`, without `SO_REUSEADDR` (which on macOS would let a wildcard bind succeed next to a listener on one address), and skips the whole block if any port is taken. A machine without IPv6 doesn't count as the IPv6 addresses being taken. This catches anything running at that moment, including ports published by Docker containers that aren't stako's.

**Programs that listen later, or on fixed well-known ports.** A program that starts after a block was leased can still take one of its ports. The common culprits are known, so some ports are excluded from every block:

- a built-in list of well-known dev ports inside the pool, such as MongoDB's 27017–27019 and Steam's local streaming ports 27036–27037. The list is kept short and grows as real use finds more;
- the user's own list, in the machine config file (below).

A block containing an excluded port is skipped entirely, so positions inside blocks stay consistent.

**When a port is taken anyway**, the service that can't bind fails to start, and stako says which port it was and which process holds it, using `lsof` on macOS and `ss` on Linux. stako doesn't move a running stack to new ports, because other services already have the old ones in their environment. Running `stako up` again leases a different block.

**Default ports** can't be moved, so `--default-ports` fails straight away if any is taken, naming the process that holds it, or saying that this user may not bind it (ports below 1024 without root). For holders that are part of the OS, the error also says how to free the port. The most common one: on macOS, the AirPlay Receiver (shown as `ControlCenter`) holds ports 5000 and 7000, and can be turned off in System Settings → General → AirDrop & Handoff.

#### Machine config

Optional, in `~/.config/stako/config.toml` on both platforms (or `$STAKO_CONFIG`):

```toml
[ports]
pool = "20000-32767"          # must not overlap the ephemeral range
exclude = [24800, "28000-28010"]  # ports or ranges never leased
```

The pool must hold at least one block of 100 ports. Exclusions are port numbers or `"A-B"` strings. Unknown keys are errors. If the ephemeral range can't be read, stako assumes the platform default.

Changing the pool only affects stacks started afterwards.

### Lifecycle of `stako up`

1. Load and validate the manifest. Check the requested name is free.
2. Run each distinct `build` command of the services that will start once, in the source directory, with its output on stderr. If one fails, stop: nothing has been leased yet.
3. Holding `registry.lock`: lease ports, create the stack's directory and take its `supervisor.lock`, then write its entry. If anything fails, the directory is removed, so the registry never lists a stack that has no directory.
4. Copy each `artifact` into the stack directory, as `artifacts/<service>.1`. If a copy fails (for example, the build didn't produce the artifact), the stack is removed again, with its directory and lease.
5. Snapshot the manifest and write the resolved stack to `resolved.json`: every service's resolved command, environment, health check and ports, and which services to start.
6. Start the supervisor detached, in its own session, with stdin, stdout and stderr on `/dev/null` and its own diagnostics in `<stack dir>/supervisor.log`. It inherits the `supervisor.lock` as fd 3 and a startup pipe as fd 4. It reports on the pipe once its socket is listening, or writes the reason and exits if it can't start.
7. The supervisor starts services in dependency order, reporting each service's state changes on the startup pipe, then `ready` or `failed`. `up` prints that progress on stderr until every started service is ready.
8. Print the result: the stack's name and how to use it, or with `--json`, an object with `name`, `id`, `owner`, `ports`, `env` and the services' states on stdout.

If a service fails to start, `up` prints the last 30 lines of its log, leaves the stack in place so it can be inspected, and exits non-zero. The supervisor keeps running, with the stack `degraded`, and services that don't wait on the failed one keep starting. `stako <stack> down` removes it.

If `up` is interrupted (`SIGINT`, `SIGTERM` or `SIGHUP`) after it has leased ports, it stops whatever it has started and releases the lease before exiting with 128 plus the signal. Before the lease, nothing needs undoing, so the signal's default action applies. `up` blocks those signals from just before it takes the lease until its handlers are in place, so a signal in between waits and then removes the stack, and the supervisor starts with the signal mask `up` started with. A signal that `up` or `run` was started with set to ignored (as `nohup` does for `SIGHUP`) stays ignored. A signal that arrives after the stack is ready doesn't interrupt the summary or JSON being printed; `up` still exits with 128 plus the signal.

### Supervisor

- **Host processes** start in their own process group. Stopping sends the service's stop signal to the group, then `SIGKILL` after its timeout.
- **Process records.** Every process group the supervisor starts is written to `processes.json` with its service, the leader's process ID and start time, and the machine's boot ID (on macOS, `kern.bootsessionuuid`, which unlike the boot time doesn't move when the clock changes). Cleanup only signals a group whose leader still has the same start time and is still in that group, and only if the machine hasn't rebooted, so a reused process ID is never killed by mistake. A leader that has exited but not been reaped still counts for signalling, because its group's other members may be running.
- **Compose services.**
  - `<compose>` is the manifest's `compose.command` followed by `-p stako-<id> -f <file>…`, so the project never depends on the inherited environment or a `.env` file. The commands run in the directory of the first Compose file, Compose's own project directory.
  - Before starting any, the supervisor runs `<compose> up --no-start --no-deps <svc…>` once for all the Compose services of that start operation, so concurrent starts don't race to create the project's network and volumes. Unlike `create`, it doesn't follow `depends_on`, so services a profile leaves out are never created.
  - Each service then runs attached: `<compose> up --no-deps --no-log-prefix --no-color --exit-code-from <svc> <svc>`.
  - Stopping runs `<compose> stop -t <timeout> <svc>`, with the timeout rounded up to whole seconds. Its output goes to the service's log. If it fails, the attached `up` gets `SIGTERM`, on which Compose stops the container itself; if it succeeds but `up` is still attached two seconds later (a stop that reached Docker before `up` started the container), `up` gets `SIGTERM` too. `SIGKILL` follows after the stop timeout either way.
  - Every Compose command that reads the Compose file (`up --no-start`, the attached `up`, `stop`) gets the stack's `client_env`, so `${VAR:?}` in the Compose file resolves, and resolves the same way for every command, so Compose never sees a changed configuration and recreates a container. A `compose:` service therefore can't set its own `env`.
  - In a stack that uses Compose, every process the supervisor starts (Compose commands, `run` services, tasks, health `cmd`s, stop commands) drops every `COMPOSE_*` variable it would inherit, before the stack's own environment is applied. `COMPOSE_PROFILES`, `COMPOSE_ENV_FILES` or `COMPOSE_PATH_SEPARATOR` from the shell that ran `up` would otherwise change what Compose does. The stack's own `COMPOSE_PROJECT_NAME` and `COMPOSE_FILE` stay.
  - Removing a stack runs `<compose command> -p stako-<id> down -v --remove-orphans`, from the registry entry alone. It never passes `-f`, runs from `/`, and drops inherited `COMPOSE_*` variables: Compose finds the project's containers, volumes and networks by label, so no Compose file or environment is needed, and cleanup still works after the source directory is deleted.
- **Order.** Services start once their `after` conditions hold, and stop in reverse order. `start` also starts anything the service waits on that isn't running; `stop` stops only the named services, so their dependents keep running.
- **Health checks** run until they pass once, or until their timeout. There is no ongoing monitoring in v0.1. A service restarted after a crash is checked again, from the start (a `log` match resets), and shows as `starting`, with the stack `degraded`, until the check passes. The timeout runs from the first start until the service has been ready once, so a service that crashes over and over before it is ready still fails.
- **Failure.** If a task exits non-zero, a health check times out, or a service with `restart: never` exits before it's ready, nothing that waits on it starts, and `up` fails straight away.
- **Restarts.** A service that exits is restarted according to its `restart` policy, with backoff from 1 to 30 seconds, doubling each time and starting over at 1 second after a run of at least 30 seconds. A task that exits 0 is never restarted, even with `restart: always`. Automatic restarts never rebuild: they run the service's current resolved command, which after a `restart` points at the new copy.
- **Rebuilding on `restart`.** `stako <stack> restart` takes the stack's `artifacts.lock`, so restarts of one stack never interleave, then checks that the supervisor answers and speaks the same protocol, then runs the named services' builds in the source directory using the manifest snapshot in the stack directory, not the current `stako.yaml`. If a build fails, nothing is sent to the supervisor. Otherwise it copies each new artifact to the next number, resolves the snapshot again with the new paths (same ports and facts), and sends the changed services in the `restart` request. The supervisor checks them all first (each must be restarted by the request, keep its kind, driver, Compose service, ports, `url` and `after`, and be valid on its own). Then, holding the services' locks throughout, it stops the old processes with their old definitions, writes `resolved.json` and swaps the definitions in memory, and starts the services. A rejected update changes nothing. Only after the supervisor reports the restart finished does the CLI delete each restarted service's copies other than the current one and the one before it; after a refusal it deletes only its own unused new copies.
- **Logs.** Each service's stdout and stderr go to its own file, `logs/<service>.log`, each line prefixed with an RFC 3339 UTC timestamp with milliseconds, rotated at 10 MiB with three files kept (`<service>.log`, `.1`, `.2`). The supervisor adds its own lines about the service (started, exited, restarting, stopping) with a `[stako] ` prefix. The CLI reads them directly from disk, so they're readable even after the supervisor crashes.
- **API.** Newline-delimited JSON over the stack's Unix socket. Every message carries a protocol version (currently 2). Requests: `status`, `start`, `stop`, `restart` (which can carry updated resolved services), `follow_logs`, `shutdown`. If versions don't match, the CLI tells the user to restart the stack with the current stako. The messages are listed in [stako-supervisor internals](internals/stako-supervisor.md).
- **Stopping** the stack on `shutdown`, `SIGTERM`, `SIGINT` or `SIGHUP` stops every service in reverse dependency order, each with its stop signal and then `SIGKILL` after its timeout, then removes the socket and exits.
- **If the supervisor dies,** its services may keep running. `down` and `prune` on a crashed stack send `SIGTERM` to the recorded process groups (after the checks above), then `SIGKILL` to any still running after the stop timeout, and run `<compose command> -p stako-<id> down -v --remove-orphans`. Stopping an attached `compose up` stops or leaves its container; only `down` removes containers, volumes and the network.

### Commands against a stack

`exec` and `run` give the command the stack's top-level `env` from the manifest, plus the built-in variables (`STAKO_STACK`, `STAKO_STACK_ID`, `STAKO_STACK_DIR`, and `COMPOSE_PROJECT_NAME` and `COMPOSE_FILE` when the manifest uses Compose). Because `STAKO_STACK` is set, stako commands run inside `exec` target the same stack automatically. Before that environment is applied, the command loses any inherited `STAKO_STACK`, `STAKO_STACK_ID` and `STAKO_STACK_DIR`, and, in a stack that uses Compose, every inherited `COMPOSE_*` variable, as the supervisor's own processes do. `up` and `run` start the supervisor without inherited `STAKO_STACK*` variables, so running `up` inside another stack's `exec` doesn't leak that stack's name into the new one.

`exec` records activity, then replaces itself with the command, so signals, the terminal and the exit code behave exactly as if the command ran directly.

`run` starts a stack, runs the command, then removes the stack. The command runs in `run`'s own process group, so a signal sent to the group (a terminal's Ctrl-C or hangup, or `kill -INT -<pgid>`) reaches it directly. `run` forwards only the signal that is normally sent to one process: `SIGTERM`, which process managers, `timeout` and `kill <pid>` send. It doesn't forward `SIGINT` or `SIGHUP`, because those normally come to the whole group and the command already has them; forwarding them would deliver them twice, and programs that treat a second interrupt as "force quit" would skip their cleanup. So `kill -INT <run's pid>` alone doesn't reach the command; signal the group, or send `SIGTERM`. A `SIGTERM` sent to the whole group reaches the command twice. A `SIGTERM` that arrives after the stack is ready but before the command has started is delivered as soon as it starts, and `run` never signals the command's process ID after the command has exited. `run` removes the stack however the command ends. If the stack fails to start, `run` prints the failing service's last log lines, removes the stack (unless `--keep`), and exits with 125 without running the command. If the command succeeded but the stack couldn't be removed, `run` exits with 125.

`env` prints `export NAME='value'` lines, quoted safely for POSIX shells, or JSON with `--json`.

### Ownership and activity

- `owner` comes from `$STAKO_OWNER`, falling back to the OS user. An agent harness sets it once, and every stack the agent starts is tagged.
- `stop`, `start`, `restart` and `down` on a stack with a different owner need `--force`. The error names the owner and the stack's purpose.
- `prune` only touches the caller's own stacks unless given `--all-owners`.
- Every command that targets a stack updates `<stack dir>/last_activity`, an RFC 3339 timestamp written atomically. It's a separate file, so it doesn't need the registry lock. `stako ls` shows it, and `prune --idle <duration>` removes stacks idle for longer.

## CLI for v0.1

Commands that act on one stack take its name first: `stako <stack> <command>`. If the name is left out and `$STAKO_STACK` is set, that stack is used. Otherwise the command fails and lists running stacks.

Agents often guess the other order (`stako logs my-stack`). When the first word is a stack command and its first argument that isn't an option (or an option's value) is a stack name, the error says exactly what to type instead.

### Global commands

| Command | What it does |
|---|---|
| `stako up [--name N] [--profile P] [--default-ports] [--purpose TEXT] [-l k=v]… [--json]` | Start a stack and wait until it's ready. The name defaults to `<manifest name>-<4 random characters>`. |
| `stako run [--profile P] [--keep] [--purpose TEXT] [-l k=v]… -- <cmd>` | Start a throwaway stack, run the command once it's ready, then remove the stack, even if the command fails or is interrupted. `--keep` leaves the stack running if starting it or the command fails. Exits with the command's exit code. |
| `stako ls [--mine] [--here] [-l k=v]… [--json]` | List every stack on the machine: name, manifest, owner, state, age, last activity and purpose. `--here` limits it to the current manifest. |
| `stako prune [--idle DURATION] [--all-owners] [--dry-run] [--json]` | Remove your crashed stacks, and with `--idle`, your idle ones. |
| `stako validate [--json]` | Check the manifest, and print the services, ports and environment an example stack would get. |

### Stack commands

| Command | What it does |
|---|---|
| `stako <stack> status [--json]` | The stack's state, and each service's state, PID and ports. |
| `stako <stack> exec -- <cmd>` | Run a local command with the stack's environment. |
| `stako <stack> env [--json]` | Print the stack's environment. |
| `stako <stack> logs [service] [--tail N] [--all] [-f] [--since DURATION]` | Show logs, merged by timestamp if no service is given. Shows the last 200 lines unless `--tail` or `--all` says otherwise. |
| `stako <stack> restart <service>… [--no-rebuild] [--force] [--json]` | Rebuild, re-pin and restart services, waiting until they're ready. The build runs first; if it fails, nothing is stopped and the command exits 1. `--no-rebuild` restarts the same copy. |
| `stako <stack> stop <service> [--force]`, `start <service> [--force]` | Stop or start one service. `start` waits until it's ready. |
| `stako <stack> down [--force]` | Stop everything and remove the stack. |

Every command that prints information takes `--json`. Progress messages go to stderr, and results to stdout. `up --json` prints its object on failure too, with a `failure` field holding the failed service, the reason and its last log lines.

A stack can be named by its name or its id. A name can't be another stack's id, and a new stack's id is never another stack's name, so the two never collide; if an older registry has one anyway, the id wins. `start`, `stop` and `restart` take one or more services. `ls -l` is `--label`; `ls --long` adds the id, profile, ports, source directory and labels. `logs --json` prints one object per line. `logs --since` takes a duration or an RFC 3339 time, with `Z` or a numeric offset such as `+02:00`. A service a stack doesn't have is a usage error (2) for every command that takes services. `validate --profile P` shows the example stack for one profile. `stop` stops only the named services, and says so in its `--help`.

Exit codes are the same for every command:

| Code | Meaning |
|---|---|
| 0 | Success. |
| 1 | The command failed, including a stack that failed to start. |
| 2 | Usage: bad arguments, no stack given, or the wrong word order. |
| 3 | No such stack. |
| 4 | The stack belongs to someone else, and `--force` wasn't given. |
| 125 | `run` or `exec`: stako itself failed before the command ran. |
| 126, 127 | `run` or `exec`: the command couldn't be run, or wasn't found. |

`run` otherwise exits with its command's code, or 128 plus the signal that ended it. How each command maps onto the crates is in [stako-cli internals](internals/stako-cli.md).

## Implementation

### Language and libraries

**Rust**, for these reasons:
- The people most likely to contribute first already write it.
- [arri](https://github.com/modiimedia/arri) derives encoding, decoding and type definitions for every type stako reads or writes, without serde.
- tokio covers processes, timers and sockets; `nix` covers signals and process groups.
- It builds to a single binary for macOS and Linux.

Serialization uses **arri** (`#[derive(Arri)]`) instead of serde and schemars:
- JSON (`registry.json`, `processes.json`, the resolved stack, the supervisor's socket protocol, every `--json` output) is arri's JSON format. Types reading stako's own files are `#[arri(strict)]`.
- `stako.yaml` is parsed with saphyr (0.4) into a YAML tree that keeps line numbers, and decoded through an arri `Decoder` over that tree, so a decode error's field path maps back to a line. Shorthand forms (`port`/`ports`, `after` as list or map, `http` as path or object, commands as string or list) are hand-written `Decode` impls. Unknown keys are collected by a separate pass, so every one is reported at once.
- `config.toml` is parsed with a TOML library and decoded from the resulting `arri::Value`.
- Types arri doesn't implement (`PathBuf`, `Duration`) are stored as strings or newtypes with their own impls.

Expected crates: `clap`, `arri`, `saphyr`, a TOML parser, `tokio`, `nix`, `fs4` (file locks), a small HTTP client for health checks, `regex`, `tracing`.

### Repository layout

A Cargo workspace, split so that separate agents can work in parallel without touching the same files:

```
crates/
  stako-manifest/     types, YAML loading, validation, templates
  stako-state/        state paths, registry and locks, port allocation, stack directories
  stako-supervisor/   driver trait, run driver, health checks, ordering, logs, socket API
    src/drivers/compose.rs   the Compose driver
  stako-cli/          the `stako` binary: argument parsing, commands, output
xtask/                repo tooling: the comment checker (`cargo xtask comments`) and the validation scenarios (`cargo xtask scenarios`)
examples/
  shopfront/          a small runnable stack used by the end-to-end tests
```

Each crate keeps its integration tests in its own `tests/`; the end-to-end tests that run the real binary are in `crates/stako-cli/tests/e2e/`.

### No source comments

Source files contain no comments. The reason behind code goes in a name, a type, a test, or the docs, because comments drift out of date and nothing checks them. `cargo xtask comments` enforces this in CI, and `cargo xtask comments --strip --diff` removes comments from changed files.

It checks Rust, TOML, YAML and shell files, and skips Markdown and SQL. Allowed:

- shebangs;
- Rust doc comments that become user-facing text: on types deriving clap's `Parser`, `Args`, `Subcommand` or `ValueEnum`, or `arri::Arri`, and on their fields and variants. These are the CLI's `--help` and the descriptions in arri type definitions;
- one comment directly after a `stako-allow-comment` marker, for a person's deliberate choice. Agents don't add the marker to keep their own comments.

Text that only looks like a comment, such as `#` or `//` inside a string or a heredoc, isn't one.

### Testing

- **Unit tests** in each crate.
- **Integration tests** for the supervisor, using small fixture programs that sleep, crash, print readiness lines and serve HTTP.
- **End-to-end tests** that run the `stako` binary against `examples/` manifests, including the [validation scenarios](#proving-it-works).
- **CI** on Linux and macOS for every pull request. Docker-based tests run on Linux in CI and are run by hand on macOS until a macOS runner with Docker is set up.

## Work plan

Each workstream is sized for one agent and ends in a pull request to `master`. The project manager (Claude) writes the brief for each one, reviews every pull request against this document, and keeps [Status](#status) up to date.

**Second-opinion reviews.** Substantive changes to this document, and the pull requests for W1, W2, W3, W4 and W6, also get a read-only review from a model trained by a different team (currently Gemini, through the Antigravity CLI in plan mode). It catches things one model family consistently misses. Its findings are weighed like any reviewer's: the project manager decides which to act on and records design changes in the [decision log](#decision-log).

| # | Workstream | Depends on | Done when |
|---|---|---|---|
| W0 | **Scaffolding.** The workspace and its four crates, CI on Linux and macOS (fmt, clippy, tests), `AGENTS.md` and `CONTRIBUTING.md`, the [comment checker](#no-source-comments), and `examples/shopfront` made runnable: tiny Rust `api` and `worker` programs plus SQL migrations, so the example needs only Rust and Docker. | — | CI passes on both platforms, including the comment check. The checker has tests for every allowed case and for comment-like text in strings. The example's programs build. |
| W1 | **Manifest.** Types for everything in [manifest.md](manifest.md), YAML loading with unknown fields rejected (platform blocks included), every validation rule, `{{ }}` templates resolved for a given set of ports and stack facts, profiles and platform merging. | W0 | Every validation rule has a test. `examples/shopfront` loads, validates, and resolves both in full and with `--profile test`. Errors name the file, field and reason. |
| W2 | **State and ports.** State paths and socket directories (with the safety checks), the registry entry format, `registry.lock`, port leasing with the machine-wide overlap and busy-port checks, the ephemeral range and exclusions, the machine config file, `--default-ports` claims with holder names and OS hints, stack directories, `supervisor.lock`, `processes.json` and liveness. | W0 | Many processes leasing at once never overlap. Tests cover default-port conflicts between two manifests, skipping busy and excluded blocks, a pool overlapping the ephemeral range, naming the process holding a port, and a killed lock holder being seen as crashed. |
| W3 | **Supervisor.** The driver trait and run driver, process groups and process records, `after` ordering and failure, tasks, all four health checks with attempt limits, restart policies with backoff, logs with timestamps and rotation, the socket API with version checks, the startup pipe, orderly shutdown. | W1, W2 | Integration tests on both platforms cover start order, tasks, a failing dependency stopping `up`, each health check, crash restarts, log rotation, a version mismatch, and cleaning up after the supervisor is killed with `SIGKILL`. |
| W4 | **Compose driver.** `up --no-start` before start, attached runs with the flags above, `stop -t`, `down -v` by project, environment for every Compose command, cleanup after a crash or a deleted source directory. Works through the driver trait, with no CLI changes. | W3 | Two stacks from `examples/shopfront` run Postgres side by side, and a row written in one isn't visible in the other. A stack whose supervisor was killed, and whose source directory was deleted, is fully removed by `prune`. |
| W5 | **CLI.** Every command in [CLI for v0.1](#cli-for-v01) except rebuilding: name resolution and `$STAKO_STACK`, the wrong-order hint, owners, labels and `--force`, `--json`, `exec`, `env` quoting, `run` with signal forwarding and guaranteed removal, `logs` from disk, `ls`, `prune` with its ownership rule. | W3 | End-to-end tests for every command pass against stacks of host processes. |
| W6 | **Builds and artifacts.** Running each distinct build once before leasing, numbered artifact copies with copy-on-write and permissions kept, removing old copies, and `restart` rebuilding by default. | W5 | A build in one checkout never changes another stack's binary, even after a crash restart. A broken build leaves the running service untouched. `--no-rebuild` keeps the same copy. Two services sharing a build command run it once. |
| W7 | **Validation.** The scenarios below with `examples/shopfront`, automated as `cargo xtask scenarios`, the measurements, docs updated to match what was built, and a first release: GitHub release binaries and `cargo install --git`. | W4, W6 | Every scenario passes on Linux and macOS, and the measurements are recorded in this document. |

W1 and W2 run at the same time after W0. W4 and W5 run at the same time after W3. W4 only adds a driver behind the shared trait, so the two don't touch the same files.

## Proving it works

v0.1 is done when these scenarios work on both Linux and macOS with `examples/shopfront`. `cargo xtask scenarios` runs all seven against it with the real binary and Docker, in a temporary `STAKO_HOME`; CI runs it on Linux, and on macOS it is run by hand. It needs Docker but none of the usual ports: scenario 1's default stack runs from a copy of the example that declares 14000, 15432 and 16379 instead of 4000, 5432 and 6379. A real multi-service project follows after v0.1.

1. **Two agents and a person.** A person runs the default stack. Two agents, each with its own `STAKO_OWNER`, start their own stacks and run tests and requests against them. No stack sees another's data, ports, logs or binaries.
2. **Comparing two checkouts.** One agent starts a stack from a base checkout and one from a changed checkout, then runs the same benchmark against both.
3. **Parallel throwaway stacks.** Four `stako run --profile test -- <tests>` at once, all passing, with nothing left behind afterwards.
4. **Crash and cleanup.** Kill a supervisor with `SIGKILL`. `stako ls` shows the stack as crashed, and `stako prune` removes its processes, containers and volumes.
5. **Protection.** One owner's `down` on another owner's stack fails without `--force`, the error says whose stack it is and why it exists, and `prune` leaves other owners' stacks alone.
6. **Rebuilds.** Change code in one checkout and `restart` a service there. That stack runs the new code, and other stacks keep the old binary. A broken build leaves the running service untouched.
7. **Agents capturing output.** `out=$(stako up --json)` returns as soon as the stack is ready, and the JSON has everything needed to use it.

We record:
- the time from `up` to ready, for the full stack and for a test profile
- memory per stack
- how many stacks fit comfortably on a typical developer machine on each platform, which waits for the real project after v0.1

### Measurements

`examples/shopfront` (Postgres, Redis, a migration, an API and a worker, debug builds already built), from `cargo xtask scenarios`, with the official `postgres:16` and `redis:7` images. Linux is CI's `ubuntu-latest` runner. macOS is an M3 Pro (11 cores, 18 GiB) with Docker Desktop 29.9 and an 8 GiB VM, run on 2026-12-17 alongside another project's Compose stack.

| | Linux x86_64 (CI) | macOS |
|---|---|---|
| Full stack, `up` to ready, first stack of the run | 4.8 s | 2.6 s |
| `test` profile (Postgres, Redis, migration), `up` to ready | 1.3 s | 1.5 s |
| Four parallel `stako run --profile test -- cargo test` | 5.4 s | 6.0 s |
| `out=$(stako up --json)` returned | 2.1 s | 2.3 s |
| Memory per stack: processes, containers | 113 MiB: 82 MiB, 32 MiB | 121 MiB: 83 MiB, 38 MiB |

The first stack of a run includes creating the Postgres volume and initialising the database; later stacks of the same images start faster. Linux is [CI run 50180303681](https://github.com/modiimedia/stako/actions/runs/50180303681). Before copied checkouts got their own `target`, scenario 7 also rebuilt the example and took 6.1 s on Linux. Memory counts the supervisor and each service's leader process (two attached `docker compose up` clients, the API and the worker), plus `docker stats` for the containers; children of a leader aren't counted. How many stacks fit on a machine waits for a real project.

## Risks and open questions

| Risk or question | Plan |
|---|---|
| Docker Desktop runs every container in one VM with a fixed memory limit, which may cap stacks per Mac well below the machine's RAM. | Measure it with the real project. Document the setting. Try lighter backends such as OrbStack or Colima. |
| A program can take a leased port after the lease, even with the checks above. | Report which port and which process. `up` again leases a different block. Watch for repeat offenders in real use and add them to the built-in exclusions. |
| Many stacks of one checkout building at once wait on its build lock (for example cargo's). | Accept it for v0.1: it costs time, not correctness. Checkouts that share a build directory are a correctness risk; see the next rows. |
| Browsers share cookies across ports on `localhost`, so logging in to one stack can log you out of another. | Out of scope for v0.1. Per-stack hostnames are the planned fix. |
| On macOS, `localhost` can resolve to `::1` first and stall clients of IPv4-only services. | Use `127.0.0.1` in examples and docs. |
| Compose's flags and output differ between Docker Compose, Podman Compose and nerdctl. | v0.1 tests only Docker Compose. Others are best effort. |
| Docker's default address pool allows about 31 networks, and each stack's Compose project takes one. | Document it. If the real project hits it, add a check to `validate` or a `doctor` command. |
| Two checkouts sharing one build directory, such as a Cargo `target` through a shared `CARGO_TARGET_DIR`: Cargo gives a workspace crate the same build hash wherever it is, and decides freshness by modification times, so one checkout's build can be taken as the other's. Two `up`s at once can also each copy what the other just built, between the build and the copy. On macOS, copies made with `std::fs::copy` or `cp -c` keep their modification times, which makes the first case likelier. | stako can't see what a build tool shares. Documented in `manifest.md` and the README: give each checkout its own build directory. The scenarios give copied checkouts fresh modification times and their own `target`, shared between the copies, and edit a checkout only after the other's stack is up. |
| In a container whose first process doesn't reap orphans, services of a crashed stack stay zombies after `SIGTERM`, so cleanup waits out the stop timeout, sends `SIGKILL`, and reports them as killed rather than stopped. | They are still removed. After v0.1, treat a process group as stopped when no live process is left in it (scanning `/proc` on Linux, `proc_listpgrppids` on macOS), not merely when its leader is a zombie: a zombie leader's group can still hold live children, which still need `SIGKILL`. Scenario 4 checks services with `kill -0`, which succeeds on zombies, so it fails in such containers too. |

## After v0.1

Candidates, ordered by how much they'll matter once v0.1 is in use. We'll reorder them based on what real use shows.

1. Run the scenarios with a real multi-service project, and record its measurements, including how many stacks fit on a machine.
2. A lint for hard-coded ports, to catch addresses that bypass the manifest.
3. Stopping stacks automatically when their owner is gone or idle too long.
4. Data snapshots, so new stacks skip slow migrations.
5. `adopt`, to hand a stack to a new owner.
6. A `wait` command, and ongoing health monitoring.
7. Warm pools for instant throwaway stacks.
8. Per-stack hostnames, for browser cookies.
9. Memory reporting per stack.
10. Imports and exports between manifests.
11. A Kubernetes driver.
12. JSON Schema for editors, printed by `stako schema`. Plan: convert the manifest's arri type definition, then add the shorthand alternatives that type definitions can't express. The conversion would port arri's TypeScript `schemaToJsonSchema` (behind `arri export json-schema`) with the same mapping: `$defs` and `$ref`, `additionalProperties: false` for strict objects, `oneOf` with `const` tags for the `union` form in all three taggings and for the deprecated `discriminator` form, nullable handling, metadata. It would leave out the `$id` the TypeScript version sets on each union, because under Draft 2020-12 that makes `$ref`s inside the union resolve against the wrong base. A test would compare its output with `arri export json-schema` and check that every `$ref` resolves. The port is generic and could move into the arri crate.

## Decision log

| Date | Decision | Why |
|---|---|---|
| 2026-12-16 | Rust | Contributors already know it; single binary for both platforms. |
| 2026-12-16 | arri instead of serde and schemars | The project is also a first user of arri. |
| 2026-12-16 | JSON Schema and `stako schema` wait until after v0.1 | Error messages from `stako validate` are what agents use; editor support can follow. |
| 2026-12-16 | `stako.yaml` is read with saphyr 0.4 under the YAML 1.2 core schema, and text fields keep a scalar's text as written | `run: yes` and `MODE: 0755` mean what they say; saphyr keeps line numbers for every node. |
| 2026-12-16 | stako runs its own supervisor instead of wrapping another process manager | Knowing exactly which processes belong to a stack is what makes status, cleanup and pinning reliable. |
| 2026-12-16 | Stacks get different ports on the host, not separate network namespaces | Network namespaces don't exist on macOS, and both platforms must behave the same. |
| 2026-12-16 | Ports are leased from a machine-wide pool, not derived from a hash | Hashing collides; leasing never does. |
| 2026-12-16 | Addresses reach programs only through environment variables declared in the manifest, with no automatic port variables | Every variable a stack uses can be found in the manifest. |
| 2026-12-16 | Stacks aren't tied to git worktrees | How a stack's source got there is the caller's business. |
| 2026-12-16 | `restart` rebuilds by default; `--no-rebuild` opts out; crash restarts never rebuild | Restarting without new code is a silent failure; a slow or failed build is a visible one. |
| 2026-12-16 | `purpose` is a built-in label | One mechanism for all stack metadata. Revisit after v0.1. |
| 2026-12-16 | `stako run` always removes its stack (`--keep` to keep it on failure) | Throwaway is the point of `run`; an extra flag would be forgotten. |
| 2026-12-16 | "stack" is the only term for one running copy | Mixing "stack" and "instance" confused earlier drafts. |
| 2026-12-16 | Design changes and core pull requests get a second review from a different model family | Reviewers from one model family share blind spots. |
| 2026-12-16 | The registry is locked through a separate `registry.lock` | Locking a file that is then renamed over lets two processes hold "the" lock at once. (Gemini review) |
| 2026-12-16 | A stack is alive exactly when its `supervisor.lock` is held; read-only commands never change the registry | Process IDs get reused; locks are released by the OS when the holder dies. (Gemini review) |
| 2026-12-16 | Templates use `{{ … }}`, not `{ … }` | Single braces collided with JSON and GraphQL bodies, including our own example. (Gemini review) |
| 2026-12-16 | No `stako.lock`; ports inside a block follow sorted service and port names | A generated, committed file dirties every checkout an agent starts a stack from, and causes merge conflicts. Nothing should depend on a stack's port numbers anyway. (Gemini review) |
| 2026-12-16 | Builds run before ports are leased | Builds don't need ports, and an interrupted build then leaks nothing. (Gemini review) |
| 2026-12-16 | Artifacts are copied to numbered paths, never overwritten | Overwriting a running executable fails on Linux and can get processes killed on macOS. (Gemini review) |
| 2026-12-16 | Health checks only decide readiness in v0.1; `wait` is deferred | Ongoing checks took no action in v0.1, and `up`, `start` and `restart` already wait. (Gemini review) |
| 2026-12-16 | `stako ls` shows every stack on the machine; `prune` only touches your own unless told otherwise | Agents working across several projects shouldn't miss stacks, or delete other people's. (Gemini review) |
| 2026-12-16 | `--default-ports` conflicts are checked across every stack on the machine | Two manifests can declare the same port. (Gemini review) |
| 2026-12-16 | No source comments, enforced by `cargo xtask comments` in CI | Comments drift and nothing checks them; names, types, tests and docs do. The checker is written in Rust so the project needs only the Rust toolchain. |
| 2026-12-16 | Blocks avoid the OS's ephemeral range as configured, well-known dev ports and user exclusions; a stack never moves to new ports once started | The OS and other programs take ports stako can't predict. Moving a running stack would leave services with stale addresses. |
| 2026-12-16 | `supervisor.lock` is a `flock` lock handed to the supervisor by descriptor inheritance, and kept out of services | Locks on the open file survive `exec` and are released only when every copy closes, so `up` can hand over without a gap, and a service must never hold a copy. (W2) |
| 2026-12-16 | `registry.json` and `processes.json` carry a format `version` | A newer stako may change them; an older one should refuse rather than misread. (W2) |
| 2026-12-16 | A stack's directory and `supervisor.lock` are created before its registry entry is written | The registry then never lists a stack with no directory; a crash in between leaves only an unlisted directory. (W2 review) |
| 2026-12-16 | Process records on macOS use `kern.bootsessionuuid` as the boot ID | `kern.boottime` shifts when the clock is adjusted, which would make cleanup skip live processes. (W2 review) |
| 2026-12-16 | The supervisor reads its stack from `resolved.json`, written by `up`, and gets `supervisor.lock` and the startup pipe as fds 3 and 4 | The resolved stack is too big for arguments, and fixed descriptor numbers need no extra arguments or environment variables that services would inherit. (W3) |
| 2026-12-16 | Health checks run again after a crash restart, and the stack shows `degraded` until they pass | A restarted process isn't ready just because the previous one was; the manifest already said a `log` match resets on restart. (W3) |
| 2026-12-16 | A failed service doesn't stop the supervisor or unrelated services | `up` fails straight away and the stack stays for inspection, as the lifecycle says; stopping more would hide what happened. (W3) |
| 2026-12-16 | Drivers describe commands (`prepare`, `launch`, `stop`) and the supervisor core runs them | Compose services run attached, so they need the same process groups, records, logs, health checks and restarts as run services; only their commands differ. (W3) |
| 2026-12-16 | Compose commands pass `-p stako-<id> -f <file>…` explicitly and run in the first Compose file's directory | The project then can't be changed by an inherited `COMPOSE_*` variable or a `.env` file, and works with Compose implementations that ignore `COMPOSE_FILE`. The resolved stack doesn't record the manifest directory, and Compose resolves relative paths against the first file's directory anyway. (W4) |
| 2026-12-16 | Removing a Compose project runs `down -v --remove-orphans` by project name only, from `/`, without inherited `COMPOSE_*` variables, even when the Compose files still exist | Compose finds everything by its project label. With `-f`, or with a `.env` or `COMPOSE_FILE` that names the file, Compose interpolates it, and `${VAR:?}` fails without the stack's environment, which the registry entry doesn't hold. (W4) |
| 2026-12-16 | `remove_compose_project` refuses an entry with an invalid id, a project that isn't `stako-<id>` (empty included) or an empty command, and treats an entry with neither `compose_command` nor `compose_files` as having no Compose project | `down -v` deletes data, so a damaged entry must not reach another project or silently skip one; every stack entry has a `compose_project`, so the other fields tell whether it uses Compose. (W4 review) |
| 2026-12-16 | Every Compose command runs with the stack's `client_env`, and a `compose:` service can't set `env` | One environment for every Compose command means one interpolation of the Compose file, so `up` never recreates a container that `up --no-start` made, or one that is running. Compose services take their variables from the top-level `env`. (W4 review; replaces per-service environments for `up` and `stop`) |
| 2026-12-16 | Compose services are created with `up --no-start --no-deps <svc…>`, not `create` | `create` follows `depends_on` and creates services a profile left out. (W4 review) |
| 2026-12-16 | In a stack that uses Compose, every process the supervisor starts drops inherited `COMPOSE_*` variables before the stack's environment is applied | Variables such as `COMPOSE_PROFILES`, `COMPOSE_ENV_FILES` and `COMPOSE_PATH_SEPARATOR` from the user's shell change what Compose does, including `docker compose exec` in health checks and tasks. `exec` and `run` should do the same. (W4 review) |
| 2026-12-16 | A stop command's output goes to the service's log, and its failure, or the service still running two seconds after it succeeds, leads to `SIGTERM` on the service's group | A `compose stop` that fails (a broken Compose file) or that runs before `up` started the container used to leave the container running and wait out the whole timeout. `SIGTERM` makes the attached `up` stop the container. (W4 review) |
| 2026-12-16 | `compose.command` must accept Docker Compose v2's commands and flags, including `down` by project name without `-f` | v0.1 is tested only with Docker Compose; other implementations work only as far as they accept the same. (W4 review) |
| 2026-12-16 | One set of exit codes for every command: 1 failure, 2 usage, 3 no such stack, 4 another owner's stack; `run` and `exec` keep 125–127 for stako's own failures and the command's, as `env` and container runners do | Agents branch on exit codes; `run` must pass its command's codes through, so stako's own failures there need codes commands rarely use. (W5) |
| 2026-12-16 | `run` keeps its command in its own process group and forwards only `SIGTERM` | Group signals (Ctrl-C, hangup, `kill -INT -<pgid>`) already reach the command, and forwarding them again would make programs that treat a second interrupt as "force quit" skip their cleanup. Telling a group signal from one sent to `run` alone isn't possible: the sender's pid in `siginfo` is 0 when it comes from another PID namespace, and is set for group signals too. `SIGTERM` is the signal sent to one process. (W5 review; replaces "forward only signals sent by a process") |
| 2026-12-16 | A stack's name can't equal another stack's id, and lookups try the id first | `stako <id> down` must never reach a different stack whose name happens to look like that id. (W5 review) |
| 2026-12-16 | Teardown only signals a supervisor whose process ID still has the start time it had when stako found it, and sends `SIGTERM` before `SIGKILL` | A supervisor that exited between the check and the signal can have its process ID reused. A supervisor that speaks another protocol version, or never listened on its socket, gets `SIGTERM` and then the crashed-stack cleanup. (W5 review) |
| 2026-12-16 | `up --json` prints its object even when the stack fails to start, with a `failure` field | An agent capturing stdout gets the stack's name and the failed service's log in one place, and can still inspect or remove the stack. (W5) |
| 2026-12-16 | A stack whose Compose project or leftover processes couldn't be removed is kept in the registry | Volumes hold data and processes hold ports; a later `down` or `prune` retries instead of forgetting them. (W5, W4) |
| 2026-12-16 | `restart` carries the updated resolved services to the supervisor, which validates them all, then, holding the services' locks, stops them, writes `resolved.json`, swaps them in and starts them; the protocol version is now 2 | The supervisor stays the only writer of `resolved.json` after `up`, so two CLIs can't race on it, and an update is applied whole or not at all. Stopping before the swap means a process is always stopped with the definition it was started with, and holding the locks means no `start` or crash restart can slip in between. Crash restarts read the swapped definition, so they use the new copy without rebuilding. Rewriting `resolved.json` from the CLI and sending a reload would need a lock shared with the supervisor; a supervisor of protocol 1 would silently ignore a new field, so the version changes and older stacks get the usual "restart the stack" message. The request line limit grows from 64 KiB to 1 MiB, because a restart now carries whole services. (W6) |
| 2026-12-16 | After a restart, each restarted service keeps its current copy and the one before it; other copies are deleted, and all of them go with the stack | The process that ran the previous copy has been stopped by then, but something it started could outlive its process group. Keeping one older copy costs disk space, never a running binary. Restarts of a stack take `artifacts.lock`, so no other restart's new copy can be deleted before it is used. (W6) |
| 2026-12-16 | Artifacts can be directories, copied file by file with copy-on-write; `artifact` can't be the manifest's directory or one that contains it | Built frontends are directories. Copying the source tree, or a tree that holds the state directory, would never end well. Copied directories get owner read, write and search on top of their own permissions, so a read-only directory can't make a stack unremovable. (W6) |
| 2026-12-16 | `up`, `run` and `restart` only build the services they start or restart | A profile that leaves out services shouldn't pay for their builds; a shared build still runs once. (W6) |
| 2026-12-16 | `artifact` must be relative; it may point outside the manifest's directory | `manifest.md` already said "relative to the manifest", and an absolute path would tie the manifest to one machine. Paths outside the directory stay allowed because a workspace's shared `target` directory (as in the example, `../../target/debug/...`) sits above the manifest. (W6 review) |
| 2026-12-16 | Copied artifacts lose setuid, setgid and sticky bits | A copy in a stack directory should never gain privileges its owner didn't build into the stack; the remaining permission bits are kept. (W6 review) |
| 2026-12-16 | A shared build started for some services only copies those services' artifacts | A service that isn't starting or restarting has no use for a new copy, and leaving it out keeps a restart of one service from touching another's copies. (W6 review) |
| 2026-12-17 | v0.1 is validated with `examples/shopfront` alone; a real project comes after the first release | The example exercises every part of the core loop, and a release gets stako into real use sooner, which is what will show what to change. |
| 2026-12-17 | The scenarios are a program, `cargo xtask scenarios`, run in CI on Linux, not a checklist run by hand | They need to pass again on every change, on both platforms, and the measurements come out of the same run. macOS runs them by hand until a runner with Docker is set up. |
| 2026-12-17 | The shopfront API queues each new item in Redis, and the worker marks it in Postgres with its stack's name | The isolation scenarios then catch a stack reaching another's database, Redis or worker, which ports alone wouldn't show. |
| 2026-12-17 | Releases come from `v*` tags: static Linux (musl) and macOS binaries for x86_64 and arm64, attached to a draft GitHub release; `cargo install --git … stako-cli` builds from source | A draft lets a person read it before publishing. The crate is `stako-cli` with a `stako` binary, as `sqlx-cli` does. Publishing to crates.io needs the four crates published in order and can't be undone, so it waits for a decision. |
| 2026-12-17 | Scenario 1's default stack runs from a copy of the example that declares 14000, 15432 and 16379 | The scenarios then run on a machine where another project's Postgres or Redis holds 5432 or 6379, as on the first macOS run, and still check that `--default-ports` uses exactly the declared ports. |
| 2026-12-17 | The scenarios give copied checkouts fresh modification times and their own `target` directory, shared between the copies; every build the harness starts gets `CARGO_TARGET_DIR` set to its checkout's `target` | On macOS `std::fs::copy` keeps modification times, so Cargo took a fresh copy as already built and scenario 6 started its first stack on the binary scenario 2 had built; on Linux copies are always newer, so CI couldn't see it. Building the copies into the repository's `target` also left it holding builds of other source. Setting `CARGO_TARGET_DIR` explicitly makes the run independent of the caller's own setting. (macOS run, Gemini review) |
| 2026-12-17 | The scenarios check that `down` and `prune` remove each stack's Compose network as well as its containers and volumes | Docker's default address pool allows about 31 networks, so a leaked one is a real cost. (Gemini review) |
| 2026-12-17 | The release workflow can also be started by hand, which builds and checks all four targets without making a release; native binaries must run `--version`, and Linux binaries must be static | The first release shouldn't be the first time the musl and cross-compiled builds run. (Gemini review) |
| 2026-12-17 | The README installs with `--tag v0.1.0` and says how to clear macOS's quarantine flag from a browser download | Without a tag, `cargo install --git` builds whatever `master` holds. The macOS binaries aren't signed or notarized in v0.1. (Gemini review) |
| 2026-12-17 | CI jobs time out after 30 minutes | Run 35 on `master` hung for 47 minutes until GitHub lost its runner; the same commit's checks take under 2 minutes. |

## Status

| Workstream | State | Pull request |
|---|---|---|
| W0 Scaffolding | done | [#1](https://github.com/modiimedia/stako/pull/1) |
| W1 Manifest | done | [#3](https://github.com/modiimedia/stako/pull/3) |
| W2 State and ports | done | [#2](https://github.com/modiimedia/stako/pull/2) |
| W3 Supervisor | done | [#4](https://github.com/modiimedia/stako/pull/4) |
| W4 Compose driver | done | [#5](https://github.com/modiimedia/stako/pull/5) |
| W5 CLI | done | [#6](https://github.com/modiimedia/stako/pull/6) |
| W6 Builds and artifacts | done | [#7](https://github.com/modiimedia/stako/pull/7) |
| W7 Validation | merged: every scenario passes on Linux and macOS; tagging `v0.1.0` is what remains | [#8](https://github.com/modiimedia/stako/pull/8) |

**Reviews:** the first draft of this document had a second-opinion review from Gemini on 2026-12-16. Every one of its 24 findings led to a change, some in a different form than suggested. The decision log marks the larger ones.

W7's changes to this document had a second-opinion review from Gemini on 2026-12-17, with seven findings. These led to changes: macOS had never run the scenarios (they now pass there), copied checkouts dirtied the shared `target` and skewed scenario 7, the planned fix for zombie leaders would have skipped live children, Docker networks weren't checked, the release workflow had never built its targets, and the install instructions had gaps. These were kept as they were: validating with `examples/shopfront` alone, a decision taken on purpose; the name of a future crates.io package, which waits for the crates.io decision; and the CI timeout, because run 35 was a GitHub runner losing contact. Splitting the memory figure into Compose clients and application processes is left for the real project.
