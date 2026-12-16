use std::path::Path;

use stako_manifest::{Check, Driver, Expect, Health, Kind, ResolvedService};

use crate::health::{LogMatcher, parse_http_url};

pub(crate) fn check(
    names: &[String],
    name: &str,
    current: &ResolvedService,
    update: &ResolvedService,
) -> Result<(), String> {
    if !names.iter().any(|restarted| restarted == name) {
        return Err(format!(
            "the request updates `{name}` but doesn't restart it"
        ));
    }
    let unchanged = |field: &str, same: bool| {
        if same {
            Ok(())
        } else {
            Err(format!(
                "the update for `{name}` changes its {field}, which can't change while the stack runs; start a new stack instead"
            ))
        }
    };
    unchanged("kind", update.kind == current.kind)?;
    unchanged("ports", update.ports == current.ports)?;
    unchanged("url", update.url == current.url)?;
    unchanged("after", update.after == current.after)?;
    match (&current.driver, &update.driver) {
        (Driver::Run { .. }, Driver::Run { argv, cwd }) => check_command("command", argv, cwd),
        (Driver::Compose { .. }, Driver::Compose { .. }) => {
            unchanged("Compose service", update.driver == current.driver)
        }
        _ => unchanged("driver", false),
    }
    .map_err(|message| invalid(name, &message))?;
    if update.stop.timeout_ms == 0 {
        return Err(invalid(name, "the stop timeout is zero"));
    }
    if update.env != current.env {
        check_env(&update.env).map_err(|message| invalid(name, &message))?;
    }
    if update.health != current.health
        && let Some(health) = &update.health
    {
        check_health(update.kind, health).map_err(|message| invalid(name, &message))?;
    }
    if let Some(artifact) = &update.artifact
        && (artifact.contains('\0') || !Path::new(artifact).is_absolute())
    {
        return Err(invalid(name, "its artifact isn't an absolute path"));
    }
    Ok(())
}

fn invalid(name: &str, message: &str) -> String {
    format!("the update for `{name}` is invalid: {message}")
}

fn check_command(what: &str, argv: &[String], cwd: &str) -> Result<(), String> {
    if argv.first().is_none_or(|program| program.is_empty()) {
        return Err(format!("its {what} is empty"));
    }
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err(format!("its {what} contains a NUL byte"));
    }
    if cwd.contains('\0') || !Path::new(cwd).is_absolute() {
        return Err(format!(
            "the working directory of its {what} isn't an absolute path"
        ));
    }
    Ok(())
}

fn is_variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|rest| rest == '_' || rest.is_ascii_alphanumeric())
}

fn check_env(env: &std::collections::BTreeMap<String, String>) -> Result<(), String> {
    for (key, value) in env {
        if !is_variable_name(key) {
            return Err(format!("`{key}` is not a valid variable name"));
        }
        if value.contains('\0') {
            return Err(format!("the value of {key} contains a NUL byte"));
        }
    }
    Ok(())
}

fn check_health(kind: Kind, health: &Health) -> Result<(), String> {
    if kind == Kind::Task {
        return Err("a task can't have a health check".to_owned());
    }
    if health.interval_ms == 0 || health.timeout_ms == 0 {
        return Err("its health check's interval or timeout is zero".to_owned());
    }
    match &health.check {
        Check::Http { url, expect, .. } => {
            parse_http_url(url)?;
            if let Expect::Statuses { statuses } = expect
                && (statuses.is_empty()
                    || statuses.iter().any(|status| !(100..=599).contains(status)))
            {
                return Err("its health check expects no valid status".to_owned());
            }
            Ok(())
        }
        Check::Tcp { port } if *port == 0 => Err("its health check's port is 0".to_owned()),
        Check::Tcp { .. } => Ok(()),
        Check::Cmd { argv, cwd } => check_command("health check command", argv, cwd),
        Check::Log { pattern } => LogMatcher::new(pattern).map(|_| ()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use stako_manifest::{Restart, Signal, Stop};

    use super::*;

    fn compose(service: &str) -> ResolvedService {
        ResolvedService {
            kind: Kind::Service,
            driver: Driver::Compose {
                service: service.to_owned(),
            },
            env: BTreeMap::new(),
            url: None,
            ports: BTreeMap::new(),
            health: None,
            after: BTreeMap::new(),
            restart: Restart::OnFailure,
            stop: Stop {
                signal: Signal::Term,
                timeout_ms: 1000,
            },
            artifact: None,
        }
    }

    #[test]
    fn a_compose_service_keeps_its_compose_service() {
        let names = ["db".to_owned()];
        assert_eq!(
            check(&names, "db", &compose("postgres"), &compose("postgres")),
            Ok(())
        );
        let renamed = check(&names, "db", &compose("postgres"), &compose("other")).unwrap_err();
        assert!(renamed.contains("Compose service"), "{renamed}");
        let empty = check(&names, "db", &compose("postgres"), &compose("")).unwrap_err();
        assert!(empty.contains("Compose service"), "{empty}");
    }
}
