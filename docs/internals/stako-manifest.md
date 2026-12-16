# `stako-manifest` internals

This crate turns a `stako.yaml` into everything a stack needs: validated services, the ports to lease, the builds to run, and, once a stack has its facts, a fully resolved description with every template filled in. It doesn't run processes, allocate ports or touch the state directory.

The schema it implements is [`docs/manifest.md`](../manifest.md).

## Loading

| Item | What it is for |
|---|---|
| `Manifest::find(start) -> Result<PathBuf, LoadError>` | Looks for `stako.yaml` in `start` and each parent directory. |
| `Manifest::discover(start) -> Result<Manifest, LoadError>` | `find`, then `load`. What most commands call. |
| `Manifest::load(path) -> Result<Manifest, LoadError>` | Reads, parses and validates one file. Use it for a stack's manifest snapshot too. |
| `Manifest::parse(source, path) -> Result<Manifest, LoadError>` | The same from a string; `path` is only used in errors and for `dir()`. |
| `MANIFEST_FILE` | `"stako.yaml"`. |
| `LoadError` | `NotFound { start }`, `Read { path, source }`, or `Invalid { file, problems }`. Its `Display` prints one line per problem as `file:line: field.path: reason`. |
| `Problem { path, line, message }` | One validation problem. `path` is a field path such as `services.api.after[0]`; `line` is 1-based. Serializable, for `stako validate --json`. |

A `Manifest` that exists is valid: every rule in the spec has been checked, and every problem was reported at once (apart from a wrong value type, which stops parsing).

## Reading a manifest

| Method | Returns |
|---|---|
| `name()`, `path()`, `dir()` | The manifest's name, its absolute path, and the directory relative paths start from. |
| `service_names()`, `profile_names()` | Sorted names. |
| `uses_compose()` | Whether the manifest has a top-level `compose` section, and so whether stacks get a Compose project. |
| `port_requests() -> Vec<PortRequest>` | Every declared port as `{ service, name, default }`, sorted by service then port name. A request's index is its position inside a stack's port block. `PortRequest::key()` gives the `PortKey` used in `StackFacts::ports`. The `port:` shorthand is the port named `main`. |
| `profile_services(Option<&str>) -> Result<BTreeSet<String>, UnknownProfile>` | The services to start: all of them with `None`, otherwise the profile's services plus everything they depend on through `after`. |
| `builds() -> Vec<Build>` | Each distinct `build` command once, as `{ argv, cwd, targets }`, where each target is `{ service, artifact }` with the artifact's absolute source path. Commands are compared after splitting, so `cargo build` and `[cargo, build]` are one build. |

## Resolving a stack

`Manifest::resolve(&StackFacts) -> Result<ResolvedStack, ResolveError>` fills in every template for one stack.

`StackFacts` holds what only the caller knows:

| Field | Meaning |
|---|---|
| `name`, `id`, `dir` | The stack's name, ID and state directory. |
| `manifest_dir` | The source directory. Relative `cwd`, Compose files and `{{ manifest.dir }}` use it, so a manifest loaded from a snapshot still points at the source. |
| `ports: BTreeMap<PortKey, u16>` | A number for every port in `port_requests()`. |
| `platform: Platform` | `Platform::Macos` or `Platform::Linux`; `Platform::current()` gives this machine's. |
| `artifacts: BTreeMap<String, PathBuf>` | Service → its current pinned artifact, for services with `artifact`. |

`ResolvedStack` has:

- `services: BTreeMap<String, ResolvedService>`, for **every** service, whether or not a profile starts it;
- `client_env`: the top-level `env` plus the built-in variables, for `exec`, `run` and `env`;
- `compose: Option<ResolvedCompose>` with `project` (`stako-<id>`), absolute `files` and the `command` argv.

`ResolvedService` has `kind`, `driver` (`Driver::Run { argv, cwd }` or `Driver::Compose { service }`), `env` (the full environment: top-level, service, platform block, then built-ins), `url`, `ports` (port name → number), `health`, `after` (service → `Condition`, with list shorthand expanded), `restart`, `stop` (`signal`, `timeout`) and `artifact` (the pinned path, if given). Defaults from the spec are already applied, and the current platform's block is already merged.

`Health` is `{ check, interval, timeout }`, where `check` is one of:

- `Check::Http { url, method, headers, body, expect }`: `url` is absolute, a path having been joined to the service's `url`. `Expect::accepts(status)` applies the `expect` rule, any 2xx by default.
- `Check::Tcp { port }`
- `Check::Cmd { argv, cwd }`: run in the manifest directory with the service's `env`.
- `Check::Log { pattern }`: a regular expression.

All resolved types implement `Serialize` and `Deserialize`, so the supervisor can write them to the stack directory and the CLI can print them. Durations are written as `*_ms` integers.

`ResolveError` is only returned for facts that don't match the manifest: `MissingPort`, `MissingArtifact` (a service uses `{{ self.artifact }}` but no pinned path was given), or `InvalidTcpPort` (a `tcp` template that didn't resolve to a port).

## Schema

`json_schema() -> serde_json::Value` returns the manifest's JSON Schema (draft 2020-12), for `stako schema`. Field descriptions come from the doc comments in `src/spec.rs`, so keep them in step with `docs/manifest.md`.

## Example

```rust
use std::collections::BTreeMap;
use stako_manifest::{Manifest, Platform, StackFacts};

let manifest = Manifest::discover(&std::env::current_dir()?)?;

let requests = manifest.port_requests();
let first_port = 20000;
let ports = requests
    .iter()
    .enumerate()
    .map(|(position, request)| (request.key(), first_port + position as u16))
    .collect();

let to_start = manifest.profile_services(Some("test"))?;

let stack = manifest.resolve(&StackFacts {
    name: "shopfront-x1y2".into(),
    id: "ab12cd34".into(),
    dir: "/home/me/.local/state/stako/stacks/ab12cd34".into(),
    manifest_dir: manifest.dir().to_path_buf(),
    ports,
    platform: Platform::current(),
    artifacts: BTreeMap::new(),
})?;

for name in &to_start {
    let service = &stack.services[name];
    println!("{name}: {:?} after {:?}", service.driver, service.after);
}
```

## Layout

| File | Holds |
|---|---|
| `spec.rs` | The serde and schemars types for the YAML, with the shorthand forms. Crate-private. |
| `load.rs`, `lines.rs` | Reading and parsing, unknown-field collection, and mapping field paths to line numbers. |
| `validate.rs`, `graph.rs` | Every validation rule, and cycle finding for `after` and templates. |
| `template.rs` | Parsing `{{ … }}`, and splitting string commands with templates kept whole. |
| `resolve.rs` | Resolution and the resolved types. |
| `manifest.rs` | The `Manifest` type. |
