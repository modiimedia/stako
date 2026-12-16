use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use stako_manifest::{MANIFEST_FILE, Manifest, Platform, PortKey, ResolvedStack, StackFacts};
use stako_state::{
    CreatedStack, MachineConfig, NewStack, Paths, PortPlan, PortRequest, StackEntry,
    check_name_available, create_stack, remove_stack,
};
use stako_supervisor::{
    StackFile, StartupError, StartupEvent, SupervisorProcess, spawn_supervisor,
};

use crate::build;
use crate::cli::{SUPERVISE_COMMAND, StartArgs};
use crate::context::Ctx;
use crate::environment::without_outside_stack;
use crate::error::{CliError, Result};
use crate::logread::{last_lines, last_supervisor_lines};
use crate::output::StartFailure;
use crate::owner::stack_labels;
use crate::signals::{self, Blocked};
use crate::teardown::{self, SupervisorPid};

pub const FAILURE_LOG_LINES: usize = 30;
pub const ARTIFACTS_DIR: &str = "artifacts";

#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    pub name: Option<String>,
    pub default_ports: bool,
    pub start: StartArgs,
}

pub struct Launched {
    pub entry: StackEntry,
    pub stack: ResolvedStack,
    pub process: SupervisorProcess,
    pub supervisor: Option<SupervisorPid>,
    blocked: Option<Blocked>,
}

pub struct Prepared {
    pub manifest: Manifest,
    pub selected: BTreeSet<String>,
    pub labels: BTreeMap<String, String>,
    pub artifacts: BTreeMap<String, PathBuf>,
}

pub fn prepare(paths: &Paths, options: &LaunchOptions) -> Result<Prepared> {
    let labels = stack_labels(&options.start.labels, options.start.purpose.as_deref())?;
    let cwd = std::env::current_dir()?;
    let manifest = Manifest::discover(&cwd)?;
    let selected = manifest.profile_services(options.start.profile.as_deref())?;
    if let Some(name) = &options.name {
        check_name_available(paths, name)?;
    }
    let builds = build::builds_for(&manifest, &selected);
    build::run_builds(&builds)?;
    let artifacts = build::artifact_sources(&builds);
    Ok(Prepared {
        manifest,
        selected,
        labels,
        artifacts,
    })
}

pub fn example_artifacts(manifest: &Manifest, stack_dir: &Path) -> BTreeMap<String, PathBuf> {
    manifest
        .builds()
        .into_iter()
        .flat_map(|build| build.targets)
        .filter(|target| target.artifact.is_some())
        .map(|target| {
            let path = stack_dir
                .join(ARTIFACTS_DIR)
                .join(format!("{}.1", target.service));
            (target.service, path)
        })
        .collect()
}

pub fn port_requests(manifest: &Manifest) -> Vec<PortRequest> {
    manifest
        .port_requests()
        .into_iter()
        .map(|request| PortRequest::new(request.service, request.name, request.default))
        .collect()
}

pub fn launch(ctx: &Ctx, options: &LaunchOptions, prepared: Prepared) -> Result<Launched> {
    let Prepared {
        manifest,
        selected,
        labels,
        artifacts,
    } = prepared;
    let config = MachineConfig::load()?;
    let plan = PortPlan::for_machine(&config);
    let blocked = signals::block();
    let created = create_stack(
        &ctx.paths,
        &plan,
        NewStack {
            name: options.name.clone(),
            manifest_name: manifest.name().to_owned(),
            manifest_path: manifest.path().to_path_buf(),
            source_dir: manifest.dir().to_path_buf(),
            profile: options.start.profile.clone(),
            port_requests: port_requests(&manifest),
            default_ports: options.default_ports,
            compose_files: manifest.compose_files(),
            compose_command: manifest.compose_command(),
            owner: ctx.owner.clone(),
            labels,
        },
    )?;
    let entry = created.entry.clone();
    match start_supervisor(ctx, &manifest, &selected, &artifacts, created, &blocked) {
        Ok((stack, process)) => Ok(Launched {
            entry,
            stack,
            supervisor: SupervisorPid::capture(process.child.id()),
            process,
            blocked: Some(blocked),
        }),
        Err((error, lock)) => {
            let _ = remove_stack(&ctx.paths, &entry.id);
            drop(lock);
            Err(error)
        }
    }
}

fn start_supervisor(
    ctx: &Ctx,
    manifest: &Manifest,
    selected: &BTreeSet<String>,
    artifacts: &BTreeMap<String, PathBuf>,
    created: CreatedStack,
    blocked: &Blocked,
) -> Result<(ResolvedStack, SupervisorProcess), (CliError, stako_state::SupervisorLock)> {
    let CreatedStack { entry, lock } = created;
    let prepared = write_stack(&ctx.paths, &entry, manifest, selected, artifacts);
    let stack = match prepared {
        Ok(stack) => stack,
        Err(error) => return Err((error, lock)),
    };
    let mut command = match std::env::current_exe() {
        Ok(exe) => Command::new(exe),
        Err(error) => return Err((error.into(), lock)),
    };
    command.arg(SUPERVISE_COMMAND).arg(&entry.id);
    without_outside_stack(&mut command);
    blocked.restore_in_child(&mut command);
    match spawn_supervisor(command, &lock) {
        Ok(process) => {
            drop(lock);
            Ok((stack, process))
        }
        Err(error) => Err((
            CliError::failed(format!("starting the supervisor: {error}")),
            lock,
        )),
    }
}

