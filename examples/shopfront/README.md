# shopfront example

A small stack used by stako's end-to-end tests: Postgres and Redis in Docker Compose, a migration task, and two tiny Rust programs, `shopfront-api` and `shopfront-worker`.

> The Rust programs and SQL migrations are added in workstream W0 (see [the design doc](../../docs/design.md#work-plan)). Until then this manifest is a reference only.

It needs only Rust and Docker: health checks and migrations run their Postgres tools inside the container.
