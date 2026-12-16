use std::fmt::Write as _;

use stako_manifest::{Driver, LoadError, Manifest, Platform, PortKey, StackFacts};
use stako_state::{LeasedPort, MachineConfig, PortPlan, default_name_prefix};

use crate::cli::ValidateArgs;
use crate::context::Ctx;
use crate::error::{CliError, Exit, Result};
use crate::format::{Table, shell_quote};
use crate::launch::{example_artifacts, port_requests};
use crate::output::{ExampleStack, ValidateOutput, emit, print_json};

const EXAMPLE_ID: &str = "example0";

pub fn validate(ctx: &Ctx, args: ValidateArgs) -> Result<Exit> {
    let cwd = std::env::current_dir()?;
    let path = Manifest::find(&cwd)?;
    let path_text = path.to_string_lossy().into_owned();
    let manifest = match Manifest::load(&path) {
        Ok(manifest) => manifest,
        Err(LoadError::Invalid { file, problems }) => {
            if args.json {
                let _ = print_json(&ValidateOutput {
                    valid: false,
                    path: file.to_string_lossy().into_owned(),
                    manifest: None,
                    problems,
                    profiles: Vec::new(),
                    example: None,
                    warnings: Vec::new(),
                });
                return Err(CliError::silent(Exit::Failure));
            }
            return Err(LoadError::Invalid { file, problems }.into());
        }
        Err(error) => return Err(error.into()),
    };
    let config = MachineConfig::load()?;
    let plan = PortPlan::for_machine(&config);
    let mut warnings = Vec::new();
    if let Some(overlap) = plan.ephemeral_overlap() {
        warnings.push(format!(
            "the port pool {} overlaps the OS ephemeral port range at {overlap}, so those ports are never leased; move the pool in the machine config",
            config.ports.pool
        ));
    }
    let requests = port_requests(&manifest);
    let first = plan
        .blocks()
        .find(|block| plan.block_is_eligible(block))
        .map(|block| block.start())
        .unwrap_or(config.ports.pool.start());
    let ports: Vec<LeasedPort> = requests
        .iter()
        .enumerate()
        .map(|(index, request)| LeasedPort {
            service: request.service.clone(),
            name: request.name.clone(),
            port: first.saturating_add(u16::try_from(index).unwrap_or(u16::MAX)),
        })
        .collect();
    let selected = manifest.profile_services(args.profile.as_deref())?;
    let name = format!("{}-xxxx", default_name_prefix(manifest.name()));
    let example_dir = ctx.paths.stacks_dir().join(EXAMPLE_ID);
    let facts = StackFacts {
        name: name.clone(),
        id: EXAMPLE_ID.to_owned(),
        artifacts: example_artifacts(&manifest, &example_dir),
        dir: example_dir,
        manifest_dir: manifest.dir().to_path_buf(),
        ports: ports
            .iter()
            .map(|port| (PortKey::new(&port.service, &port.name), port.port))
            .collect(),
        platform: Platform::current(),
    };
    let stack = manifest.resolve(&facts, &selected)?;
    let profiles: Vec<String> = manifest.profile_names().map(str::to_owned).collect();
    let example = ExampleStack { name, ports, stack };
    if args.json {
        print_json(&ValidateOutput {
            valid: true,
            path: path_text,
            manifest: Some(manifest.name().to_owned()),
            problems: Vec::new(),
            profiles,
            example: Some(example),
            warnings,
        })?;
        return Ok(Exit::Success);
    }
    for warning in &warnings {
        eprintln!("stako: warning: {warning}");
    }
    emit(&render(&manifest, &path_text, &profiles, &example))?;
    Ok(Exit::Success)
}

fn render(manifest: &Manifest, path: &str, profiles: &[String], example: &ExampleStack) -> String {
    let mut out = String::new();
    let services = manifest.service_names().count();
    let _ = writeln!(
        out,
        "{path} is valid: manifest {}, {services} service{}{}",
        manifest.name(),
        if services == 1 { "" } else { "s" },
        if profiles.is_empty() {
            String::new()
        } else {
            format!(", profiles: {}", profiles.join(", "))
        }
    );
    let _ = writeln!(out, "\nAn example stack, {}, would get:\n", example.name);
    let mut table = Table::new(["SERVICE", "KIND", "DRIVER", "PORTS", "URL"]);
    for (name, service) in &example.stack.services {
        let ports: Vec<String> = service
            .ports
            .iter()
            .map(|(port_name, port)| format!("{port_name}={port}"))
            .collect();
        table.row(vec![
            name.clone(),
            format!("{:?}", service.kind).to_lowercase(),
            match &service.driver {
                Driver::Run { .. } => "run".to_owned(),
                Driver::Compose { .. } => "compose".to_owned(),
            },
            if ports.is_empty() {
                "—".to_owned()
            } else {
                ports.join(", ")
            },
            service.url.clone().unwrap_or_else(|| "—".to_owned()),
        ]);
    }
    out.push_str(&table.render());
    let _ = writeln!(out, "\nEnvironment for `exec` and `run`:");
    for (name, value) in &example.stack.client_env {
        let _ = writeln!(out, "  {name}={}", shell_quote(value));
    }
    out
}
