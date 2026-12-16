# `stako-manifest` internals

This crate turns a `stako.yaml` into everything a stack needs: validated services, the ports to lease, the builds to run, and, once a stack has its facts, a fully resolved description with every template filled in. It doesn't run processes, allocate ports or touch the state directory.

The schema it implements is [`docs/manifest.md`](../manifest.md).

## Loading

| Item | What it is for |
|---|---|
| `Manifest::find(start) -> Result<PathBuf, LoadError>` | Looks for `stako.yaml` in `start` and each parent directory. |
| `Manifest::discover(start) -> Result<Manifest, LoadError>` | `find`, then `load`. What most commands call. |
| `Manifest::load(path) -> Result<Manifest, LoadError>` | Reads, parses and validates one file. Use it for a stack's manifest snapshot too. |
| `Manifest::parse(source, path) -> Result<Manifest, LoadError>` | The same from a string; `path` is only used in errors and for `dir()`. `restart` parses a stack's snapshot with the original manifest path, so `builds()` runs in, and resolves artifacts against, the source directory. Validation checks `artifact` against `path`'s directory, both as given and with symbolic links resolved. |
| `source() -> &str` | The text that was parsed and validated. `up` writes the stack's snapshot from it. |
| `MANIFEST_FILE` | `"stako.yaml"`. |
| `LoadError` | `NotFound { start }`, `Read { path, source }`, or `Invalid { file, problems }`. Its `Display` prints one line per problem as `file:line: field.path: reason`. |
| `Problem { path, line, message }` | One validation problem. `path` is a field path such as `services.api.after[0]`; `line: Option<u32>` is 1-based. Derives `arri::Arri`, for `stako validate --json`. |

A `Manifest` that exists is valid: every rule in the spec has been checked, and every problem was reported at once. The exceptions: invalid YAML or a duplicate key stops before anything else is checked, and a value of the wrong shape (such as text where a list is expected) is reported on its own, together with any unknown fields, because the rules need a decoded manifest.

## Reading a manifest

