# The stako manifest (`stako.yaml`)

> **Status: draft.** This describes the schema for v0.1. `crates/stako-manifest` implements it, and any of it may still change.

A manifest declares every service in a stack, how each one runs, which ports it uses, how to tell it is healthy and what it depends on. It is the only place a port number appears: everything else gets its addresses from the environment stako sets.

stako looks for `stako.yaml` in the current directory, then in each parent directory.

## Top level

```yaml
version: 1                 # required: schema version
name: shopfront            # required: identifies this manifest

compose:                   # optional: needed if any service uses `compose:`
  file: docker-compose.yml
  command: docker compose

services: { … }            # required: at least one service
env: { … }                 # optional: shared environment
profiles: { … }            # optional: named subsets of services
```

| Field | Type | Required | Meaning |
|---|---|---|---|
| `version` | integer | yes | Schema version. Only `1` exists. |
| `name` | string | yes | The manifest's identity. Lowercase letters, digits and `-`, starting with a letter, at most 40 characters. |
| `compose` | object | no | How to run `compose:` services. See [Compose](#compose). |
| `services` | map | yes | Service name → service. Names follow the same rules as `name`, and can't be `self`, `env`, `stack` or `manifest`, which templates use. |
| `env` | map | no | Variables given to every service and to every command run with `stako exec` or `stako run`. See [Environment](#environment). |
| `profiles` | map | no | Profile name → list of service names. Profile names follow the same rules as `name`. See [Profiles](#profiles). |

### Values

stako reads YAML with the YAML 1.2 core schema, and a field that expects text takes a value's text exactly as written:

- Only `true` and `false` are booleans. `y`, `yes`, `no`, `on` and `off` are ordinary text, so `run: yes` runs `yes`.
- A number in a text field keeps its spelling: `run: 123` runs `123`, and `env: { MODE: 0755 }` sets `MODE` to `0755`, not `493`. The same goes for list items, so `run: [sleep, 10]` works.
- `~`, `null` and a missing value are empty. An empty value where text is expected is an error that names the field, such as `services.api.env.TOKEN: expected text but found an empty value`. Write `""` for an empty string.
- Number fields, such as `port` and `version`, also accept a quoted number, such as `port: "4000"`.

## Services

```yaml
services:
  api:
    run: "{{ self.artifact }} --log-level debug"
    build: cargo build -p api
    artifact: target/debug/api
    port: 4000
    url: "http://127.0.0.1:{{ self.port }}"
    env:
      RUST_LOG: info
    after: { migrate: completed, redis: healthy }
    health: { http: /healthz }
```

Every service has exactly one **driver**: `run` or `compose`.

Durations, such as `interval`, `timeout` and `stop.timeout`, are a whole number followed by `ms`, `s`, `m` or `h`: `500ms`, `30s`, `2m`.

| Field | Type | Default | Meaning |
|---|---|---|---|
| `run` | command | — | Run a host process. See [Commands](#commands). |
| `compose` | string | — | Run the named service from the Compose file. |
| `kind` | `service` or `task` | `service` | A `service` keeps running. A `task` runs to completion, for example migrations. |
| `cwd` | path | the manifest's directory | Working directory for `run`, relative to the manifest. |
| `build` | command | — | Builds this service. Only with `run`. See [Builds and artifacts](#builds-and-artifacts). |
| `artifact` | path | — | A built file or directory to pin into the stack, relative to the manifest (an absolute path is an error). It may lie outside the manifest's directory, such as a shared `../target`. Requires `build`. |
| `port` | integer | — | Shorthand for `ports: { main: <port> }`. From 1 to 65535. |
| `ports` | map | — | Port name → the port to use in the default stack. Port names follow the same rules as `name`. See [Ports](#ports). |
| `url` | string | — | This service's address, for others to reference as `{{ <service>.url }}`. |
| `env` | map | — | Extra variables for this service, on top of the top-level `env`. Not allowed on `compose:` services. |
| `after` | map or list | — | What must be true before this service starts. See [Dependencies](#dependencies). |
| `health` | object | — | How to tell the service is ready. Not allowed on tasks. See [Health checks](#health-checks). |
| `restart` | `on-failure`, `always` or `never` | `on-failure` for services, `never` for tasks | When to restart the service after it exits. |
| `stop` | object | `{ signal: SIGTERM, timeout: 10s }` | How to stop it. After `timeout`, which must be longer than zero, stako sends `SIGKILL`. `signal` is one of `SIGTERM`, `SIGINT`, `SIGQUIT`, `SIGHUP`, `SIGKILL`, `SIGUSR1` and `SIGUSR2`. For `compose:` services only `timeout` applies. |
| `platform` | object | — | Overrides for one platform. See [Platforms](#platforms). |

## Commands

`run`, `build` and `health.cmd` are all commands, and follow the same rules:

- **A string** is split into arguments like a shell command line, with quotes respected, but **no shell runs**: no pipes, redirects, globs or `$VAR` expansion.
- **A list** is used as the argument vector exactly as written.
- Use `["sh", "-c", "…"]` when you need a shell.
- List items are text, so numbers in them keep their spelling: `[sleep, 10]` runs `sleep 10`.
- Templates in a string are filled in after it is split, so a value with spaces in it, such as `{{ stack.dir }}`, stays one argument.

`run` runs in `cwd`. `build` and `health.cmd` always run in the manifest's directory.

## Builds and artifacts

An artifact is a **snapshot, not a cache**. stako never decides whether an artifact is up to date: the build tool does.

**Don't share build output between checkouts that hold different code.** If two checkouts build into the same directory, such as one Cargo `target` through a shared `CARGO_TARGET_DIR`, a stack can pin the other checkout's build. Two `up`s at once can each copy what the other just built, and a build tool that decides freshness by modification times can skip a build because the other checkout's output looks newer. Cargo does both: it gives a workspace crate the same build hash in every checkout. Give each checkout its own build directory.

- **`stako up`** and **`stako run`** run every distinct `build` command of the services they start once, before leasing ports or starting anything, then copy each `artifact` into the stack's own directory. A build that services share (the same command, after splitting) runs once, and each service gets its own copy. With `--profile`, builds of services the profile doesn't start are skipped, and a shared build only copies the artifacts of the services that start. If nothing changed, the build tool finishes almost immediately. Build output goes to stderr, so `--json` output stays clean. If a build fails, nothing is leased and no stack exists.
- **`stako <stack> restart <service>…`** runs the named services' builds, copies the new artifacts in, then restarts them. The build runs **before** anything stops: if it fails, the command prints the build's output, exits with status 1, and the running services are left untouched.
- **`stako <stack> restart <service> --no-rebuild`** restarts the exact same copy. Use it to clear state or recover a stuck process without changing code.
- **Automatic restarts** after a crash (`restart: on-failure`) never rebuild. New code reaches a running stack only when someone asks for a restart.

Builds use the manifest in the directory the stack was started from, as it was when the stack started. A restart picks up code changes there, but not changes to `stako.yaml`: for those, start a new stack.

Each copy is written to a new path (`<stack dir>/artifacts/<service>.<n>`, numbered from 1) and never overwritten, because replacing a running executable fails on Linux and can get processes killed on macOS. The copy uses copy-on-write where the filesystem supports it (`clonefile` on APFS, the `FICLONE` ioctl on btrfs and XFS), falling back to an ordinary copy, and keeps the file's permissions except setuid, setgid and sticky, so executables stay executable.

**Old copies.** After a `restart` the supervisor reports finished, stako keeps each restarted service's current copy and the one before it, and deletes the rest. A copy that a running process was started from is therefore never deleted: the process that ran the previous copy has been stopped, and the copy is kept anyway in case something it started outlives it. If the supervisor refuses the restart, only the new copies are deleted. Every copy is removed with the stack.

**Directories.** An artifact can be a file or a directory, such as a built frontend. A directory is copied recursively: each file with copy-on-write where possible and its permissions kept, symbolic links as links (not followed), and subdirectories with their permissions plus read, write and search for the owner, so the stack can always be removed. Anything else inside, such as a socket, is an error. If `artifact` itself is a symbolic link, what it points to is copied. An `artifact` can't be the manifest's directory or one that contains it, such as `.` or `..`, checked again with symbolic links resolved when it is copied; nor can it be a directory that contains stako's own state.

A service without `artifact` runs whatever its `run` command points at, every time it starts. Use that for interpreted code, or dev servers that watch for changes themselves.

## Ports

`{{ <service>.port }}` is the same as `{{ <service>.ports.main }}`.

```yaml
postgres:
  port: 5432

keycloak:
  ports:
    http: 8081
    admin: 9000
```

Each value is the port this service uses in the **default stack**, the one started with `stako up --default-ports`. Every other stack leases its own block of 100 ports from a machine-wide pool. Inside the block, ports are numbered in order of service name, then port name.

That order changes when services are added or renamed, so the same service can get a different port in a stack started from a newer manifest. That's fine, because nothing should depend on a stack's port number: everything gets it from the environment.

For `compose:` services, the port is the **host** side of the mapping. Pass it to Compose through `env`, and keep the container side in the Compose file:

```yaml
# stako.yaml
env:
  POSTGRES_PORT: "{{ postgres.port }}"
```

```yaml
# docker-compose.yml
services:
  postgres:
    ports: ["127.0.0.1:${POSTGRES_PORT:?run via stako}:5432"]
```

Use `${VAR:?message}`, not `${VAR:-5432}`: a default would quietly use the default stack's port when someone runs Compose by hand.

Two ports in one manifest can't have the same default, and a manifest can't declare more than 100 ports.

## Environment

The top-level `env` is given to every service, and to every command run with `stako exec` or `stako run`. A service's own `env` is added on top and wins on conflicts.

```yaml
env:
  DATABASE_URL: "postgres://postgres:dev@127.0.0.1:{{ postgres.port }}/shop"
  API_URL: "{{ api.url }}"

services:
  api:
    env:
      PORT: "{{ self.port }}"        # api also gets DATABASE_URL and API_URL
```

stako also sets these itself, for every service and command:

| Variable | Value |
|---|---|
| `STAKO_STACK` | the stack's name, so stako commands run inside a stack target it automatically |
| `STAKO_STACK_ID` | the stack's generated ID |
| `STAKO_STACK_DIR` | the stack's state directory |
| `COMPOSE_PROJECT_NAME` | the stack's Compose project, if the manifest uses Compose |
| `COMPOSE_FILE` | the manifest's Compose files, if it uses Compose, so `docker compose ps` works inside `exec` |

Variable names use letters, digits and `_`, and don't start with a digit. The built-in names above can't be declared in `env`. Numbers and booleans, such as `FLAG: 1`, are used as written. A service's environment is built in this order, later entries winning: the top-level `env`, the service's `env`, its platform block's `env`, then the built-in variables. `COMPOSE_FILE` lists absolute paths separated by `:`.

Ports are not set automatically. Anything that needs a port, a Compose file included, gets it from a variable declared in `env`, so every variable a stack uses can be found in the manifest.

## Templates

String values can reference other values with `{{ … }}`. Spaces inside the braces are optional. Single braces are ordinary text, so JSON and GraphQL bodies need no escaping. Write `\{{` for a literal `{{`; any other backslash is ordinary text. A `{{` that is never closed is an error, even if a later `{{ … }}` is closed.

Put `\{{` in a plain scalar or in single quotes. Inside YAML double quotes, `\{` is an invalid YAML escape, so write `\\{{` there:

```yaml
env:
  PLAIN: \{{ not a template }}
  SINGLE: 'echo \{{ not a template }}'
  DOUBLE: "echo \\{{ not a template }}"
```

| Reference | Value |
|---|---|
| `{{ self.port }}`, `{{ self.ports.<name> }}` | this service's ports |
| `{{ self.url }}` | this service's `url` |
| `{{ self.artifact }}` | the path of this service's current pinned artifact |
| `{{ <service>.port }}`, `{{ <service>.ports.<name> }}` | another service's ports |
| `{{ <service>.url }}` | another service's `url` |
| `{{ env.<NAME> }}` | a variable from the top-level `env` |
| `{{ stack.name }}`, `{{ stack.id }}`, `{{ stack.dir }}` | the stack's name, ID and state directory |
| `{{ manifest.dir }}` | the directory containing `stako.yaml` |

Templates are allowed in `run`, `url`, `env` values and every `health` field (for `headers`, the values). They are **not** allowed in `build` and `artifact`, because builds happen before a stack has ports and are shared between stacks, nor in `cwd`, `compose` or the top-level `compose` section. `self` can only be used inside a service, not in the top-level `env`.

Every service gets ports and a resolved `url`, even when a [profile](#profiles) doesn't start it, so references to it always work.

A reference to anything not declared is an error when the manifest loads. It is never replaced with an empty string. So are reference cycles, such as two `url`s that refer to each other.

## Dependencies

```yaml
after:
  postgres: healthy
  migrate: completed
```

| Condition | Met when |
|---|---|
| `started` | the service's process or container has started |
| `healthy` | its health check has passed for its current process; for a service with no `health`, the same as `started`. A service that has crashed and is waiting to restart isn't healthy until its check passes again |
| `completed` | the task exited with status 0 (tasks only) |

A list is shorthand: each service waits for `healthy`, each task for `completed`. A service can appear in the list only once.

```yaml
after: [postgres, migrate]
```

If something a service waits for fails (a task exits non-zero, a health check times out, or a service with `restart: never` exits), the service doesn't start and `stako up` fails straight away.

## Health checks

Exactly one check type, plus optional timing. `interval` and `timeout` must be longer than zero.

```yaml
health:
  http: /healthz          # GET {{ self.url }}/healthz, expecting 2xx
  interval: 500ms         # time between attempts (default 1s)
  timeout: 60s            # give up and mark the service failed (default 60s)
```

| Type | Passes when |
|---|---|
| `http` | an HTTP request gets an expected status. See [HTTP checks](#http-checks). |
| `tcp: <port>` | a TCP connection to `127.0.0.1:<port>` succeeds. An integer, or a template such as `"{{ self.port }}"` that resolves to one. |
| `cmd: <command>` | the command exits with status 0. It runs with the service's environment. |
| `log: <pattern>` | a line of the service's output matches the regular expression. A pattern without templates is checked when the manifest loads. |

A check runs until it passes once, then stops. In v0.1 there is no ongoing health monitoring: after that, `stako status` reports whether the process or container is still running. If the service exits and is restarted, the check runs again for the new process.

Attempts never overlap. Each `http`, `tcp` or `cmd` attempt is limited to `interval` or 5 seconds, whichever is longer, and a `cmd` that runs over is killed with its process group. A `log` check matches output from the current run of the service only, so it resets when the service restarts.

### HTTP checks

The short form is a path, sent as a `GET` relative to `{{ self.url }}`:

```yaml
health: { http: /healthz }
```

The long form allows any request:

```yaml
health:
  http:
    path: /graphql
    method: POST
    headers:
      Content-Type: application/json
    body: '{"query":"{ __typename }"}'
    expect: [200, 204]
```

| Field | Default | Meaning |
|---|---|---|
| `path` | — | Path relative to `{{ self.url }}`. |
| `url` | — | A full URL instead of `path`, for a check on another port or host. Exactly one of `path` and `url`. |
| `method` | `GET` | Any HTTP method, such as `POST`. |
| `headers` | none | Request headers. |
| `body` | none | Request body, sent as is. |
| `expect` | any 2xx | A status, or a list of statuses, that counts as healthy. Each is from 100 to 599, and a list can't be empty. |

Redirects are not followed, so a `302` to a login page doesn't count as healthy unless `expect` says so.

## Profiles

```yaml
profiles:
  test: [postgres, redis, migrate]
```

`stako up --profile test` and `stako run --profile test` start only those services, plus anything they depend on through `after`. Every service still gets ports and a resolved `url`, so the top-level `env` and the Compose file always resolve. With no profile, every service starts.

## Compose

```yaml
compose:
  file: docker-compose.yml        # required: a file, or a list of files
  command: docker compose         # the default
```

`command` can be any command that accepts Docker Compose v2's commands and flags: `-p`, `-f`, `up --no-start --no-deps`, `up --no-deps --no-log-prefix --no-color --exit-code-from`, `stop -t`, and `down -v --remove-orphans` by project name alone, without a Compose file, which is how stako removes a stack. stako is tested with Docker Compose only; other implementations, such as `podman compose` or `nerdctl compose`, work only as far as they accept the same.

File paths are relative to the manifest and can't contain `:`, because `COMPOSE_FILE` separates files with it.

Each stack is its own Compose project, named `stako-<stack id>`, so named volumes and networks belong to the stack. stako's own `after` and `health` decide start order, not Compose's `depends_on`.

Compose interpolates the stack's top-level `env` into the Compose file. Every Compose command stako runs gets the same environment: the top-level `env` plus the built-in variables. A `compose:` service can't set its own `env`, because a variable that only some Compose commands saw would interpolate the file differently and make Compose recreate the container. Each `compose:` service runs attached, on its own:

```bash
docker compose up --no-deps --no-log-prefix --no-color --exit-code-from postgres postgres
```

A `cmd` health check can run tools inside the container:

```yaml
postgres:
  compose: postgres
  port: 5432
  health: { cmd: docker compose exec -T postgres pg_isready -h 127.0.0.1 -U postgres }
```

That works because `COMPOSE_PROJECT_NAME` and `COMPOSE_FILE` are in the check's environment, and it needs nothing installed on the host.

## Platforms

```yaml
api:
  run: "{{ self.artifact }}"
  platform:
    macos:
      env:
        SOME_FLAG: "1"
    linux:
      run: ["{{ self.artifact }}", "--use-io-uring"]
```

Platforms are `macos` and `linux`. In v0.1 a platform block may only set `run`, `cwd` and `env`. The block for the current platform is merged into the service: `env` is merged key by key, and `run` and `cwd` replace the base value. A block can only replace `run` on a service that sets `run`, and a `compose:` service can't set `cwd` or `env` in one.

Both blocks are checked for unknown fields and unknown references on every platform, so a typo in the `linux` block is caught on a Mac.

## Validation

A manifest fails to load if:

- the YAML is invalid or repeats a key;
- a required field is missing, a value has the wrong type, or a field isn't known anywhere in the file, platform blocks included;
- a name breaks the naming rules, a service is named `self`, `env`, `stack` or `manifest`, or a variable name is invalid or is one stako sets itself;
- a service has no driver, or both `run` and `compose`;
- a `compose:` service is used without a top-level `compose`, or sets `build`, `artifact`, `cwd`, `env` (also in a platform block) or `stop.signal`, or a platform block sets `run` on a service without `run`;
- a command is empty or has an unclosed quote;
- a value is empty where text is expected;
- a service sets both `port` and `ports`;
- a reference names something that isn't declared, a template, or a broken `{{`, appears where templates aren't allowed, or references form a cycle;
- `after` names an unknown service or the same service twice, asks a task to be `healthy` or `started`, asks a service to be `completed`, or forms a cycle;
- a task has a `health` check, a check sets no check type or more than one, or a duration (including `stop.timeout`) is zero;
- a `tcp` check without templates isn't a port, or a `log` pattern without templates isn't a valid regular expression;
- an `http` check uses `path` on a service without `url`, or sets both or neither of `path` and `url`;
- `artifact` is used without `build`, or `{{ self.artifact }}` without `artifact`, or `artifact` is an absolute path or names the manifest's directory or one that contains it;
- two ports share a default, the manifest declares more than 100 ports, or a profile names an unknown service.

Every problem is reported at once, each with the file, line, field path and reason. There are two exceptions. Invalid YAML or a repeated key is reported on its own. A value of the wrong type, such as text where a list is expected, is reported with every unknown field in the file, and the rest of the checks run once it is fixed.

## Not in version 1

These came up in the design and are left for later:

- **Data snapshots**: caching a migrated database so new stacks skip migrations.
- **Exports and imports**: one manifest reading another project's stack addresses.
- **A Kubernetes driver**: services in a local cluster, one namespace per stack.
- **Per-stack hostnames** (`{{ stack.host }}`): for browser cookies when stacks share `localhost`.
- **Ongoing health monitoring**, and restarting services that become unhealthy.
