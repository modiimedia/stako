# The stako manifest (`stako.yaml`)

> **Status: draft.** This describes the intended schema. Nothing implements it yet, and any of it may change.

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
| `name` | string | yes | The manifest's identity. Lowercase letters, digits and `-`, starting with a letter. Two checkouts of the same project share this name, so they compete for the same default ports. |
| `compose` | object | no | How to run `compose:` services. See [Compose](#compose). |
| `services` | map | yes | Service name → service. Names follow the same rules as `name`. |
| `env` | map | no | Variables given to every service and to every command run with `stako exec` or `stako run`. See [Environment](#environment). |
| `profiles` | map | no | Profile name → list of service names. See [Profiles](#profiles). |

## Services

```yaml
services:
  api:
    run: "{self.artifact} --log-level debug"
    build: cargo build -p api
    artifact: target/debug/api
    port: 4000
    url: "http://127.0.0.1:{self.port}"
    env:
      RUST_LOG: info
    after: { migrate: completed, redis: healthy }
    health: { http: /healthz }
```

Every service has exactly one **driver**: `run` or `compose`.

| Field | Type | Default | Meaning |
|---|---|---|---|
| `run` | string or list | — | Run a host process. A string is split like a shell command line without running a shell; a list is used as the argument vector as is. Use `["sh", "-c", "…"]` if you need a shell. |
| `compose` | string | — | Run the named service from the Compose file. |
| `kind` | `service` or `task` | `service` | A `service` keeps running. A `task` runs to completion, for example migrations. |
| `cwd` | path | the manifest's directory | Working directory, relative to the manifest. Only for `run`. |
| `build` | string | — | Command that builds this service. stako runs each distinct build command once per `up`, before starting anything. |
| `artifact` | path | — | A build output to pin into the stack, relative to the manifest. The service then runs the pinned copy, so later builds can't change what a running stack runs. Requires `build`. See [Builds and artifacts](#builds-and-artifacts). |
| `port` | integer | — | Shorthand for `ports: { main: <port> }`. |
| `ports` | map | — | Port name → the port to use in the default stack. See [Ports](#ports). |
| `url` | string | — | This service's address, for others to reference as `{<service>.url}`. |
| `env` | map | — | Extra variables for this service, on top of the top-level `env`. |
| `after` | map or list | — | What must be true before this service starts. See [Dependencies](#dependencies). |
| `health` | object | — | How to tell the service is ready. See [Health checks](#health-checks). |
| `restart` | `on-failure`, `always` or `never` | `on-failure` for services, `never` for tasks | When to restart the service after it exits. |
| `stop` | object | `{ signal: SIGTERM, timeout: 10s }` | How to stop it. After `timeout`, stako sends `SIGKILL`. |
| `platform` | object | — | Overrides for one platform. See [Platforms](#platforms). |

## Builds and artifacts

An artifact is a **snapshot, not a cache**. stako never decides whether an artifact is still up to date: the build tool does that.

- **`stako up`** always runs every `build` command, then copies each `artifact` into the stack's own directory. If nothing changed, the build tool finishes almost immediately, as cargo, go and npm do.
- **`stako <stack> restart <service>`** runs that service's `build`, copies the new artifact in, then restarts it. The build runs **before** anything stops: if it fails, the command reports the error and the running service is left untouched.
- **`stako <stack> restart <service> --no-rebuild`** restarts the exact same copy. Use it to clear state or recover a stuck process without changing code.
- **Automatic restarts** after a crash (`restart: on-failure`) never rebuild. New code reaches a running stack only when someone asks for a restart.

Builds run in the directory the stack was started from, so a restart only picks up changes made there.

The copy uses copy-on-write where the filesystem supports it (APFS, btrfs, XFS), so it is instant and takes no extra space. Elsewhere it is a plain copy.

A service without `artifact` runs whatever its `run` command points at, every time it starts. Use that for interpreted code or dev servers that watch for changes themselves, such as a Vite dev server.

## Ports

```yaml
postgres:
  port: 5432

keycloak:
  ports:
    http: 8081
    admin: 9000
```

Each value is the port this service uses in the **default stack**, the one started with `stako up --default-ports`. Every other stack gets its own block of ports from a machine-wide pool, and each port has a fixed position inside that block.

The positions are recorded in a generated `stako.lock` next to the manifest the first time a port appears, and never change after that. Reordering or renaming services never moves anyone's ports. Commit `stako.lock`.

For `compose:` services, the port is the **host** side of the mapping. Pass it to Compose through `env`, and keep the container side in the Compose file:

```yaml
# stako.yaml
env:
  POSTGRES_PORT: "{postgres.port}"
```

```yaml
# docker-compose.yml
services:
  postgres:
    ports: ["127.0.0.1:${POSTGRES_PORT:?run via stako}:5432"]
```

Use `${VAR:?message}`, not `${VAR:-5432}`: a default would quietly use the default stack's port when someone runs Compose by hand.

Two ports in one manifest can't have the same default.

## Environment

The top-level `env` is given to every service, and to every command run with `stako exec` or `stako run`. A service's own `env` is added on top and wins on conflicts.

```yaml
env:
  DATABASE_URL: "postgres://postgres:dev@127.0.0.1:{postgres.port}/shop"
  API_URL: "{api.url}"

services:
  api:
    env:
      PORT: "{self.port}"        # api also gets DATABASE_URL and API_URL
```

stako also sets a few variables itself, for every service and command:

| Variable | Value |
|---|---|
| `STAKO_INSTANCE_NAME` | the stack's name |
| `STAKO_INSTANCE_ID` | the stack's generated ID |
| `STAKO_INSTANCE_DIR` | the stack's state directory |
| `COMPOSE_PROJECT_NAME` | the stack's Compose project, for `compose:` services |

Ports are not set automatically. Anything that needs a port, a Compose file included, gets it from a variable declared in `env`, so every variable a stack uses can be found in the manifest.

## Templates

Most string values can reference other values with `{…}`. Write `{{` and `}}` for literal braces.

| Reference | Value |
|---|---|
| `{self.port}`, `{self.ports.<name>}` | this service's ports |
| `{self.url}` | this service's `url` |
| `{self.artifact}` | the path of this service's pinned artifact |
| `{<service>.port}`, `{<service>.ports.<name>}` | another service's ports |
| `{<service>.url}` | another service's `url` |
| `{env.<NAME>}` | a variable from the top-level `env` |
| `{instance.name}`, `{instance.id}`, `{instance.dir}` | the stack's name, ID and state directory |
| `{manifest.dir}` | the directory containing `stako.yaml` |

Templates are allowed in `run`, `url`, `env` values and `health`. They are **not** allowed in `build` and `artifact`, because builds are shared between stacks and can't depend on any one of them.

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
| `healthy` | its health check passes; for a service with no `health`, the same as `started` |
| `completed` | the task exited with status 0 (tasks only) |

A list is shorthand: each service waits for `healthy`, each task for `completed`.

```yaml
after: [postgres, migrate]
```

Dependency cycles are an error.

## Health checks

Exactly one check type, plus optional timing:

```yaml
health:
  http: /healthz          # GET {self.url}/healthz, expecting 2xx (see below for the long form)
  interval: 500ms         # time between attempts (default 1s)
  timeout: 60s            # give up and mark the service failed (default 60s)
```

| Type | Passes when |
|---|---|
| `http` | an HTTP request gets an expected status. See [HTTP checks](#http-checks). |
| `tcp: <port>` | a TCP connection to `127.0.0.1:<port>` succeeds. Usually `"{self.port}"`. |
| `cmd: <command>` | the command exits with status 0. It runs on the host with the service's environment. |
| `log: <pattern>` | a line of the service's output matches the regular expression. |

Tasks don't need a health check: a task is done when it exits.

### HTTP checks

The short form is a path, sent as a `GET` relative to `{self.url}`:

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
| `path` | — | Path relative to `{self.url}`. |
| `url` | — | A full URL instead of `path`, for a check on another port or host. Exactly one of `path` and `url`. |
| `method` | `GET` | Any HTTP method. |
| `headers` | none | Request headers. |
| `body` | none | Request body, sent as is. |
| `expect` | any 2xx | A status, or a list of statuses, that counts as healthy. |

Redirects are not followed, so a `302` to a login page doesn't count as healthy unless `expect` says so. Templates are allowed in every field.

## Profiles

```yaml
profiles:
  test: [postgres, redis, migrate]
```

`stako up --profile test` and `stako run --profile test` start only those services, plus anything they depend on through `after`. With no profile, every service starts.

## Compose

```yaml
compose:
  file: docker-compose.yml        # or a list of files
  command: docker compose         # or: podman compose, nerdctl compose
```

stako runs each `compose:` service on its own, attached, with the top-level `env` and its own `COMPOSE_PROJECT_NAME`. Compose interpolates those variables into the Compose file:

```bash
docker compose -f docker-compose.yml up --no-deps postgres
```

stako's own `after` and `health` decide start order, not Compose's `depends_on`. Named volumes and networks are scoped to the stack by the project name.

## Platforms

```yaml
api:
  run: "{self.artifact}"
  platform:
    macos:
      env:
        SOME_FLAG: "1"
    linux:
      run: ["{self.artifact}", "--use-io-uring"]
```

Platforms are `macos` and `linux`. The block for the current platform is merged into the service: maps such as `env` are merged key by key, and every other field replaces the base value.

## Validation

A manifest fails to load if:

- a required field is missing, or a field isn't known (typos are errors, not ignored);
- a service has no driver, or both `run` and `compose`;
- a `compose:` service is used without a top-level `compose`;
- a reference names something that isn't declared, or references form a cycle;
- `after` names an unknown service, uses `completed` on a non-task, or forms a cycle;
- an `http` check uses `path` on a service without `url`, or sets both or neither of `path` and `url`;
- `artifact` is used without `build`, or `{self.artifact}` without `artifact`;
- two ports share a default, or a profile names an unknown service.

## Not in version 1

These came up in the design and are left for later:

- **Data snapshots**: caching a migrated database so new stacks skip migrations.
- **Exports and imports**: one manifest reading another project's stack addresses.
- **A Kubernetes driver**: services in a local cluster, one namespace per stack.
- **Per-stack hostnames** (`{instance.host}`): for browser cookies when stacks share `localhost`.
