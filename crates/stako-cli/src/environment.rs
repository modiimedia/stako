use std::collections::BTreeMap;
use std::ffi::OsString;
use std::process::Command;

use stako_manifest::ResolvedStack;
use stako_supervisor::COMPOSE_VARIABLE_PREFIX;

pub const STACK_VARIABLES: [&str; 3] = ["STAKO_STACK", "STAKO_STACK_ID", "STAKO_STACK_DIR"];

pub fn removed_variables(
    inherited: impl IntoIterator<Item = OsString>,
    uses_compose: bool,
) -> Vec<OsString> {
    let mut removed: Vec<OsString> = STACK_VARIABLES.iter().map(OsString::from).collect();
    if uses_compose {
        removed.extend(inherited.into_iter().filter(|key| {
            key.to_str()
                .is_some_and(|key| key.starts_with(COMPOSE_VARIABLE_PREFIX))
        }));
    }
    removed.sort();
    removed.dedup();
    removed
}

pub fn without_outside_stack(command: &mut Command) {
    for name in STACK_VARIABLES {
        command.env_remove(name);
    }
}

pub fn with_stack_env(command: &mut Command, stack: &ResolvedStack) {
    with_env(command, &stack.client_env, stack.compose.is_some());
}

pub fn with_env(command: &mut Command, env: &BTreeMap<String, String>, uses_compose: bool) {
    let inherited = std::env::vars_os().map(|(key, _)| key);
    for name in removed_variables(inherited, uses_compose) {
        command.env_remove(name);
    }
    command.envs(env);
}

pub fn is_variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && chars.all(|rest| rest == '_' || rest.is_ascii_alphanumeric())
}

pub fn check_env(env: &BTreeMap<String, String>) -> Result<(), String> {
    for (name, value) in env {
        if !is_variable_name(name) {
            return Err(format!("`{name}` is not a valid variable name"));
        }
        if value.contains('\0') {
            return Err(format!("the value of {name} contains a NUL byte"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_are_checked() {
        let env = |name: &str, value: &str| BTreeMap::from([(name.to_owned(), value.to_owned())]);
        assert!(check_env(&env("PORT", "8000")).is_ok());
        assert!(check_env(&env("_x1", "")).is_ok());
        assert!(check_env(&env("1X", "a")).is_err());
        assert!(check_env(&env("A B", "a")).is_err());
        assert!(check_env(&env("A", "a\0b")).is_err());
    }

    fn names(keys: &[&str], uses_compose: bool) -> Vec<String> {
        removed_variables(keys.iter().map(OsString::from), uses_compose)
            .into_iter()
            .map(|key| key.into_string().unwrap())
            .collect()
    }

    #[test]
    fn stack_variables_are_always_removed() {
        assert_eq!(
            names(&["COMPOSE_FILE", "PATH"], false),
            ["STAKO_STACK", "STAKO_STACK_DIR", "STAKO_STACK_ID"]
        );
    }

    #[test]
    fn compose_variables_are_removed_from_compose_stacks() {
        assert_eq!(
            names(
                &[
                    "COMPOSE_PROFILES",
                    "MY_COMPOSE_FILE",
                    "PATH",
                    "COMPOSE_FILE"
                ],
                true
            ),
            [
                "COMPOSE_FILE",
                "COMPOSE_PROFILES",
                "STAKO_STACK",
                "STAKO_STACK_DIR",
                "STAKO_STACK_ID"
            ]
        );
    }
}
