# `stako-state` internals

`stako-state` owns everything stako keeps on disk outside a stack's services: state paths, the registry and its lock, port leasing, stack directories, liveness, process records and activity. It does not read manifests, run a supervisor or parse command lines; the CLI and the supervisor build on it.

Source files carry no comments, so this page is the reference for the crate's public interface. Everything listed here is re-exported from the crate root.

All functions that touch the disk return `stako_state::Result<T>`, whose error is `stako_state::Error`. Its `Display` text is written for users: it names the file, the stack or the port, and says what to do next.

The JSON files are encoded and decoded with [arri](https://github.com/modiimedia/arri) (`#[derive(Arri)]`, `arri::json`), not serde. Every type read from disk is `#[arri(strict)]`, so unknown keys are errors. Following arri's JSON format, 64-bit integers are written as strings (`"leader_start_time": "8812345"`). The JSON is compact, one line plus a trailing newline.

Every function that builds a path from a stack id checks the id first (8 characters from `a-z0-9`) and fails with `Error::InvalidStackId`, so a bad id can never point outside `<root>/stacks/`.

## Paths

`Paths` resolves every location stako uses.

| Function | Purpose |
|---|---|
| `Paths::from_env()` | The normal entry point. Root is `$STAKO_HOME`, or `~/.local/state/stako`. |
| `Paths::for_root(root)` | As if `STAKO_HOME=root`. Tests use it with a temporary directory. |
| `Paths::with_socket_dir(root, dir)` | Both locations given explicitly. |
| `root()`, `registry_path()`, `registry_lock_path()`, `stacks_dir()` | `<root>`, `<root>/registry.json`, `<root>/registry.lock`, `<root>/stacks`. |
| `stack_dir(id)`, `supervisor_lock_path(id)`, `processes_path(id)`, `activity_path(id)`, `artifacts_dir(id)`, `artifacts_lock_path(id)` | `<root>/stacks/<id>/` and the files in it. They return `Result<PathBuf>` because they validate `id`. |
| `socket_dir()` | Where supervisor sockets live (see below). Not created. |
| `ensure_socket_dir()` | Creates the socket directory with mode `0700` if needed, then checks it is safe. Call it before binding a socket. |
| `socket_path(id)` | `<socket dir>/<id>.sock`. Fails with `Error::SocketPathTooLong` if the path is 104 bytes or more (`MAX_SOCKET_PATH_BYTES` is 103, leaving room for the NUL). |
| `ensure_root()` | Creates `<root>` and `<root>/stacks` with mode `0700`. Called by every function that writes. |

The socket directory is:

| Platform | `STAKO_HOME` unset | `STAKO_HOME` set |
|---|---|---|
| Linux, `$XDG_RUNTIME_DIR` set (absolute) | `$XDG_RUNTIME_DIR/stako` | `$XDG_RUNTIME_DIR/stako-<hash>` |
| Linux without it, and macOS | `/tmp/stako-<uid>` | `/tmp/stako-<uid>-<hash>` |

`<hash>` is 8 hex digits derived (FNV-1a) from the absolute `STAKO_HOME`, so separate test setups never share sockets.

`ensure_private_dir(path)` and `check_private_dir(path)` are the safety checks on their own: a directory is refused if it is a symlink, not a directory, not owned by the effective user, or has any group or other permission bits. Trailing slashes are removed first, because `lstat("link/")` follows the link.

## Machine config

`MachineConfig::load()` reads `$STAKO_CONFIG`, or `~/.config/stako/config.toml`. A missing file gives the defaults. `MachineConfig::load_from(path)` and `MachineConfig::parse(text)` do the same for an explicit file or string.

```toml
[ports]
pool = "20000-32767"
exclude = [24800, "28000-28010", "9000"]
```

- `pool` is `"A-B"`, inclusive, holding at least 100 ports. Default `DEFAULT_POOL`, 20000–32767.
- `exclude` items are a port number or a `"A"` / `"A-B"` string.
- Unknown tables and keys are errors. Errors name the file and the key.

The file is parsed into a TOML table with the `toml` crate, converted to an `arri::Value`, and decoded with `arri::from_value` into strict types.

`PortRange` is an inclusive range that always satisfies `1 <= start <= end`: its fields are private, and `new` and `single` (both `const`) return `None` otherwise. It has `start()`, `end()`, `size`, `contains`, `overlaps`, `intersection`, `Display` (`"A-B"`, or `"A"` for one port) and `FromStr`.

## Registry

`registry.json`:

```json
{
  "version": 1,
  "stacks": [
    {
      "id": "k3v9x0qa",
      "name": "shopfront-7f2c",
      "manifest_name": "shopfront",
      "manifest_path": "/work/shop/stako.yaml",
      "source_dir": "/work/shop",
      "profile": "test",
      "ports": [
        { "service": "api", "name": "http", "port": 20000 },
        { "service": "postgres", "name": "port", "port": 20001 }
      ],
      "default_ports": false,
      "compose_project": "stako-k3v9x0qa",
      "compose_files": ["/work/shop/docker-compose.yml"],
      "compose_command": ["docker", "compose"],
      "owner": "agent-1",
      "labels": { "purpose": "test the checkout flow" },
      "created_at": "2026-12-16T12:00:00Z"
    }
  ]
}
```

`StackEntry` and `LeasedPort` are the arri types for an entry and a port. Paths are stored as `String`: `create_stack` takes `PathBuf`s and fails with `Error::NonUtf8Path` for a path that isn't UTF-8, so nothing is recorded that can't be written back. `profile` and `compose_command` are left out of the JSON when there is none. `created_at` is RFC 3339 UTC; `StackEntry::created_at_time()` parses it. `StackEntry::port(service, name)` looks up one port. `StackEntry::compose_project_for(id)` is `stako-<id>`.

Loading reads the file as an `arri::Value` first and checks `version` before decoding anything else, so a file from a newer stako is refused with `Error::UnsupportedVersion` even if its other fields changed. Unparsable JSON, a missing `version`, unknown keys and invalid stack ids give `Error::Corrupt`. `processes.json` is read the same way.

| Function | Purpose |
|---|---|
| `Registry::load(paths)` | Read-only snapshot. Takes a **shared** lock on `registry.lock` while reading, so it never sees a half-written file and never blocks other readers. If `registry.lock` doesn't exist, reads `registry.json` without a lock (an empty registry if that is missing too) and creates nothing. |
| `Registry::lock(paths)` | Takes the **exclusive** lock (blocking) and returns a `RegistryGuard` holding the current contents. |
| `RegistryGuard::registry()`, `registry_mut()` | The contents, to read or change. |
| `RegistryGuard::save()` | Writes the contents: a new temporary file in the same directory, `fsync`, rename over `registry.json`, `fsync` the directory. A directory `fsync` failing with `EINVAL`, `EROFS` or `ENOSYS` (file systems that don't support it) is ignored; other errors are returned. The lock is released when the guard is dropped. |
| `Registry::by_id`, `by_name`, `holder_of(port)`, `held_ports()` | Lookups. |

`registry.lock` is never replaced or deleted. Locks are `flock(2)` locks taken through `std::fs::File::lock`.

Most callers never use `Registry::lock` directly: `create_stack` and `remove_stack` below do the whole change under one lock.

## Names and ids

| Item | Purpose |
|---|---|
| `generate_stack_id()`, `is_valid_stack_id(id)`, `STACK_ID_LEN` | 8 random characters from `a-z0-9`. |
| `validate_name(name)` | Lowercase letters, digits and `-`, starting with a letter, at most `MAX_NAME_LEN` (63), and not in `RESERVED_NAMES`. Fails with `Error::InvalidName` and a reason. |
| `RESERVED_NAMES` | `up`, `run`, `ls`, `prune`, `validate`, `schema`, `help`, `status`, `exec`, `env`, `logs`, `restart`, `stop`, `start`, `down`, `__supervise`. Keep it in step with the CLI's commands. |
| `generate_name(manifest_name)` | `<prefix>-<4 random characters>`. `default_name_prefix` lowercases the manifest name, replaces other characters with `-`, drops anything before the first letter, and trims it so the whole name fits in 63 characters; it falls back to `stack`. |
| `check_name_available(paths, name)` | Validates a name and checks the registry (read-only) for a stack using it. For `up`'s first step, before builds run. `create_stack` checks again under the lock. |

A name in use, including by a crashed stack, fails with `Error::NameTaken { name, holder_id }`, and so does a name equal to another stack's id. A generated id is never another stack's name either, so `stako <word>` can't match one stack by name and another by id.

## Ports

```rust
pub struct PortRequest { pub service: String, pub name: String, pub default: u16 }
pub struct PortPlan { pub pool: PortRange, pub exclusions: Vec<PortRange>, pub ephemeral: Option<PortRange> }
```

The caller passes requests in block order: sorted by service name, then port name (the manifest crate decides the order; this crate keeps it).

| Function | Purpose |
|---|---|
| `PortPlan::for_machine(&config)` | Pool and exclusions from the config, plus `BUILTIN_EXCLUSIONS` (27017–27019, 27036–27037), plus the OS ephemeral range read now. |
| `PortPlan::new(pool, exclude, ephemeral)` | The same with explicit values; built-in exclusions are always added. |
| `PortPlan::ephemeral_overlap()` | The part of the pool inside the ephemeral range, if any. `ls` and `validate` use it to warn. |
| `PortPlan::blocks()`, `block_is_eligible(block)` | Blocks of `BLOCK_SIZE` (100) that fit entirely in the pool, starting at its first port; whether a block avoids the ephemeral range and every exclusion. |
| `os_ephemeral_range()` | Linux `/proc/sys/net/ipv4/ip_local_port_range`, macOS `net.inet.ip.portrange.first`/`.last`. If it can't be read, the platform default (32768–60999, 49152–65535). |
| `lease_ports(&registry, &plan, &requests, default_ports)` | The leasing rule on its own, with no locking: returns one `LeasedPort` per request, in order. Use it through `create_stack`. |
| `find_free_block(&registry, &plan)` | The lowest eligible block with no port held by any stack and every port free. |
| `probe_port(port, ReuseAddress)` | Binds and listens on `127.0.0.1`, `::1`, `0.0.0.0` and `::` in turn, with raw close-on-exec sockets. Returns `PortProbe::Free`, `Busy` or `PermissionDenied` (`EACCES`/`EPERM`, for example a port below 1024 without root). Port 0 is always `Busy`. An IPv6 bind that fails because IPv6 is unavailable counts as free. |
| `port_is_free(port)`, `range_is_free(range)` | `probe_port` with `ReuseAddress::Off`, as used for blocks. |
| `find_port_holder(port)` | Best effort: `ss -ltnpH 'sport = :<port>'` on Linux, `lsof +c 0 -nP -iTCP:<port> -sTCP:LISTEN -Fpc` on macOS (falling back to `/usr/sbin/lsof` only if `lsof` isn't on `PATH`). Returns `PortHolder::Process { pid, command }` or `PortHolder::Unknown`. |
| `holder_tool_available()` | Whether `ss` (Linux) or `lsof` (macOS) can be run. |

Block probes don't set `SO_REUSEADDR`. With it, BSD lets a wildcard bind succeed next to a listener on one specific address, which would hide that listener on macOS. Without it, a port with connections still in `TIME_WAIT` also looks busy, which only costs a block. Default-port probes do set `SO_REUSEADDR`, so restarting the default stack right after stopping it isn't refused because of `TIME_WAIT`.

With `default_ports = false`, request *i* gets `block.start + i`. With no requests, nothing is leased. Errors:

- `Error::InvalidPortRequest`: more than 100 requests, a `(service, name)` twice, or with default ports, a default of 0 or the same default twice.
- `Error::NoFreeBlock(NoFreeBlock { pool, ephemeral_overlap })`: the message suggests `prune`, and moving the pool if it overlaps the ephemeral range.
- `Error::DefaultPortsTaken(DefaultPortsTaken { taken })`, with default ports: every taken port, as `TakenPort { service, name, port, holder }`. The holder is `PortHolder::Stack { id, name }` when a stako stack holds it, `PortHolder::PermissionDenied` when this user may not bind it, otherwise what `find_port_holder` found. `PortHolder::hint(port)` gives a known fix, today the macOS AirPlay Receiver (`ControlCenter` on 5000 or 7000). The message lists each port, its holder and any hint.

Default ports are only checked against the registry and the bind probe, not against the pool, the ephemeral range or exclusions.

The probe is conservative. A process forked by another thread holds copies of every open descriptor, close-on-exec ones included, until it calls `exec`. If that happens while a probe socket is open, the next bind of that port can fail and the block is skipped. That costs a block, never a collision. The same window applies to `supervisor.lock`: a fork elsewhere in the process can hold a copy for a moment, so a check right after the holder exits may still see the stack alive briefly.

## Creating and removing stacks

```rust
pub struct NewStack {
    pub name: Option<String>,
    pub manifest_name: String,
    pub manifest_path: PathBuf,
    pub source_dir: PathBuf,
    pub profile: Option<String>,
    pub port_requests: Vec<PortRequest>,
    pub default_ports: bool,
    pub compose_files: Vec<PathBuf>,
    pub compose_command: Option<Vec<String>>,
    pub owner: String,
    pub labels: BTreeMap<String, String>,
}
pub struct CreatedStack { pub entry: StackEntry, pub lock: SupervisorLock }
```

`create_stack(&paths, &plan, new)` holds the registry lock while it:

1. validates the name and checks it is free, or generates one;
2. leases ports;
3. picks an unused id, creates `<root>/stacks/<id>/` (mode `0700`) and takes `supervisor.lock`;
4. writes the entry.

If step 3 or 4 fails, the directory is removed and the original error is returned; the registry is never left with an entry for a stack that has no directory. If the process dies between steps 3 and 4, an orphaned directory is left behind, with no entry and no lock holder. The returned `SupervisorLock` keeps the stack alive; dropping it (with no other copy of the descriptor) makes the stack crashed.

`remove_stack(&paths, id)` holds the registry lock, deletes the stack directory, then the entry, and returns the removed entry. It fails with `Error::StackNotFound` if there is no such entry. It does not check liveness: stop the supervisor, or take its lock with `try_lock_supervisor`, first. If removal is interrupted after the directory is gone, the entry remains and the stack shows as crashed, so `prune` finishes the job.

## Pinned artifacts

Each stack's copies of its build outputs live in `<stack dir>/artifacts/` (created with `ensure_private_dir`, mode `0700`), as `<service>.<n>`, numbered from 1.

| Item | Purpose |
|---|---|
| `pin_artifact(&paths, id, service, source)` | Copies `source` (a file or a directory; a symbolic link is followed) to the next number, one more than the highest existing copy of that service. Never overwrites: the destination is created exclusively, and only if that top-level destination exists (a concurrent copy) is the next number tried; a collision inside a directory copy is an error. Numbers use `checked_add`. A directory that contains the stack's `artifacts` directory or the state root (after resolving symbolic links) is refused with `Error::ArtifactContainsState`. Returns `PinnedArtifact { service, number, path, method }`. A missing source gives `Error::ArtifactMissing`, something that is neither file nor directory `Error::ArtifactNotCopyable`, and a stack directory that doesn't exist `Error::StackNotFound`. A copy that fails halfway is removed. |
| `pin_artifact_with(…, CloneMode)` | The same with `CloneMode::Auto` (copy-on-write where possible, the default) or `CloneMode::Never` (always an ordinary copy; for tests). |
| `copy_artifact(source, destination, CloneMode) -> io::Result<CopyMethod>` | The copy on its own. `CopyMethod::Cloned` when every file was cloned, otherwise `Copied`. |
| `remove_artifact_copy(path)` | Deletes one copy, file or directory, first giving every directory in it owner write and search. |
| `artifact_copies(&paths, id, service)` | The service's copies as `ArtifactCopy { number, path }`, sorted by number. Names that aren't `<service>.<digits>` are ignored, so `api` never sees `api-v2.1`. |
| `remove_old_copies(&paths, id, service, current)` | Deletes every copy of the service except `current` and the highest-numbered copy below it, and returns what it deleted. If `current` isn't one of the copies, it deletes nothing. |
| `lock_artifacts(&paths, id) -> ArtifactsLock` | A blocking exclusive `flock` on `<stack dir>/artifacts.lock`, held until the guard drops. `restart` holds it while it builds, copies, restarts and cleans up. Fails with `Error::StackNotFound` if the stack directory is gone (it never recreates it), including when it was removed while the caller waited: after the lock is taken, the lock file must still be the one at the path. |

Files are copied with copy-on-write first: `clonefile(2)` on macOS (which also copies the mode), the `FICLONE` ioctl into a new file on Linux. Any failure other than "already exists" falls back to an ordinary copy (`io::copy` into the new file). Either way the copy then gets the source's permission bits without setuid, setgid and sticky (`mode & 0o777`), so executables stay executable; if that fails the copy is removed. Directories are walked iteratively, with an explicit stack, so depth costs no recursion or open descriptors: regular files as above, symbolic links recreated with the same target, subdirectories created with mode `0700` while they are filled and then given their source mode plus `0700`, so every copy can be deleted by its owner. Other file types fail the copy, and a failed directory copy is removed whole. A directory copy is `Cloned` only if it holds at least one file and every file was cloned.

## Liveness and the supervisor lock

A stack is crashed exactly when its `supervisor.lock` can be locked.

| Item | Purpose |
|---|---|
| `liveness(&paths, id)` | `Liveness::Alive` or `Liveness::Crashed`. Opens the lock file read-only and tries a non-blocking **shared** lock on its own descriptor. It never affects the holder, and checks running at the same time never make each other see a crashed stack as alive. A missing lock file counts as crashed. Creates nothing. |
| `is_crashed(&paths, id)` | The same as a `bool`. |
| `try_lock_supervisor(&paths, id)` | `Some(SupervisorLock)` if the stack is crashed, so `prune` can hold it while cleaning up; `None` if it is alive or another process is checking it at that moment. Holds the registry lock while it runs: fails with `Error::StackNotFound` if the stack has no entry, and only recreates a missing stack directory when the entry exists. After locking, it checks that the locked file is still the one at the path (same device and inode). |
| `StackState` | `starting`, `running`, `degraded`, `stopping`, `crashed`. An arri enum, encoded in lowercase. This crate only decides `crashed`; the CLI asks the supervisor for the rest. |

### Handing the lock to the supervisor

`flock` locks belong to the open file description, which `fork` and `exec` share. The lock stays held until every descriptor for it is closed, so `up` and the supervisor can hold it together, and `up` can then exit. `SupervisorLock` never unlocks explicitly on drop; it only closes its descriptor.

| Item | Purpose |
|---|---|
| `SupervisorLock::as_raw_fd()` / `as_fd()` | The descriptor, to pass to the child (for example as an argument or a fixed fd number). |
| `SupervisorLock::set_inheritable(bool)` | Clears or sets `FD_CLOEXEC`. Descriptors are close-on-exec unless this is called with `true`. |
| `set_inheritable(fd, bool)` | The same for any descriptor. It is a single `fcntl` pair, safe to call in `CommandExt::pre_exec`, which avoids leaking the lock into other children spawned at the same time. |
| `SupervisorLock::adopt(&paths, id, OwnedFd)` | In the supervisor: checks the descriptor is that stack's `supervisor.lock` (same device and inode), sets close-on-exec again so services never inherit it, and confirms the lock (non-blocking; it succeeds because the descriptor already holds it). Fails with `Error::NotSupervisorLock` or `Error::StackLocked`. |
| `SupervisorLock::into_owned_fd()` | Gives up the wrapper and keeps the descriptor open. |
| `SupervisorLock::id()` | The stack id. |

The supervisor must keep `supervisor.lock` out of the services it starts. If a service inherited it, the stack would look alive after the supervisor died.

## Process records

`<stack dir>/processes.json`, written by the supervisor:

```json
{
  "version": 1,
  "processes": [
    {
      "service": "api",
      "pgid": 41230,
      "leader_pid": 41230,
      "leader_start_time": "8812345",
      "boot_id": "0f1d3c9e-5a7b-4c2e-9d1f-2b3a4c5d6e7f"
    }
  ]
}
```

| Item | Purpose |
|---|---|
| `ProcessRecord::capture(service, pgid, leader_pid)` | Reads the leader's start time and the boot id now. Call it right after spawning. Rejects `pgid <= 1` and `leader_pid <= 0`. |
| `ProcessRecord::leader_state()` | `LeaderState::Live`, `Zombie` or `Gone`. The leader counts as the recorded one only if the boot id matches, and the process with that pid has the same start time and is still in the recorded process group. |
| `ProcessRecord::is_same_live_process()` | `leader_state() == Live`. A zombie leader is not live. |
| `ProcessRecord::signal_group(signal)` | `killpg(pgid, signal)` when the leader is `Live` or `Zombie`, otherwise nothing. Returns `SignalOutcome::Sent` or `SignalOutcome::Stale`. |
| `ProcessRecords::load(&paths, id)`, `save(&paths, id)` | Read (missing file is empty) and atomic write. Only the supervisor writes this file, so it takes no lock. |
| `boot_id()`, `process_info(pid)`, `process_start_time(pid)` | The platform readings. `ProcessInfo` has `start_time`, `pgid` and `zombie`. |

A zombie leader's group is still signalled. An unreaped leader keeps its pid, so the group id can't have been reused, and the group's other members may still be running and need stopping (for example when the supervisor died before reaping the leader).

Platform readings:

- Linux: boot id from `/proc/sys/kernel/random/boot_id`. `/proc/<pid>/stat` is read as bytes and split after the last `)`, so odd command names are fine: state (field 3, `Z` for a zombie), process group (field 5) and start time (field 22, clock ticks since boot).
- macOS: boot id is the `kern.bootsessionuuid` sysctl, a UUID made once per boot that, unlike `kern.boottime`, doesn't move when the clock is adjusted. `proc_pidinfo(PROC_PIDTBSDINFO)` gives the start time (`pbi_start_tvsec * 1_000_000 + pbi_start_tvusec`), `pbi_pgid`, and `pbi_status == SZOMB` for a zombie.

Start times are only compared with values captured on the same machine, never interpreted.

## Activity

`<stack dir>/last_activity` holds one RFC 3339 UTC timestamp with milliseconds.

| Function | Purpose |
|---|---|
| `record_activity(&paths, id)` | Writes now, atomically, without the registry lock. Fails with `Error::StackNotFound` if the stack directory doesn't exist, so it never recreates a removed stack. Other I/O errors are returned as they are. |
| `record_activity_at(&paths, id, time)` | The same with a given time. Times before 1970 are recorded as 1970. |
| `last_activity(&paths, id)` | `Some(time)`; `None` if it was never recorded or the file doesn't hold a valid timestamp. I/O errors such as `EACCES` are returned as errors. Fall back to `created_at`. |

## Example

```rust
use std::os::fd::AsRawFd;

use stako_state::*;

fn start(paths: &Paths) -> Result<()> {
    let config = MachineConfig::load()?;
    let plan = PortPlan::for_machine(&config);
    check_name_available(paths, "shop-review")?;

    let created = create_stack(paths, &plan, NewStack {
        name: Some("shop-review".into()),
        manifest_name: "shopfront".into(),
        manifest_path: "/work/shop/stako.yaml".into(),
        source_dir: "/work/shop".into(),
        port_requests: vec![
            PortRequest::new("api", "http", 8080),
            PortRequest::new("postgres", "port", 5432),
        ],
        owner: "agent-1".into(),
        ..NewStack::default()
    })?;

    let id = created.entry.id.clone();
    let socket = paths.socket_path(&id)?;
    let lock_file = paths.supervisor_lock_path(&id)?;
    paths.ensure_socket_dir()?;
    let lock_fd = created.lock.as_raw_fd();
    let _ = (socket, lock_file, lock_fd);

    assert_eq!(liveness(paths, &id)?, Liveness::Alive);
    record_activity(paths, &id)?;

    drop(created.lock);
    assert!(is_crashed(paths, &id)?);
    remove_stack(paths, &id)?;
    Ok(())
}
```

In the real flow, `up` spawns the supervisor with the lock descriptor made inheritable only in the child (`pre_exec` calling `set_inheritable(fd, true)`), and the supervisor calls `SupervisorLock::adopt` before anything else. `tests/processes.rs` (`lock_handoff_to_a_child_process`) does exactly this.

`tests/artifacts.rs` covers numbering, never overwriting, permissions (setuid and setgid dropped), directories (including symbolic links, read-only subdirectories, a 300-level tree, and empty trees never reported as cloned), top-level symbolic links to a file and to a directory, a FIFO inside a directory (the error, and no partial copy left), refusing a tree containing the state root, the lock's exclusion and a stack directory removed while waiting for it, the cleanup rule, the plain-copy fallback (`CloneMode::Never`), and copy-on-write: it probes whether the temporary directory's file system can clone (`clonefile` or `FICLONE`) and expects `CopyMethod::Cloned` exactly when it can, so the clone path is exercised on APFS (macOS CI) and btrfs or XFS, and the fallback on ext4 and tmpfs. On macOS it also asserts that cloning is supported, so CI proves the `clonefile` path ran.
