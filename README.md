# stako 🥞

**Run many isolated copies of a dev stack on one machine, without port or data conflicts.**

> **Status: v0.1, early.** The core loop works on macOS and Linux: declare, start, use, stop and clean up isolated stacks. Expect rough edges, and please [open an issue](https://github.com/modiimedia/stako/issues) when you hit one.

*Stako* is Esperanto for "stack".

## Why

Most local dev setups assume one stack per machine: one Postgres on 5432, one API on 4000, one supervisor, one set of container names. That breaks as soon as several things want a stack at once: a few coding agents working in parallel, an agent reviewing a PR while you run benchmarks, or parallel end-to-end test shards.

When two stacks share a machine, they collide in more places than ports:

- **Data.** Background workers in one stack act on rows another stack's tests created.
- **Control plane.** A second `up` silently attaches to the first stack's supervisor and runs the wrong code.
- **Names and paths.** Fixed container names, log files and job directories get overwritten.
- **Binaries.** A rebuild for one stack swaps the binary under another.

stako gives every stack its own identity, and derives everything the stack uses from it: ports, container project names, data volumes, sockets, paths and the processes it runs.

## Install

Download the binary for your platform from the [latest release](https://github.com/modiimedia/stako/releases/latest), or build it with Cargo:

```bash
cargo install --locked --git https://github.com/modiimedia/stako --tag v0.1.0 stako-cli
```

Either way you get one `stako` binary. stako runs on macOS and Linux. Services that run in containers need Docker with Compose v2 (`docker compose`).

The macOS binaries aren't signed or notarized yet. If you download one with a browser, macOS refuses to open it until you remove the quarantine flag: `xattr -d com.apple.quarantine ./stako`. Downloads with `curl` aren't flagged.

## Ideas

- **One manifest.** Every service, its ports, health check, dependencies and URLs are declared once in `stako.yaml`. Nothing else hard-codes a local port.
- **Allocated, not hashed.** Each stack leases a block of ports from a machine-wide registry, so stacks never collide. Your default stack can still claim each service's usual ports.
- **Everything reads from env.** Services, Compose files and tests get their addresses from environment variables that stako sets per stack.
- **stako runs the stack.** Each stack has its own supervisor for host processes and containers, with dependency ordering and health checks.
- **Native host processes.** Build with your usual tools and run the binary. No images or cluster needed, the same on macOS and Linux.
- **Pinned binaries.** Each stack runs its own copy of what it built, so a rebuild for one stack never swaps the binary under another. `restart` rebuilds and re-pins; `restart --no-rebuild` restarts the same copy.
- **Stacks have owners.** Every stack records who started it and why, so agents can find their own stacks and leave others alone.

## A taste

```yaml
# stako.yaml
version: 1
name: shopfront

compose:
  file: docker-compose.yml

services:
  postgres:
    compose: postgres
    port: 5432
    health:
      cmd: docker compose exec -T postgres pg_isready -h 127.0.0.1 -U postgres

  migrate:
    kind: task
    run: sqlx migrate run
    after: { postgres: healthy }

  api:
    build: cargo build -p api
    artifact: target/debug/api
    run: "{{ self.artifact }}"
    port: 4000
    url: "http://127.0.0.1:{{ self.port }}"
    after: { migrate: completed }
    health: { http: /healthz }

env:
  POSTGRES_PORT: "{{ postgres.port }}"
  DATABASE_URL: "postgres://postgres:dev@127.0.0.1:{{ postgres.port }}/shop"
  API_URL: "{{ api.url }}"

profiles:
  test: [postgres, migrate]
```

The Compose file reads its ports from the environment stako sets:

```yaml
services:
  postgres:
    image: postgres:16
    ports: ["127.0.0.1:${POSTGRES_PORT:?run via stako}:5432"]
```

Then:

```bash
# start a stack, tagged with why it exists
stako up --name fix-checkout --purpose "Fix checkout rounding" --label ticket=SHOP-412

# run any local command against a specific stack
stako fix-checkout exec -- cargo test -p api
stako fix-checkout exec -- cargo bench

# manage services within a stack
stako fix-checkout restart api                # rebuilds first, then restarts; a failed build changes nothing
stako fix-checkout restart api --no-rebuild   # same pinned binary, fresh process
stako fix-checkout logs api --since 5m

# start a fresh stack, run a command, tear it down, even on failure
stako run --profile test -- cargo test -p worker

# see every stack on the machine, and who owns it
stako ls
stako ls --mine
```

```
NAME              MANIFEST    OWNER             STATE      AGE   ACTIVE   PURPOSE
fix-checkout      shopfront   agent:sess-a1b2   running    14m   1m ago   Fix checkout rounding
shopfront-k3x9    shopfront   agent:sess-c3d4   starting   40s   now      e2e shard 3
shopfront         shopfront   alice             running    2m    2m ago   —
```

## What about VMs or cloud environments?

Giving each agent its own VM or cloud environment isolates agents from each other and from you. It doesn't isolate stacks *within* an environment, and agents often need more than one stack:

- **Comparing changes.** Run the base branch and the changed branch side by side, then run the same requests, tests or benchmarks against both.
- **Parallel tests.** Split an end-to-end suite into shards, each with its own fresh stack.
- **Throwaway stacks.** Run unit tests against a clean stack with `stako run` while a long-lived stack keeps running.

The two layers work together: a VM keeps one agent's work apart from everyone else's, and stako keeps stacks apart inside it.

```bash
# inside one agent's environment, with two checkouts of the repo
(cd ~/src/base    && stako up --name base    --purpose "master, for comparison")
(cd ~/src/feature && stako up --name feature --purpose "PR branch")

stako base    exec -- cargo bench -p api
stako feature exec -- cargo bench -p api
```

## Docs

- [The manifest (`stako.yaml`)](docs/manifest.md)
- [Example: shopfront](examples/shopfront/), a runnable stack with Postgres, Redis, a migration, an API and a worker
- [Design and plan for v0.1](docs/design.md)

## Non-goals

- **Not an orchestrator.** stako runs stacks on one machine. It doesn't schedule across machines or replace Kubernetes in production.
- **No opinions about where stacks come from.** Worktrees, separate clones or test runners are all the same to stako.
- **No build cache isolation.** Builds are yours to run; stako only pins what a stack runs. Give each checkout its own build directory: two checkouts sharing one, such as a shared `CARGO_TARGET_DIR`, can pin each other's builds.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
