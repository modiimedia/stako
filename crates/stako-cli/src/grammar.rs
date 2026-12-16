use std::ffi::OsString;

use crate::cli::{Cli, GLOBAL_COMMANDS, STACK_COMMANDS, SUPERVISE_COMMAND};
use crate::error::{CliError, Result};

const NO_POSITIONAL: &[&str] = &["status", "env", "down"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Split {
    pub stack: Option<String>,
    pub rest: Vec<OsString>,
}

pub trait Names {
    fn is_stack(&self, word: &str) -> bool;
    fn is_service_of_current_stack(&self, word: &str) -> bool;
}

fn is_command(word: &str) -> bool {
    STACK_COMMANDS.contains(&word) || GLOBAL_COMMANDS.contains(&word) || word == SUPERVISE_COMMAND
}

fn display(args: &[OsString]) -> String {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn split(args: Vec<OsString>, names: &impl Names) -> Result<Split> {
    let Some(first) = args.first().map(|arg| arg.to_string_lossy().into_owned()) else {
        return Ok(Split {
            stack: None,
            rest: args,
        });
    };
    if first.starts_with('-') || is_command(&first) {
        if STACK_COMMANDS.contains(&first.as_str()) {
            check_order(&first, &args, names)?;
        }
        return Ok(Split {
            stack: None,
            rest: args,
        });
    }
    let rest = args[1..].to_vec();
    let Some(command) = rest.first().map(|arg| arg.to_string_lossy().into_owned()) else {
        return Err(CliError::usage(format!(
            "`{first}` needs a command after it, such as `stako {first} status`; run `stako --help` for the list"
        )));
    };
    if GLOBAL_COMMANDS.contains(&command.as_str()) {
        return Err(CliError::usage(format!(
            "`{command}` isn't a stack command; run `stako {}`",
            display(&rest)
        )));
    }
    if !STACK_COMMANDS.contains(&command.as_str()) && !command.starts_with('-') {
        let hint = if names.is_stack(&first) {
            format!("stack commands are: {}", STACK_COMMANDS.join(", "))
        } else {
            format!(
                "`{first}` is neither a stako command nor a stack; run `stako --help` or `stako ls`"
            )
        };
        return Err(CliError::usage(format!(
            "unknown command `{command}`: {hint}"
        )));
    }
    Ok(Split {
        stack: Some(first),
        rest,
    })
}

fn value_flags(command: &str) -> Vec<String> {
    let cli = <Cli as clap::CommandFactory>::command();
    let Some(subcommand) = cli.find_subcommand(command) else {
        return Vec::new();
    };
    subcommand
        .get_arguments()
        .filter(|arg| !arg.is_positional() && arg.get_action().takes_values())
        .flat_map(|arg| {
            let long = arg.get_long().map(|long| format!("--{long}"));
            let short = arg.get_short().map(|short| format!("-{short}"));
            long.into_iter().chain(short)
        })
        .collect()
}

fn first_positional(command: &str, args: &[OsString]) -> Option<usize> {
    let takes_value = value_flags(command);
    let mut index = 1;
    while let Some(arg) = args.get(index) {
        let arg = arg.to_string_lossy();
        if arg == "--" {
            return None;
        }
        if !arg.starts_with('-') || arg == "-" {
            return Some(index);
        }
        index += if takes_value.iter().any(|flag| *flag == arg) {
            2
        } else {
            1
        };
    }
    None
}

fn check_order(command: &str, args: &[OsString], names: &impl Names) -> Result<()> {
    let Some(index) = first_positional(command, args) else {
        return Ok(());
    };
    let word = args[index].to_string_lossy().into_owned();
    let named_stack = names.is_stack(&word) && !names.is_service_of_current_stack(&word);
    if named_stack || NO_POSITIONAL.contains(&command) {
        let mut corrected = vec![args[index].clone(), OsString::from(command)];
        corrected.extend(
            args[1..]
                .iter()
                .enumerate()
                .filter(|(position, _)| position + 1 != index)
                .map(|(_, arg)| arg.clone()),
        );
        let lead = if named_stack {
            format!("`{word}` is a stack, and the stack name goes first")
        } else {
            format!("`stako {command}` takes no `{word}`; if it is a stack, the name goes first")
        };
        return Err(CliError::usage(format!(
            "{lead}: run `stako {}`",
            display(&corrected)
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed;

    impl Names for Fixed {
        fn is_stack(&self, word: &str) -> bool {
            matches!(word, "my-stack" | "api")
        }

        fn is_service_of_current_stack(&self, word: &str) -> bool {
            word == "api"
        }
    }

    fn words(text: &str) -> Vec<OsString> {
        text.split_whitespace().map(OsString::from).collect()
    }

    #[test]
    fn a_leading_stack_name_is_taken_off() {
        let split = split(words("my-stack logs api --tail 5"), &Fixed).unwrap();
        assert_eq!(split.stack.as_deref(), Some("my-stack"));
        assert_eq!(split.rest, words("logs api --tail 5"));
        let split = split_ok("ls --mine");
        assert_eq!(split.stack, None);
    }

    fn split_ok(text: &str) -> Split {
        split(words(text), &Fixed).unwrap()
    }

    #[test]
    fn the_wrong_order_gets_a_hint() {
        let error = split(words("logs my-stack --tail 5"), &Fixed).unwrap_err();
        assert!(
            error.message.contains("run `stako my-stack logs --tail 5`"),
            "{}",
            error.message
        );
        let error = split(words("down other"), &Fixed).unwrap_err();
        assert!(
            error.message.contains("`stako other down`"),
            "{}",
            error.message
        );
        assert_eq!(split_ok("logs api").stack, None);
    }

    #[test]
    fn the_hint_looks_past_options() {
        for (wrong, right) in [
            ("logs -f my-stack", "stako my-stack logs -f"),
            ("logs --tail 5 my-stack", "stako my-stack logs --tail 5"),
            ("down --force my-stack", "stako my-stack down --force"),
            ("status --json other", "stako other status --json"),
        ] {
            let error = split(words(wrong), &Fixed).unwrap_err();
            assert!(error.message.contains(right), "{wrong}: {}", error.message);
        }
        assert_eq!(split_ok("logs --tail 5 api").stack, None);
        assert_eq!(split_ok("logs --since 5m").stack, None);
        assert_eq!(split_ok("exec -- my-stack").stack, None);
    }

    #[test]
    fn misplaced_global_commands_are_explained() {
        let error = split(words("my-stack ls"), &Fixed).unwrap_err();
        assert!(
            error.message.contains("run `stako ls`"),
            "{}",
            error.message
        );
        let error = split(words("nope"), &Fixed).unwrap_err();
        assert!(
            error.message.contains("needs a command"),
            "{}",
            error.message
        );
        let error = split(words("nope frobnicate"), &Fixed).unwrap_err();
        assert!(error.message.contains("neither"), "{}", error.message);
    }
}
