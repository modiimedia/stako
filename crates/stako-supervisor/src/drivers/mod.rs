mod run;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use stako_manifest::{Driver, ResolvedService, ResolvedStack, Signal};

pub use run::RunDriver;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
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
}

impl Drivers {
    pub fn for_stack(stack: &ResolvedStack) -> Drivers {
        let _ = stack;
        Drivers {
            run: Arc::new(RunDriver),
            compose: Arc::new(ComposeUnavailable),
        }
    }

    pub fn for_service(&self, service: &ResolvedService) -> Arc<dyn ServiceDriver> {
        match service.driver {
            Driver::Run { .. } => self.run.clone(),
            Driver::Compose { .. } => self.compose.clone(),
        }
    }
}

struct ComposeUnavailable;

impl ServiceDriver for ComposeUnavailable {
    fn name(&self) -> &'static str {
        "compose"
    }

    fn launch(&self, name: &str, _: &ResolvedService) -> Result<LaunchCommand, DriverError> {
        Err(DriverError(format!(
            "service `{name}` uses `compose:`, which this build of stako cannot run yet"
        )))
    }
}