| Method | Returns |
|---|---|
| `name()`, `path()`, `dir()` | The manifest's name, its absolute path, and the directory relative paths start from. |
| `service_names()`, `profile_names()` | Sorted names. |
| `uses_compose()` | Whether the manifest has a top-level `compose` section, and so whether stacks get a Compose project. |
| `compose_files()`, `compose_command()` | The Compose files as absolute paths (empty without Compose), and the Compose command as an argument vector (`None` without Compose, `["docker", "compose"]` when the manifest doesn't set one). `stako up` records both in the stack's registry entry, so cleanup works without the manifest. |
| `port_requests() -> Vec<PortRequest>` | Every declared port as `{ service, name, default }`, sorted by service then port name. A request's index is its position inside a stack's port block. `PortRequest::key()` gives the `PortKey` used in `StackFacts::ports`. The `port:` shorthand is the port named `main`. |
| `profile_services(Option<&str>) -> Result<BTreeSet<String>, UnknownProfile>` | The services to start: all of them with `None`, otherwise the profile's services plus everything they depend on through `after`. |
| `builds() -> Vec<Build>` | Each distinct `build` command once, as `{ argv, cwd, targets }`, where each target is `{ service, artifact }` with the artifact's absolute source path. Commands are compared after splitting, so `cargo build` and `[cargo, build]` are one build. |

## Resolving a stack

`Manifest::resolve(&StackFacts, &BTreeSet<String>) -> Result<ResolvedStack, ResolveError>` fills in every template for one stack. The set is the services to start, normally from `profile_services`.

`StackFacts` holds what only the caller knows:

| Field | Meaning |
|---|---|
| `name`, `id`, `dir` | The stack's name, ID and state directory. |
| `manifest_dir` | The source directory. Relative `cwd`, Compose files and `{{ manifest.dir }}` use it, so a manifest loaded from a snapshot still points at the source. |
| `ports: BTreeMap<PortKey, u16>` | A number for every port in `port_requests()`. |
| `platform: Platform` | `Platform::Macos` or `Platform::Linux`; `Platform::current()` gives this machine's. |
| `artifacts: BTreeMap<String, PathBuf>` | Service → its current pinned artifact, for services with `artifact`. |

`ResolvedStack` has:

- `services: BTreeMap<String, ResolvedService>`, for the selected services only. Ports, URLs and `env` values are still resolved for every service, so references to unselected services work and a missing port is an error either way, but only selected services need a pinned artifact;
- `client_env`: the top-level `env` plus the built-in variables, for `exec`, `run` and `env`;
- `compose: Option<ResolvedCompose>` with `project` (`stako-<id>`), absolute `files` and the `command` argv.

`ResolvedService` has `kind`, `driver` (`Driver::Run { argv, cwd }` or `Driver::Compose { service }`), `env` (the full environment: top-level, service, platform block, then built-ins), `url`, `ports` (port name → number), `health`, `after` (service → `Condition`, with list shorthand expanded), `restart`, `stop` (`signal`, `timeout_ms`) and `artifact` (the pinned path, if given). Defaults from the spec are already applied, and the current platform's block is already merged.

`Health` is `{ check, interval_ms, timeout_ms }` (with `interval()` and `timeout()` returning `Duration`), where `check` is one of:

- `Check::Http { url, method, headers, body, expect }`: `url` is absolute, a path having been joined to the service's `url`. `expect` is `Expect::AnySuccess` (any 2xx, the default) or `Expect::Statuses { statuses }`; `Expect::accepts(status)` applies it.
- `Check::Tcp { port }`
- `Check::Cmd { argv, cwd }`: run in the manifest directory with the service's `env`.
- `Check::Log { pattern }`: a regular expression.

All resolved types derive `arri::Arri`, so the supervisor can write them to the stack directory with `arri::json::to_string` and read them back with `arri::json::from_str`, and the CLI can print them. arri has no impls for `PathBuf` or `Duration`, so paths are absolute `String`s and durations are `u32` milliseconds in `*_ms` fields. The enums `Driver`, `Check` and `Expect` are written with a `type` field, such as `{"type":"run","argv":[…],"cwd":"…"}`.

`ResolveError` is only returned for facts that don't match the manifest: `MissingPort`, `MissingArtifact` (a selected service uses `{{ self.artifact }}` but no pinned path was given), `UnknownService` (the selected set names a service the manifest doesn't have), or `InvalidTcpPort` (a `tcp` template that didn't resolve to a port).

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

let stack = manifest.resolve(
    &StackFacts {
        name: "shopfront-x1y2".into(),
        id: "ab12cd34".into(),
        dir: "/home/me/.local/state/stako/stacks/ab12cd34".into(),
        manifest_dir: manifest.dir().to_path_buf(),
        ports,
        platform: Platform::current(),
        artifacts: BTreeMap::new(),
    },
    &to_start,
)?;

for (name, service) in &stack.services {
    println!("{name}: {:?} after {:?}", service.driver, service.after);
}
```

## Layout

| File | Holds |
|---|---|
| `yaml.rs` | Parsing with `saphyr` into a small tree that keeps line numbers, the YAML 1.2 core-schema null rule, duplicate-key reporting, and mapping field paths to lines. |
| `decoder.rs` | An `arri::Decoder` over that tree. Scalars are read as written, so text fields keep `yes` or `0755` unchanged. |
| `spec.rs` | The arri types for the YAML, with hand-written `Decode` impls for the shorthand forms. Crate-private. |
| `unknown.rs` | A separate pass over the tree that reports every unknown field, platform blocks included. |
| `load.rs` | Finding and reading the file, and running the passes above, decoding and validation. |
| `validate.rs`, `graph.rs` | Every validation rule, and cycle finding for `after` and templates. |
| `template.rs` | Parsing `{{ … }}`, and splitting string commands with templates kept whole. |
| `resolve.rs` | Resolution and the resolved types. |
| `manifest.rs` | The `Manifest` type. |
