use std::thread;
use std::time::{Duration, Instant, SystemTime};

use stako_state::{Liveness, Paths, Registry, StackEntry, StackState, liveness};
use stako_supervisor::{Client, ClientError, StackStatus};

use crate::error::{CliError, Exit, Result};
use crate::format::rfc3339;
use crate::output::StackInfo;
use crate::owner::{PURPOSE_LABEL, STACK_ENV, current_owner, non_empty_env};

pub const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
pub const SETTLE_TIMEOUT: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone)]
pub struct Ctx {
    pub paths: Paths,
    pub owner: String,
}

impl Ctx {
    pub fn from_env() -> Result<Ctx> {
        Ok(Ctx {
            paths: Paths::from_env()?,
            owner: current_owner(),
        })
    }

    pub fn registry(&self) -> Result<Registry> {
        Ok(Registry::load(&self.paths)?)
    }

    pub fn target(&self, explicit: Option<&str>, command: &str) -> Result<StackEntry> {
        let registry = self.registry()?;
        let (name, from_env) = match explicit {
            Some(name) => (name.to_owned(), false),
            None => match non_empty_env(STACK_ENV) {
                Some(name) => (name, true),
                None => {
                    return Err(CliError::usage(format!(
                        "no stack given: run `stako <stack> {command}`, or set {STACK_ENV}\n{}",
                        stack_list_hint(&registry)
                    )));
                }
            },
        };
        match find_stack(&registry, &name) {
            Some(entry) => Ok(entry.clone()),
            None => {
                let source = if from_env {
                    format!(" (from ${STACK_ENV})")
                } else {
                    String::new()
                };
                Err(CliError::new(
                    Exit::NotFound,
                    format!(
                        "no stack named {name:?}{source}\n{}",
                        stack_list_hint(&registry)
                    ),
                ))
            }
        }
    }

    pub fn check_owner(&self, entry: &StackEntry, force: bool) -> Result<()> {
        if force || entry.owner == self.owner {
            return Ok(());
        }
        let purpose = entry
            .labels
            .get(PURPOSE_LABEL)
            .map(|purpose| format!(" (purpose: {purpose})"))
            .unwrap_or_default();
        Err(CliError::new(
            Exit::NotOwner,
            format!(
                "stack {} belongs to {}{purpose}, and you are {}; pass --force to act on it anyway",
                entry.name, entry.owner, self.owner
            ),
        ))
    }

    pub fn touch(&self, entry: &StackEntry) {
        let _ = stako_state::record_activity(&self.paths, &entry.id);
    }
}

pub fn find_stack<'a>(registry: &'a Registry, name: &str) -> Option<&'a StackEntry> {
    registry.by_id(name).or_else(|| registry.by_name(name))
}

pub fn stack_list_hint(registry: &Registry) -> String {
    if registry.stacks.is_empty() {
        return "There are no stacks; start one with `stako up`.".to_owned();
    }
    let mut names: Vec<&str> = registry
        .stacks
        .iter()
        .map(|stack| stack.name.as_str())
        .collect();
    names.sort_unstable();
    format!("Stacks on this machine: {}", names.join(", "))
}

#[derive(Debug, Clone)]
pub struct Observed {
    pub state: StackState,
    pub status: Option<StackStatus>,
    pub note: Option<String>,
}

pub fn observe(paths: &Paths, entry: &StackEntry) -> Observed {
    let crashed = Observed {
        state: StackState::Crashed,
        status: None,
        note: None,
    };
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    loop {
        match liveness(paths, &entry.id) {
            Ok(Liveness::Crashed) => return crashed,
            Ok(Liveness::Alive) => {}
            Err(error) => {
                return Observed {
                    state: StackState::Crashed,
                    status: None,
                    note: Some(error.to_string()),
                };
            }
        }
        match query_status(paths, &entry.id) {
            Ok(status) => {
                return Observed {
                    state: status.state,
                    status: Some(status),
                    note: None,
                };
            }
            Err(ClientError::NotRunning { .. }) if Instant::now() < deadline => {
                thread::sleep(POLL);
            }
            Err(ClientError::NotRunning { .. }) => {
                return Observed {
                    state: StackState::Starting,
                    status: None,
                    note: Some("the supervisor is running but not listening yet".to_owned()),
                };
            }
            Err(error) => {
                return Observed {
                    state: StackState::Starting,
                    status: None,
                    note: Some(format!("the supervisor didn't report its status: {error}")),
                };
            }
        }
    }
}

pub fn query_status(paths: &Paths, id: &str) -> Result<StackStatus, ClientError> {
    let mut client = Client::connect(paths, id)?;
    client.set_timeout(Some(STATUS_TIMEOUT))?;
    client.status()
}

pub fn last_activity(paths: &Paths, entry: &StackEntry) -> Option<SystemTime> {
    stako_state::last_activity(paths, &entry.id)
        .ok()
        .flatten()
        .or_else(|| entry.created_at_time())
}

pub fn stack_info(paths: &Paths, entry: &StackEntry, observed: &Observed) -> StackInfo {
    StackInfo {
        id: entry.id.clone(),
        name: entry.name.clone(),
        manifest: entry.manifest_name.clone(),
        manifest_path: entry.manifest_path.clone(),
        source_dir: entry.source_dir.clone(),
        profile: entry.profile.clone(),
        owner: entry.owner.clone(),
        labels: entry.labels.clone(),
        purpose: entry.labels.get(PURPOSE_LABEL).cloned(),
        state: observed.state,
        created_at: entry.created_at.clone(),
        last_activity: last_activity(paths, entry)
            .map(rfc3339)
            .unwrap_or_else(|| entry.created_at.clone()),
        default_ports: entry.default_ports,
        ports: entry.ports.clone(),
        dir: paths
            .stack_dir(&entry.id)
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default(),
        supervisor_pid: observed.status.as_ref().map(|status| status.supervisor_pid),
        services: observed
            .status
            .as_ref()
            .map(|status| status.services.clone())
            .unwrap_or_default(),
        note: observed.note.clone(),
    }
}
