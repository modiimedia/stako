# shopfront example

A small stack used by stako's end-to-end tests: Postgres and Redis in Docker Compose, a migration task, and two tiny Rust programs, `shopfront-api` and `shopfront-worker`.

It needs only Rust and Docker: health checks and migrations run their Postgres tools inside the container.

## The programs

`stako up` in this directory builds both through the manifest's `build` commands, then pins a copy of each into the stack. They land in the workspace's `target/debug/`, which is where `stako.yaml` points its `artifact` paths. `stako <stack> restart api` rebuilds the API and restarts the stack on the new copy; other stacks keep theirs.

- **`shopfront-api`** listens on `127.0.0.1:$PORT`. `GET /healthz` returns 200 once Postgres is reachable. `POST /items` with a JSON body such as `{"name": "apple"}` inserts a row, and `GET /items` lists the rows as JSON.
- **`shopfront-worker`** connects to Postgres and pings Redis, prints `worker ready`, then waits until it gets `SIGTERM` or `SIGINT`.

Both read `DATABASE_URL` and `REDIS_URL`, and the API also reads `PORT`. They have no defaults: a missing variable stops the program with an error, so a stack can never quietly use another stack's address.

The migration in `migrations/001_init.sql` creates the `items` table. Compose mounts the directory into the Postgres container, and the manifest's `migrate` task runs it there with `psql`.
