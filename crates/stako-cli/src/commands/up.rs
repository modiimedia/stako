use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};

use stako_state::{StackEntry, StackState};
use stako_supervisor::ServiceStatus;

use crate::cli::UpArgs;
use crate::context::{Ctx, observe};
use crate::error::{CliError, Exit, Result};
use crate::launch::{
    LaunchOptions, Launched, Phase, PhaseGuard, launch, park_forever, prepare, print_failure,
    remove_on_interrupt, start_failure, wait_until_ready,
};
use crate::output::{UpOutput, emit, print_json};
use crate::signals;

pub fn up(ctx: &Ctx, args: UpArgs) -> Result<Exit> {
    let options = LaunchOptions {
        name: args.name.clone(),
        default_ports: args.default_ports,
        start: args.start.clone(),
    };
    let prepared = prepare(&ctx.paths, &options)?;
    let mut launched = launch(ctx, &options, prepared)?;
    let guard = PhaseGuard::new();
    let late_signal = Arc::new(AtomicI32::new(0));
    let recorded = late_signal.clone();
    remove_on_interrupt(&mut launched, &ctx.paths, &guard, move |signal| {
        let _ = recorded.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
    })?;
    eprintln!(
        "Starting stack {} ({} services)",
        launched.entry.name,
        launched.stack.services.len()
    );
    let ready = wait_until_ready(&mut launched, false);
    if guard.advance(Phase::Finished) == Phase::Interrupted {
        park_forever();
    }
    let observed = observe(&ctx.paths, &launched.entry);
    let services = observed
        .status
        .as_ref()
        .map(|status| status.services.clone())
        .unwrap_or_default();
    let failure = ready
        .as_ref()
        .err()
        .map(|error| start_failure(&ctx.paths, &launched.entry, error));
    let printed = if args.json {
        print_json(&up_output(
            ctx,
            &launched,
            observed.state,
            services,
            failure.clone(),
        ))
    } else if failure.is_none() {
        emit(&summary(&launched.entry, &services))
    } else {
        Ok(())
    };
    match failure {
        None => {
            printed?;
            match late_signal.load(Ordering::SeqCst) {
                0 => Ok(Exit::Success),
                signal => Ok(Exit::Code(signals::exit_code_for(signal))),
            }
        }
        Some(failure) => {
            print_failure(&launched.entry, &failure);
            eprintln!(
                "\nThe stack is left in place so you can inspect it:\n  stako {name} status\n  stako {name} logs{service}\n  stako {name} down",
                name = launched.entry.name,
                service = failure
                    .service
                    .as_ref()
                    .map(|service| format!(" {service}"))
                    .unwrap_or_default(),
            );
            Err(CliError::silent(Exit::Failure))
        }
    }
}

fn up_output(
    ctx: &Ctx,
    launched: &Launched,
    state: StackState,
    services: Vec<ServiceStatus>,
    failure: Option<crate::output::StartFailure>,
) -> UpOutput {
    let entry = &launched.entry;
    UpOutput {
        name: entry.name.clone(),
        id: entry.id.clone(),
        owner: entry.owner.clone(),
        labels: entry.labels.clone(),
        state,
        ports: entry.ports.clone(),
        env: launched.stack.client_env.clone(),
        services,
        dir: ctx
            .paths
            .stack_dir(&entry.id)
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_default(),
        failure,
    }
}

fn summary(entry: &StackEntry, services: &[ServiceStatus]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", entry.name);
    let width = services
        .iter()
        .map(|service| service.name.len())
        .max()
        .unwrap_or(0);
    let mut addresses = String::new();
    for service in services {
        let address = match (&service.url, service.ports.is_empty()) {
            (Some(url), _) => url.clone(),
            (None, false) => service
                .ports
                .iter()
                .map(|(name, port)| {
                    if name == "main" {
                        format!("127.0.0.1:{port}")
                    } else {
                        format!("{name}=127.0.0.1:{port}")
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
            (None, true) => continue,
        };
        let _ = writeln!(addresses, "  {:<width$}   {address}", service.name);
    }
    if !addresses.is_empty() {
        let _ = write!(out, "\n{addresses}");
    }
    let _ = write!(
        out,
        "\nNext steps:\n  stako {name} exec -- <command>   run a command with this stack's environment\n  stako {name} logs [service]      show logs\n  stako {name} status              show each service's state\n  stako {name} down                stop and remove the stack\n",
        name = entry.name
    );
    out
}
