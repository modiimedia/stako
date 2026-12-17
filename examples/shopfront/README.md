# shopfront example

A small stack used by stako's end-to-end tests and its [validation scenarios](../../docs/design.md#proving-it-works): Postgres and Redis in Docker Compose, a migration task, and two tiny Rust programs, `shopfront-api` and `shopfront-worker`. The API and the worker talk to each other through Redis and Postgres, the way a real stack's background jobs do, so a stack that reached another stack's data would show it.

It needs only Rust and Docker: health checks and migrations run their Postgres tools inside the container.

## The programs

`stako up` in this directory builds both through the manifest's `build` commands, then pins a copy of each into the stack. They land in the workspace's `target/debug/`, which is where `stako.yaml` points its `artifact` paths. If you set `CARGO_TARGET_DIR`, the build lands elsewhere and `up` can't find the artifacts; start the example with `env -u CARGO_TARGET_DIR stako up`. `stako <stack> restart api` rebuilds the API and restarts the stack on the new copy; other stacks keep theirs.

- **`shopfront-api`** listens on `127.0.0.1:$PORT`. `GET /healthz` returns 200 once Postgres is reachable. `POST /items` with a JSON body such as `{"name": "apple"}` inserts a row and pushes its id onto the Redis list `shopfront:jobs`. `GET /items` lists the rows as JSON, with `processed_by` set once a worker has handled them. `GET /version` returns `VERSION` from `src/lib.rs`, so you can tell which build a stack runs.
- **`shopfront-worker`** connects to Postgres and Redis and prints `worker ready`. It then takes ids off `shopfront:jobs`, sets each row's `processed_by` to its stack's name (`$STAKO_STACK`), and prints `processed item <id>`, until it gets `SIGTERM` or `SIGINT`.
- **`shopfront-bench`** isn't a service: `stako <stack> exec -- target/debug/shopfront-bench [REQUESTS]` sends `GET /items` to the stack's `$API_URL` and prints the median and 95th percentile latency as JSON.

Both read `DATABASE_URL` and `REDIS_URL`, and the API also reads `PORT`. They have no defaults: a missing variable stops the program with an error, so a stack can never quietly use another stack's address.

The migration in `migrations/001_init.sql` creates the `items` table. Compose mounts the directory into the Postgres container, and the manifest's `migrate` task runs it there with `psql`.

## Tests against a stack

`tests/stack.rs` holds tests that need a stack: each checks that it starts with an empty database and an empty Redis, writes to them, and checks again two seconds later, so tests sharing a database or Redis fail. They are ignored by plain `cargo test`. Run them with the `test` profile:

```bash
stako run --profile test -- cargo test -p shopfront --test stack -- --ignored
```

## Validation scenarios

`cargo xtask scenarios` runs the scenarios from the design document against this example with the real `stako` binary, in a temporary `STAKO_HOME`: two agents and a person, two checkouts compared, four parallel throwaway stacks, a killed supervisor, ownership, rebuilds, and capturing `up --json`. It needs Docker, but not the usual ports: the first scenario's default stack runs from a copy of this example that declares 14000, 15432 and 16379 instead of 4000, 5432 and 6379, so a local Postgres or Redis can keep running. Copied checkouts build into their own `target` directory under the scenarios' temporary directory, so the repository's `target` only ever holds builds of its own source. `cargo xtask scenarios 3 6` runs only those scenarios. It ends with the measurements it took.
