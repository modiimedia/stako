mod compose;
mod run;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use stako_manifest::{Driver, ResolvedService, ResolvedStack, Signal};

pub(crate) use compose::output_tail;
pub use compose::{
    COMPOSE_VARIABLE_PREFIX, ComposeDriver, DEFAULT_COMPOSE_COMMAND, TEARDOWN_DIR,
    remove_compose_project,
};
pub use run::RunDriver;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub env_remove: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopAction {
    Signal(Signal),
    Command(LaunchCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct DriverError(pub String);

pub trait ServiceDriver: Send + Sync + 'static {
    fn name(&self) -> &'static str;

    fn prepare(
        &self,
        services: &[(&str, &ResolvedService)],
    ) -> Result<Vec<LaunchCommand>, DriverError> {
        let _ = services;
        Ok(Vec::new())
    }

    fn launch(&self, name: &str, service: &ResolvedService) -> Result<LaunchCommand, DriverError>;

    fn stop(&self, name: &str, service: &ResolvedService) -> StopAction {
        let _ = name;
        StopAction::Signal(service.stop.signal)
    }
}

#[derive(Clone)]
pub struct Drivers {
    run: Arc<dyn ServiceDriver>,
    compose: Arc<dyn ServiceDriver>,
    env_remove: Vec<String>,
}

impl Drivers {
    pub fn for_stack(stack: &ResolvedStack) -> Drivers {
        let (compose, env_remove): (Arc<dyn ServiceDriver>, Vec<String>) = match &stack.compose {
            Some(compose) => (
                Arc::new(ComposeDriver::new(compose, &stack.client_env)),
                compose::inherited_compose_variables(),
            ),
            None => (Arc::new(NoComposeProject), Vec::new()),
        };
        Drivers {
            run: Arc::new(RunDriver),
            compose,
            env_remove,
        }
    }

    pub fn env_remove(&self) -> &[String] {
        &self.env_remove
    }

    pub fn for_service(&self, service: &ResolvedService) -> Arc<dyn ServiceDriver> {
        match service.driver {
            Driver::Run { .. } => self.run.clone(),
            Driver::Compose { .. } => self.compose.clone(),
        }
    }
}

struct NoComposeProject;

impl ServiceDriver for NoComposeProject {
    fn name(&self) -> &'static str {
        "compose"
    }

    fn launch(&self, name: &str, _: &ResolvedService) -> Result<LaunchCommand, DriverError> {
        Err(DriverError(format!(
            "service `{name}` uses `compose:`, but the manifest has no `compose` section"
        )))
    }
}
