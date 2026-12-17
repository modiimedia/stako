# Notes for coding agents

stako runs many isolated copies of a dev stack on one machine, each with its own ports, data, containers, processes and logs. Everything a stack uses is derived from one manifest, `stako.yaml`.

## Where things are

- [`docs/design.md`](docs/design.md) is the plan: architecture, decisions, work plan and status. Read the section for your workstream before you start, and follow it. If the plan looks wrong, say so in your pull request instead of quietly doing something else.
- [`docs/manifest.md`](docs/manifest.md) is the schema for `stako.yaml`.
- [`docs/internals/`](docs/internals/) describes each crate's public API, for the crates that build on it.

| Path | What it holds |
|---|---|
| `crates/stako-manifest` | Manifest types, YAML loading, validation, templates |
| `crates/stako-state` | State paths, the registry and its locks, port allocation, stack directories |
| `crates/stako-supervisor` | The driver trait, run and Compose drivers, health checks, ordering, logs, socket API |
| `crates/stako-cli` | The `stako` binary: argument parsing, commands, output |
| `xtask` | Repository tooling, run as `cargo xtask <task>`: the comment checker and the validation scenarios |
| `examples/shopfront` | A small runnable stack used by the end-to-end tests |

## Before you push

Run all of these from the repository root. CI runs the same checks on Linux and macOS.

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask comments
```

Changes to the supervisor, the CLI or `examples/shopfront` should also pass the validation scenarios. They need Docker and the free ports 4000, 5432 and 6379, and CI runs them on Linux:

```bash
cargo xtask scenarios
```

## No comments in source files

Source files contain no comments. Put the reason behind code in a name, a type, a test, or the docs. This covers Rust, TOML, YAML and shell files, including `Cargo.toml` files and CI workflows. Markdown and SQL are not checked.

Allowed:

- a shebang on the first line;
- Rust doc comments on types that derive clap's `Parser`, `Args`, `Subcommand` or `ValueEnum`, or `arri::Arri`, and on their fields and variants, because they become `--help` text and type descriptions;
- one comment directly after a comment containing `stako-allow-comment`, for a choice a person made on purpose.

Never add the `stako-allow-comment` marker to keep comments you wrote.

When `cargo xtask comments` fails, run this and review the result:

```bash
cargo xtask comments --strip --diff
```

`--strip` removes comments instead of reporting them, and `--diff` limits the run to files changed against `origin/master`, including uncommitted and untracked files.
