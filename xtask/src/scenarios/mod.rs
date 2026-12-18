mod world;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use stako_cli::output::{PruneOutput, RemovalReason, UpOutput};
use stako_state::StackState;

use world::{
    Owner, Result, World, checkout_target, compose_containers, compose_networks, compose_volumes,
    container_memory_kib, copy_checkout, docker_lines, ensure, eventually, executable_of, http,
    process_exists, resident_kib, run_tool, spawn_capturing, wait_capturing,
};

pub const USAGE: &str = "usage: cargo xtask scenarios [NUMBER...]

Runs the v0.1 validation scenarios from docs/design.md against examples/shopfront,
with the real stako binary, Docker and a temporary STAKO_HOME. With numbers, runs
only those scenarios. Prints the measurements at the end.

The default stack of scenario 1 runs from a copy of the example whose declared
ports are 14000, 15432 and 16379, so the usual 4000, 5432 and 6379 can stay in
use. Copied checkouts build into their own shared target directory, never the
repository's.";

const DEFAULT_PORTS: [(u16, u16); 3] = [(4000, 14000), (5432, 15432), (6379, 16379)];

type Scenario = fn(&mut World) -> Result;

const SCENARIOS: [(&str, Scenario); 7] = [
    ("Two agents and a person", two_agents_and_a_person),
    ("Comparing two checkouts", comparing_two_checkouts),
    ("Parallel throwaway stacks", parallel_throwaway_stacks),
    ("Crash and cleanup", crash_and_cleanup),
    ("Protection", protection),
    ("Rebuilds", rebuilds),
    ("Agents capturing output", agents_capturing_output),
];

pub fn main(args: &[String]) -> ExitCode {
    let mut chosen = BTreeSet::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            number => match number.parse::<usize>() {
                Ok(n) if (1..=SCENARIOS.len()).contains(&n) => {
                    chosen.insert(n);
                }
                _ => {
                    eprintln!("error: no scenario {number:?}\n\n{USAGE}");
                    return ExitCode::from(2);
                }
            },
        }
    }
    if chosen.is_empty() {
        chosen.extend(1..=SCENARIOS.len());
    }
    let mut world = match prepare() {
        Ok(world) => world,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut failed = Vec::new();
    for number in chosen {
        let (title, scenario) = SCENARIOS[number - 1];
        println!("\n{number}. {title}");
        let started = Instant::now();
        match scenario(&mut world) {
            Ok(()) => println!("   PASS ({:.1}s)", started.elapsed().as_secs_f64()),
            Err(error) => {
                println!("   FAIL: {}", error.replace('\n', "\n         "));
                failed.push(number);
                world.remove_every_stack();
            }
        }
    }
    world.remove_every_stack();
    let _ = std::fs::remove_dir_all(&world.scratch);
    println!(
        "\nMeasurements ({} {}):",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    for (name, value) in &world.measurements {
        println!("  {name}: {value}");
    }
    if failed.is_empty() {
        println!("\nAll scenarios passed.");
        ExitCode::SUCCESS
    } else {
        println!("\nFailed: {failed:?}");
        ExitCode::FAILURE
    }
}

fn prepare() -> Result<World> {
    let root = crate::files::repo_root()?;
    for args in [&["info"][..], &["compose", "version"][..]] {
        run_tool("docker", args).map_err(|error| {
            format!(
                "the scenarios need Docker with Compose v2, and `docker {}` failed: {error}",
                args.join(" ")
            )
        })?;
    }
    println!("Building stako and the shopfront example...");
    for args in [
        &[
            "build",
            "-q",
            "-p",
            "stako-cli",
            "-p",
            "shopfront",
            "--bins",
        ][..],
        &[
            "test",
            "-q",
            "-p",
            "shopfront",
            "--test",
            "stack",
            "--no-run",
        ][..],
    ] {
        let status = Command::new(cargo())
            .args(args)
            .current_dir(&root)
            .env("CARGO_TARGET_DIR", checkout_target(&root))
            .status()
            .map_err(|error| format!("cannot run cargo: {error}"))?;
        ensure(status.success(), || {
            format!("cargo {} failed", args.join(" "))
        })?;
    }
    let scratch = std::env::temp_dir().join(format!("stako-scenarios-{}", std::process::id()));
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).map_err(|error| error.to_string())?;
    let scratch = scratch.canonicalize().map_err(|error| error.to_string())?;
    Ok(World {
        stako: checkout_target(&root).join("debug/stako"),
        home: scratch.join("home"),
        copies_target: scratch.join("target"),
        scratch,
        root,
        measurements: Vec::new(),
    })
}

fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

fn build_example(checkout: &Path) -> Result {
    let status = Command::new(cargo())
        .args(["build", "-q", "-p", "shopfront", "--bins"])
        .current_dir(checkout)
        .env("CARGO_TARGET_DIR", checkout_target(checkout))
        .status()
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    ensure(status.success(), || {
        format!("cargo build failed in {}", checkout.display())
    })
}

fn move_declared_ports(checkout: &Path) -> Result {
    let manifest = checkout.join("examples/shopfront/stako.yaml");
    let mut text = std::fs::read_to_string(&manifest).map_err(|error| error.to_string())?;
    for (usual, moved) in DEFAULT_PORTS {
        let line = format!("    port: {usual}\n");
        ensure(text.matches(&line).count() == 1, || {
            format!("shopfront's stako.yaml should declare port {usual} once")
        })?;
        text = text.replace(&line, &format!("    port: {moved}\n"));
    }
    std::fs::write(&manifest, text).map_err(|error| error.to_string())
}

fn api_url(up: &UpOutput) -> Result<String> {
    up.env
        .get("API_URL")
        .cloned()
        .ok_or_else(|| format!("stack {} has no API_URL", up.name))
}

struct Item {
    name: String,
    processed_by: Option<String>,
}

fn field<'a>(object: &'a str, name: &str) -> Option<&'a str> {
    let start = object.find(&format!("\"{name}\":"))? + name.len() + 3;
    let rest = &object[start..];
    if let Some(quoted) = rest.strip_prefix('"') {
        quoted.split('"').next()
    } else {
        rest.split([',', '}']).next()
    }
}

fn items(api: &str) -> Result<Vec<Item>> {
    let response = http(api, "GET", "/items", None)?;
    ensure(response.status == 200, || {
        format!("GET /items answered {}: {}", response.status, response.body)
    })?;
    let body = response.body.trim();
    let inner = body.trim_start_matches('[').trim_end_matches(']');
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    inner
        .split("},{")
        .map(|object| {
            let name = field(object, "name").ok_or_else(|| format!("no name in {object}"))?;
            let processed_by = match field(object, "processed_by") {
                Some("null") | None => None,
                Some(stack) => Some(stack.to_owned()),
            };
            Ok(Item {
                name: name.to_owned(),
                processed_by,
            })
        })
        .collect()
}

fn add_items(api: &str, prefix: &str, count: usize) -> Result {
    for n in 0..count {
        let body = format!("{{\"name\":\"{prefix}-{n}\"}}");
        let response = http(api, "POST", "/items", Some(&body))?;
        ensure(response.status == 201, || {
            format!(
                "POST /items answered {}: {}",
                response.status, response.body
            )
        })?;
    }
    Ok(())
}

fn version(api: &str) -> Result<String> {
    let response = http(api, "GET", "/version", None)?;
    ensure(response.status == 200, || {
        format!("GET /version answered {}", response.status)
    })?;
    Ok(response.body.trim().to_owned())
}

