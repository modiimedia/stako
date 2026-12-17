# Contributing to stako

stako is at an early stage. The plan, including what is in and out of scope for v0.1, is in [docs/design.md](docs/design.md). For anything larger than a small fix, open an issue first so we can agree on the approach.

## Building and testing

You need a stable Rust toolchain; `rust-toolchain.toml` selects it, along with rustfmt and clippy. The example stack in `examples/shopfront` also needs Docker.

```bash
cargo build --workspace
cargo test --workspace
```

## Checks

Pull requests must pass these, on Linux and macOS:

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

Rust, TOML, YAML and shell files contain no comments. Explain code through names, types, tests and the docs instead. The exceptions, and how the check works, are described in [AGENTS.md](AGENTS.md#no-comments-in-source-files). To remove comments from the files you changed, run:

```bash
cargo xtask comments --strip --diff
```

## License

stako is licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT license](LICENSE-MIT), at your option. Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
