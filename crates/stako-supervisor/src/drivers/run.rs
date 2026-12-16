use stako_manifest::{Driver, ResolvedService};

use super::{DriverError, LaunchCommand, ServiceDriver};

pub struct RunDriver;

impl ServiceDriver for RunDriver {
    fn name(&self) -> &'static str {
        "run"
    }

    fn launch(&self, name: &str, service: &ResolvedService) -> Result<LaunchCommand, DriverError> {
        let Driver::Run { argv, cwd } = &service.driver else {
            return Err(DriverError(format!(
                "service `{name}` is not a `run` service"
            )));
        };
        if argv.is_empty() {
            return Err(DriverError(format!(
                "service `{name}` has an empty command"
            )));
        }
        Ok(LaunchCommand {
            argv: argv.clone(),
            cwd: cwd.into(),
            env: service.env.clone(),
            env_remove: Vec::new(),
        })
    }
}
