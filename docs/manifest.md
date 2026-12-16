# The stako manifest (`stako.yaml`)

> **Status: draft.** This describes the intended schema for v0.1. Nothing implements it yet, and any of it may change.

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
| `services` | map | yes | Service name → service. Names follow the same rules as `name`. |
| `env` | map | no | Variables given to every service and to every command run with `stako exec` or `stako run`. See [Environment](#environment). |
| `profiles` | map | no | Profile name → list of service names. See [Profiles](#profiles). |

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

| Field | Type | Default | Meaning |
|---|---|---|---|
| `run` | command | — | Run a host process. See [Commands](#commands). |
| `compose` | string | — | Run the named service from the Compose file. |
| `kind` | `service` or `task` | `service` | A `service` keeps running. A `task` runs to completion, for example migrations. |
| `cwd` | path | the manifest's directory | Working directory for `run`, relative to the manifest. |
| `build` | command | — | Builds this service. Only with `run`. See [Builds and artifacts](#builds-and-artifacts). |
| `artifact` | path | — | A built file to pin into the stack, relative to the manifest. Requires `build`. |
| `port` | integer | — | Shorthand for `ports: { main: <port> }`. |
| `ports` | map | — | Port name → the port to use in the default stack. See [Ports](#ports). |
| `url` | string | — | This service's address, for others to reference as `{{ <service>.url }}`. |
| `env` | map | — | Extra variables for this service, on top of the top-level `env`. |
| `after` | map or list | — | What must be true before this service starts. See [Dependencies](#dependencies). |
| `health` | object | — | How to tell the service is ready. Not allowed on tasks. See [Health checks](#health-checks). |
| `restart` | `on-failure`, `always` or `never` | `on-failure` for services, `never` for tasks | When to restart the service after it exits. |
| `stop` | object | `{ signal: SIGTERM, timeout: 10s }` | How to stop it. After `timeout`, stako sends `SIGKILL`. For `compose:` services only `timeout` applies. |
| `platform` | object | — | Overrides for one platform. See [Platforms](#platforms). |

## Commands

`run`, `build` and `health.cmd` are all commands, and follow the same rules:

- **A string** is split into arguments like a shell command line, with quotes respected, but **no shell runs**: no pipes, redirects, globs or `$VAR` expansion.
- **A list** is used as the argument vector exactly as written.
- Use `["sh", "-c", "…"]` when you need a shell.

`run` runs in `cwd`. `build` and `health.cmd` always run in the manifest's directory.

## Builds and artifacts

An artifact is a **snapshot, not a cache**. stako never decides whether an artifact is up to date: the build tool does.

- **`stako up`** runs every distinct `build` command once, before leasing ports or starting anything, then copies each `artifact` into the stack's own directory. If nothing changed, the build tool finishes almost immediately.
- **`stako <stack> restart <service>`** runs that service's `build`, copies the new artifact in, then restarts it. The build runs **before** anything stops: if it fails, the command reports the error and the running service is left untouched.
- **`stako <stack> restart <service> --no-rebuild`** restarts the exact same copy. Use it to clear state or recover a stuck process without changing code.
- **Automatic restarts** after a crash (`restart: on-failure`) never rebuild. New code reaches a running stack only when someone asks for a restart.

Builds use the manifest in the directory the stack was started from, as it was when the stack started. A restart picks up code changes there, but not changes to `stako.yaml`: for those, start a new stack.

Each copy is written to a new path (`<stack dir>/artifacts/<service>.<n>`) and never overwritten, because replacing a running executable fails on Linux and can get processes killed on macOS. Older copies are removed once nothing runs them. The copy uses copy-on-write where the filesystem supports it (APFS, btrfs, XFS), and keeps the file's permissions.

In v0.1 an artifact is a single file. A service without `artifact` runs whatever its `run` command points at, every time it starts. Use that for interpreted code, or dev servers that watch for changes themselves.

## Ports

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

Ports are not set automatically. Anything that needs a port, a Compose file included, gets it from a variable declared in `env`, so every variable a stack uses can be found in the manifest.

## Templates

String values can reference other values with `{{ … }}`. Spaces inside the braces are optional. Single braces are ordinary text, so JSON and GraphQL bodies need no escaping. Write `\{{` for a literal `{{`.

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

Templates are allowed in `run`, `url`, `env` values and every `health` field. They are **not** allowed in `build` and `artifact`, because builds happen before a stack has ports and are shared between stacks.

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
| `healthy` | its health check has passed; for a service with no `health`, the same as `started` |
| `completed` | the task exited with status 0 (tasks only) |

A list is shorthand: each service waits for `healthy`, each task for `completed`.

```yaml
after: [postgres, migrate]
```

If something a service waits for fails (a task exits non-zero, a health check times out, or a service with `restart: never` exits), the service doesn't start and `stako up` fails straight away.

## Health checks

Exactly one check type, plus optional timing:

```yaml
health:
  http: /healthz          # GET {{ self.url }}/healthz, expecting 2xx
  interval: 500ms         # time between attempts (default 1s)
  timeout: 60s            # give up and mark the service failed (default 60s)
```

| Type | Passes when |
|---|---|
| `http` | an HTTP request gets an expected status. See [HTTP checks](#http-checks). |
| `tcp: <port>` | a TCP connection to `127.0.0.1:<port>` succeeds. An integer, or a template such as `"{{ self.port }}"`. |
| `cmd: <command>` | the command exits with status 0. It runs with the service's environment. |
| `log: <pattern>` | a line of the service's output matches the regular expression. |

A check runs until it passes once, then stops. In v0.1 there is no ongoing health monitoring: after that, `stako status` reports whether the process or container is still running.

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
| `method` | `GET` | Any HTTP method. |
| `headers` | none | Request headers. |
| `body` | none | Request body, sent as is. |
| `expect` | any 2xx | A status, or a list of statuses, that counts as healthy. |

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
  file: docker-compose.yml        # or a list of files
  command: docker compose         # or: podman compose, nerdctl compose
```

Each stack is its own Compose project, named `stako-<stack id>`, so named volumes and networks belong to the stack. stako's own `after` and `health` decide start order, not Compose's `depends_on`.

Compose interpolates the stack's top-level `env` into the Compose file. Each `compose:` service runs attached, on its own:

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

Platforms are `macos` and `linux`. In v0.1 a platform block may only set `run`, `cwd` and `env`. The block for the current platform is merged into the service: `env` is merged key by key, and `run` and `cwd` replace the base value.

Both blocks are checked for unknown fields on every platform, so a typo in the `linux` block is caught on a Mac.

## Validation

A manifest fails to load if:

- a required field is missing, or a field isn't known anywhere in the file, platform blocks included;
- a name breaks the naming rules;
- a service has no driver, or both `run` and `compose`;
- a `compose:` service is used without a top-level `compose`, or sets `build`, `artifact`, `cwd` or `stop.signal`;
- a service sets both `port` and `ports`;
- a reference names something that isn't declared, or references form a cycle;
- `after` names an unknown service, asks a task to be `healthy` or `started`, asks a service to be `completed`, or forms a cycle;
- a task has a `health` check;
- an `http` check uses `path` on a service without `url`, or sets both or neither of `path` and `url`;
- `artifact` is used without `build`, or `{{ self.artifact }}` without `artifact`;
- two ports share a default, the manifest declares more than 100 ports, or a profile names an unknown service.

## Not in version 1

These came up in the design and are left for later:

- **Data snapshots**: caching a migrated database so new stacks skip migrations.
- **Exports and imports**: one manifest reading another project's stack addresses.
- **A Kubernetes driver**: services in a local cluster, one namespace per stack.
- **Per-stack hostnames** (`{{ stack.host }}`): for browser cookies when stacks share `localhost`.
- **Ongoing health monitoring**, and restarting services that become unhealthy.
- **Directories as artifacts.**