fn write_stack(
    paths: &Paths,
    entry: &StackEntry,
    manifest: &Manifest,
    selected: &BTreeSet<String>,
    artifacts: &BTreeMap<String, PathBuf>,
) -> Result<ResolvedStack> {
    let _ = stako_state::record_activity(paths, &entry.id);
    let dir = paths.stack_dir(&entry.id)?;
    std::fs::write(dir.join(MANIFEST_FILE), manifest.source())?;
    let pinned = build::pin_artifacts(paths, &entry.id, manifest.dir(), artifacts)?;
    let facts = StackFacts {
        name: entry.name.clone(),
        id: entry.id.clone(),
        dir,
        manifest_dir: manifest.dir().to_path_buf(),
        ports: entry
            .ports
            .iter()
            .map(|port| (PortKey::new(&port.service, &port.name), port.port))
            .collect(),
        platform: Platform::current(),
        artifacts: pinned,
    };
    let stack = manifest.resolve(&facts, selected)?;
    StackFile::new(
        &entry.id,
        &entry.name,
        stack.clone(),
        selected.iter().cloned(),
    )
    .write(paths)?;
    Ok(stack)
}

pub fn wait_until_ready(launched: &mut Launched, quiet: bool) -> Result<(), StartupError> {
    launched.process.startup.wait_until_ready(|event| {
        if quiet {
            return;
        }
        if let StartupEvent::Service {
            service,
            state,
            message,
        } = event
        {
            match message {
                Some(message) => eprintln!("  {service}: {state} ({message})"),
                None => eprintln!("  {service}: {state}"),
            }
        }
    })
}

pub fn start_failure(paths: &Paths, entry: &StackEntry, error: &StartupError) -> StartFailure {
    match error {
        StartupError::Failed {
            service: Some(service),
            message,
        } => StartFailure {
            service: Some(service.clone()),
            message: message.clone(),
            log: last_lines(paths, &entry.id, service, FAILURE_LOG_LINES),
        },
        other => StartFailure {
            service: None,
            message: other.to_string(),
            log: last_supervisor_lines(paths, &entry.id, FAILURE_LOG_LINES),
        },
    }
}

pub fn print_failure(entry: &StackEntry, failure: &StartFailure) {
    match &failure.service {
        Some(service) => {
            eprintln!(
                "stako: stack {} failed to start: service `{service}` failed: {}",
                entry.name, failure.message
            );
            if !failure.log.is_empty() {
                eprintln!("\nLast {} lines of {service}'s log:", failure.log.len());
            }
        }
        None => {
            eprintln!(
                "stako: stack {} failed to start: {}",
                entry.name, failure.message
            );
            if !failure.log.is_empty() {
                eprintln!("\nLast {} lines of supervisor.log:", failure.log.len());
            }
        }
    }
    for line in &failure.log {
        eprintln!("  {line}");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Running,
    Finished,
    Removing,
    Interrupted,
}

#[derive(Clone)]
pub struct PhaseGuard {
    phase: Arc<Mutex<Phase>>,
}

impl PhaseGuard {
    pub fn new() -> PhaseGuard {
        PhaseGuard {
            phase: Arc::new(Mutex::new(Phase::Starting)),
        }
    }

    pub fn get(&self) -> Phase {
        *self
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn advance(&self, to: Phase) -> Phase {
        let mut phase = self
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *phase != Phase::Interrupted {
            *phase = to;
        }
        *phase
    }

    pub fn interrupt_if_starting(&self) -> bool {
        let mut phase = self
            .phase
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *phase == Phase::Starting {
            *phase = Phase::Interrupted;
            true
        } else {
            false
        }
    }
}

impl Default for PhaseGuard {
    fn default() -> Self {
        PhaseGuard::new()
    }
}

pub fn park_forever() -> ! {
    loop {
        std::thread::park();
    }
}

pub fn remove_on_interrupt(
    launched: &mut Launched,
    paths: &Paths,
    guard: &PhaseGuard,
    mut after_start: impl FnMut(libc::c_int) + Send + 'static,
) -> Result<()> {
    let listening = signals::install().and_then(|signals| {
        let paths = paths.clone();
        let entry = launched.entry.clone();
        let supervisor = launched.supervisor;
        let guard = guard.clone();
        signals.listen(move |signal| {
            if guard.interrupt_if_starting() {
                eprintln!("stako: interrupted; removing stack {}", entry.name);
                if let Err(error) = teardown::remove(&paths, &entry, supervisor) {
                    eprintln!("stako: {error}");
                }
                std::process::exit(i32::from(signals::exit_code_for(signal)));
            }
            after_start(signal);
        })
    });
    if let Err(error) = listening {
        guard.advance(Phase::Interrupted);
        let removed = teardown::remove(paths, &launched.entry, launched.supervisor);
        let mut message = format!("could not handle signals: {error}");
        if let Err(removal) = removed {
            message.push_str(&format!("\nThe stack was not removed: {removal}"));
        }
        launched.blocked = None;
        return Err(CliError::failed(message));
    }
    launched.blocked = None;
    Ok(())
}