fn service_pid(world: &World, stack: &str, service: &str) -> Result<u32> {
    world
        .status(stack)?
        .services
        .into_iter()
        .find(|status| status.name == service)
        .and_then(|status| status.pid)
        .ok_or_else(|| format!("{stack} has no running {service}"))
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

fn two_agents_and_a_person(world: &mut World) -> Result {
    let dir = world.scratch.join("default-ports");
    let _ = std::fs::remove_dir_all(&dir);
    copy_checkout(&world.root, &dir, &world.copies_target)?;
    move_declared_ports(&dir)?;
    build_example(&dir)?;
    let shop = dir.join("examples/shopfront");
    let started = Instant::now();
    let (person, _) = world.up_in(
        Owner::Person,
        &shop,
        &[
            "--default-ports",
            "--name",
            "person",
            "--purpose",
            "day-to-day work",
        ],
    )?;
    let expected: BTreeSet<u16> = DEFAULT_PORTS.iter().map(|(_, moved)| *moved).collect();
    world.record(
        "full stack, up to ready",
        format!("{:.1}s", started.elapsed().as_secs_f64()),
    );
    let declared: BTreeSet<u16> = person.ports.iter().map(|port| port.port).collect();
    ensure(declared == expected, || {
        format!("the default stack should use the declared ports, got {declared:?}")
    })?;
    let (a, _) = world.up_in(
        Owner::Named("agent-a"),
        &shop,
        &["--name", "agent-a", "--purpose", "fix the checkout bug"],
    )?;
    let (b, _) = world.up_in(
        Owner::Named("agent-b"),
        &shop,
        &[
            "--name",
            "agent-b",
            "--purpose",
            "add search",
            "-l",
            "ticket=SHOP-12",
        ],
    )?;
    let stacks = [&person, &a, &b];

    let mut seen_ports = BTreeSet::new();
    for stack in stacks {
        for port in &stack.ports {
            ensure(seen_ports.insert(port.port), || {
                format!("port {} is used by two stacks", port.port)
            })?;
        }
    }

    for stack in stacks {
        add_items(&api_url(stack)?, &stack.name, 5)?;
    }
    for stack in stacks {
        let api = api_url(stack)?;
        let processed = eventually(Duration::from_secs(20), || {
            Ok(items(&api)?.iter().all(|item| item.processed_by.is_some()))
        })?;
        ensure(processed, || {
            format!("{}'s worker never processed its items", stack.name)
        })?;
        let found = items(&api)?;
        ensure(found.len() == 5, || {
            format!(
                "{} sees {} items instead of its own 5",
                stack.name,
                found.len()
            )
        })?;
        for item in &found {
            ensure(item.name.starts_with(&format!("{}-", stack.name)), || {
                format!(
                    "{} sees {}, which another stack wrote",
                    stack.name, item.name
                )
            })?;
            ensure(
                item.processed_by.as_deref() == Some(stack.name.as_str()),
                || {
                    format!(
                        "{}'s item {} was processed by {:?}",
                        stack.name, item.name, item.processed_by
                    )
                },
            )?;
        }
        let logs = world
            .stako(Owner::Person, &[&stack.name, "logs", "worker", "--all"])?
            .ok("stako logs worker")?;
        let processed_lines = logs.stdout.matches("processed item").count();
        ensure(processed_lines == 5, || {
            format!(
                "{}'s worker log has {processed_lines} processed items, not 5",
                stack.name
            )
        })?;
    }

    let mut binaries = BTreeSet::new();
    let mut containers = BTreeSet::new();
    for stack in stacks {
        let exe = canonical(&executable_of(service_pid(world, &stack.name, "api")?)?);
        ensure(exe.starts_with(canonical(Path::new(&stack.dir))), || {
            format!(
                "{}'s api runs {}, outside its stack directory",
                stack.name,
                exe.display()
            )
        })?;
        ensure(binaries.insert(exe.clone()), || {
            format!("two stacks run the same binary {}", exe.display())
        })?;
        let own = compose_containers(&stack.id)?;
        ensure(own.len() == 2, || {
            format!("{} has {} containers, not 2", stack.name, own.len())
        })?;
        ensure(own.iter().all(|id| containers.insert(id.clone())), || {
            "two stacks share a container".to_owned()
        })?;
    }

    let mine = world
        .stako(Owner::Named("agent-a"), &["ls", "--mine", "--json"])?
        .ok("stako ls --mine")?
        .json::<stako_cli::output::StackList>("stako ls --mine --json")?;
    let names: Vec<_> = mine
        .stacks
        .iter()
        .map(|stack| stack.name.as_str())
        .collect();
    ensure(names == ["agent-a"], || {
        format!("agent-a's `ls --mine` shows {names:?}")
    })?;

    let status = world.status("agent-a")?;
    let mut pids: Vec<u32> = status
        .services
        .iter()
        .filter_map(|service| service.pid)
        .collect();
    pids.extend(status.supervisor_pid);
    let host = resident_kib(&pids);
    let containers = container_memory_kib(&a.id)?;
    world.record(
        "memory per stack (processes + containers)",
        format!(
            "{:.0} MiB ({:.0} MiB processes, {:.0} MiB containers)",
            (host + containers) as f64 / 1024.0,
            host as f64 / 1024.0,
            containers as f64 / 1024.0
        ),
    );

    world.down(Owner::Person, "person")?;
    world.down(Owner::Named("agent-a"), "agent-a")?;
    world.down(Owner::Named("agent-b"), "agent-b")?;
    for stack in stacks {
        ensure(compose_volumes(&stack.id)?.is_empty(), || {
            format!("{}'s volumes survived `down`", stack.name)
        })?;
        ensure(compose_networks(&stack.id)?.is_empty(), || {
            format!("{}'s network survived `down`", stack.name)
        })?;
    }
    Ok(())
}

fn set_version(checkout: &Path, version: &str) -> Result {
    let lib = checkout.join("examples/shopfront/src/lib.rs");
    let source = std::fs::read_to_string(&lib).map_err(|error| error.to_string())?;
    let start = source
        .find("pub const VERSION: &str = \"")
        .ok_or("shopfront has no VERSION constant")?;
    let end = start + source[start..].find(";\n").ok_or("bad VERSION line")?;
    let changed = format!(
        "{}pub const VERSION: &str = \"{version}\"{}",
        &source[..start],
        &source[end..]
    );
    std::fs::write(&lib, changed).map_err(|error| error.to_string())
}

fn checkouts(world: &World, names: [&str; 2]) -> Result<[PathBuf; 2]> {
    let make = |name: &str| -> Result<PathBuf> {
        let dir = world.scratch.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        copy_checkout(&world.root, &dir, &world.copies_target)?;
        Ok(dir)
    };
    Ok([make(names[0])?, make(names[1])?])
}

fn comparing_two_checkouts(world: &mut World) -> Result {
    let [base, changed] = checkouts(world, ["base", "changed"])?;
    let shop = |checkout: &Path| checkout.join("examples/shopfront");
    let (base_stack, _) = world.up_in(Owner::Named("bench"), &shop(&base), &["--name", "base"])?;
    set_version(&changed, "changed")?;
    let (changed_stack, _) = world.up_in(
        Owner::Named("bench"),
        &shop(&changed),
        &["--name", "changed"],
    )?;
    let base_version = version(&api_url(&base_stack)?)?;
    let changed_version = version(&api_url(&changed_stack)?)?;
    ensure(
        base_version != changed_version && changed_version == "changed",
        || format!("the stacks report versions {base_version:?} and {changed_version:?}"),
    )?;
    let bench = world.root.join("target/debug/shopfront-bench");
    let bench = bench.to_string_lossy();
    for name in ["base", "changed"] {
        let ran = world
            .stako(Owner::Named("bench"), &[name, "exec", "--", &bench, "200"])?
            .ok(&format!("stako {name} exec -- shopfront-bench"))?;
        world.record(
            &format!("GET /items x200 on {name}"),
            ran.stdout.trim().to_owned(),
        );
    }
    world.down(Owner::Named("bench"), "base")?;
    world.down(Owner::Named("bench"), "changed")
}

fn stako_projects() -> Result<BTreeSet<String>> {
    let containers = docker_lines(&[
        "ps",
        "-a",
        "--filter",
        "label=com.docker.compose.project",
        "--format",
        "{{.Label \"com.docker.compose.project\"}}",
    ])?;
    let volumes = docker_lines(&[
        "volume",
        "ls",
        "--filter",
        "label=com.docker.compose.project",
        "--format",
        "{{.Label \"com.docker.compose.project\"}}",
    ])?;
    let networks = docker_lines(&[
        "network",
        "ls",
        "--filter",
        "label=com.docker.compose.project",
        "--format",
        "{{.Label \"com.docker.compose.project\"}}",
    ])?;
    Ok(containers
        .into_iter()
        .chain(volumes)
        .chain(networks)
        .filter(|project| project.starts_with("stako-"))
        .collect())
}

fn parallel_throwaway_stacks(world: &mut World) -> Result {
    let before = stako_projects()?;
    let (up, took) = world.up_in(
        Owner::Named("tests"),
        &world.shopfront(),
        &["--profile", "test"],
    )?;
    world.record(
        "test profile, up to ready",
        format!("{:.1}s", took.as_secs_f64()),
    );
    world.down(Owner::Named("tests"), &up.name)?;

    let started_runs = Instant::now();
    let mut children = Vec::new();
    for n in 0..4 {
        let owner = format!("runner-{n}");
        let purpose = format!("parallel test run {n}");
        let command = world.command(
            Owner::Named(&owner),
            &world.shopfront(),
            &[
                "run",
                "--profile",
                "test",
                "--purpose",
                &purpose,
                "--",
                "cargo",
                "test",
                "-q",
                "-p",
                "shopfront",
                "--test",
                "stack",
                "--",
                "--ignored",
            ],
        );
        children.push(spawn_capturing(command)?);
    }
    for (n, child) in children.into_iter().enumerate() {
        let ran = wait_capturing(child, Duration::from_secs(600))
            .map_err(|error| format!("run {n}: {error}"))?;
        ran.ok(&format!("stako run #{n} -- cargo test"))?;
    }
    world.record(
        "4 parallel `stako run --profile test -- cargo test`",
        format!("{:.1}s", started_runs.elapsed().as_secs_f64()),
    );
    let left = world.list()?;
    ensure(left.is_empty(), || {
        format!("{} stacks were left behind", left.len())
    })?;
    let after = stako_projects()?;
    let leaked: Vec<_> = after.difference(&before).collect();
    ensure(leaked.is_empty(), || {
        format!("Compose projects left behind: {leaked:?}")
    })
}

fn crash_and_cleanup(world: &mut World) -> Result {
    let up = world.up(
        Owner::Person,
        &["--name", "doomed", "--purpose", "crash test"],
    )?;
    let status = world.status("doomed")?;
    let supervisor = status
        .supervisor_pid
        .ok_or("doomed has no supervisor pid")?;
    let services: Vec<u32> = status
        .services
        .iter()
        .filter_map(|service| service.pid)
        .collect();
    ensure(compose_containers(&up.id)?.len() == 2, || {
        "doomed should have 2 containers".to_owned()
    })?;
    run_tool("kill", ["-KILL", &supervisor.to_string()])?;

    let crashed = eventually(Duration::from_secs(10), || {
        Ok(world
            .list()?
            .iter()
            .any(|stack| stack.name == "doomed" && stack.state == StackState::Crashed))
    })?;
    ensure(crashed, || {
        "`stako ls` never showed doomed as crashed".to_owned()
    })?;

    let ran = world
        .stako(Owner::Person, &["prune", "--json"])?
        .ok("stako prune")?;
    let pruned: PruneOutput = ran.json("stako prune --json")?;
    let removed = pruned
        .stacks
        .iter()
        .find(|stack| stack.name == "doomed")
        .ok_or("prune didn't mention doomed")?;
    ensure(
        removed.removed && removed.reason == RemovalReason::Crashed,
        || format!("prune reported {removed:?}"),
    )?;
    let gone = eventually(Duration::from_secs(10), || {
        Ok(services.iter().all(|pid| !process_exists(*pid)))
    })?;
    ensure(gone, || {
        "the crashed stack's processes survived prune".to_owned()
    })?;
    ensure(compose_containers(&up.id)?.is_empty(), || {
        "containers survived prune".to_owned()
    })?;
    ensure(compose_volumes(&up.id)?.is_empty(), || {
        "volumes survived prune".to_owned()
    })?;
    ensure(compose_networks(&up.id)?.is_empty(), || {
        "the network survived prune".to_owned()
    })?;
    ensure(world.list()?.is_empty(), || {
        "doomed is still listed".to_owned()
    })
}

fn protection(world: &mut World) -> Result {
    let alice = Owner::Named("alice");
    let bob = Owner::Named("bob");
    world.up(
        alice,
        &["--name", "alices", "--purpose", "profiling the importer"],
    )?;

    let denied = world.stako(bob, &["alices", "down"])?;
    ensure(denied.code == 4, || {
        format!(
            "bob's `down` on alice's stack exited {}: {}",
            denied.code, denied.stderr
        )
    })?;
    ensure(
        denied.stderr.contains("alice") && denied.stderr.contains("profiling the importer"),
        || {
            format!(
                "the error should name the owner and purpose: {}",
                denied.stderr
            )
        },
    )?;
    let restart = world.stako(bob, &["alices", "restart", "api", "--no-rebuild"])?;
    ensure(restart.code == 4, || {
        format!("bob's `restart` on alice's stack exited {}", restart.code)
    })?;

    let ran = world
        .stako(bob, &["prune", "--idle", "0s", "--json"])?
        .ok("stako prune --idle 0s")?;
    let pruned: PruneOutput = ran.json("stako prune --json")?;
    ensure(
        pruned.stacks.iter().all(|stack| stack.name != "alices"),
        || "bob's prune touched alice's stack".to_owned(),
    )?;
    ensure(
        world
            .list()?
            .iter()
            .any(|stack| stack.name == "alices" && stack.state == StackState::Running),
        || "alice's stack should still be running".to_owned(),
    )?;
    world.down(alice, "alices")
}

fn rebuilds(world: &mut World) -> Result {
    let [one, two] = checkouts(world, ["one", "two"])?;
    let shop = |checkout: &Path| checkout.join("examples/shopfront");
    let dev = Owner::Named("dev");
    let (first, _) = world.up_in(dev, &shop(&one), &["--name", "one"])?;
    let (second, _) = world.up_in(dev, &shop(&two), &["--name", "two"])?;
    let (one_api, two_api) = (api_url(&first)?, api_url(&second)?);
    let one_pid = service_pid(world, "one", "api")?;
    let one_exe = executable_of(one_pid)?;

    set_version(&two, "2")?;
    world
        .stako_in(dev, &shop(&two), &["two", "restart", "api"])?
        .ok("stako two restart api")?;
    ensure(version(&two_api)? == "2", || {
        "two doesn't run the new code".to_owned()
    })?;
    ensure(version(&one_api)? == "1", || {
        "one picked up two's code".to_owned()
    })?;
    ensure(service_pid(world, "one", "api")? == one_pid, || {
        "one's api was restarted".to_owned()
    })?;
    ensure(executable_of(one_pid)? == one_exe, || {
        "one's binary changed".to_owned()
    })?;

    let rebuilt = service_pid(world, "two", "api")?;
    run_tool("kill", ["-KILL", &rebuilt.to_string()])?;
    let restarted = eventually(Duration::from_secs(20), || {
        Ok(
            service_pid(world, "two", "api").is_ok_and(|pid| pid != rebuilt)
                && version(&two_api).is_ok_and(|version| version == "2"),
        )
    })?;
    ensure(restarted, || {
        "two's api didn't come back on its new copy after a crash".to_owned()
    })?;
    ensure(version(&one_api)? == "1", || {
        "one changed after two's crash restart".to_owned()
    })?;

    let running = service_pid(world, "two", "api")?;
    let lib = two.join("examples/shopfront/src/lib.rs");
    let good = std::fs::read_to_string(&lib).map_err(|error| error.to_string())?;
    std::fs::write(&lib, format!("{good}\nthis does not compile\n"))
        .map_err(|error| error.to_string())?;
    let broken = world.stako_in(dev, &shop(&two), &["two", "restart", "api"])?;
    ensure(broken.code == 1, || {
        format!("a broken build's restart exited {}", broken.code)
    })?;
    ensure(service_pid(world, "two", "api")? == running, || {
        "a broken build stopped the running service".to_owned()
    })?;
    ensure(version(&two_api)? == "2", || {
        "a broken build changed what runs".to_owned()
    })?;

    std::fs::write(&lib, good).map_err(|error| error.to_string())?;
    set_version(&two, "3")?;
    world
        .stako_in(dev, &shop(&two), &["two", "restart", "api", "--no-rebuild"])?
        .ok("stako two restart api --no-rebuild")?;
    ensure(version(&two_api)? == "2", || {
        "--no-rebuild rebuilt".to_owned()
    })?;

    world.down(dev, "one")?;
    world.down(dev, "two")
}

fn agents_capturing_output(world: &mut World) -> Result {
    let command = world.command(
        Owner::Named("capture"),
        &world.shopfront(),
        &["up", "--json", "--name", "captured"],
    );
    let started = Instant::now();
    let ran = wait_capturing(spawn_capturing(command)?, Duration::from_secs(300))?
        .ok("out=$(stako up --json)")?;
    world.record(
        "`out=$(stako up --json)` returned after",
        format!("{:.1}s", started.elapsed().as_secs_f64()),
    );
    let up: UpOutput = ran.json("stako up --json")?;
    ensure(up.state == StackState::Running, || {
        format!("the stack is {:?}", up.state)
    })?;
    for name in ["API_URL", "DATABASE_URL", "REDIS_URL"] {
        ensure(up.env.contains_key(name), || {
            format!("the JSON has no {name}")
        })?;
    }
    ensure(
        up.services
            .iter()
            .any(|service| service.name == "api" && service.url.is_some()),
        || "the JSON doesn't give the api's URL".to_owned(),
    )?;
    let health = http(&api_url(&up)?, "GET", "/healthz", None)?;
    ensure(health.status == 200, || {
        format!("the api answered {} right after up", health.status)
    })?;
    world.down(Owner::Named("capture"), "captured")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_fields_are_read_from_shopfront_json() {
        let object = r#"{"id":3,"name":"agent-a-1","processed_by":"agent-a""#;
        assert_eq!(field(object, "name"), Some("agent-a-1"));
        assert_eq!(field(object, "processed_by"), Some("agent-a"));
        assert_eq!(
            field(r#""id":4,"name":"x","processed_by":null}"#, "processed_by"),
            Some("null")
        );
    }
}
