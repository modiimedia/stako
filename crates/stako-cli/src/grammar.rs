use std::ffi::OsString;

use crate::cli::{GLOBAL_COMMANDS, STACK_COMMANDS, SUPERVISE_COMMAND};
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

fn check_order(command: &str, args: &[OsString], names: &impl Names) -> Result<()> {
    let Some(second) = args.get(1).map(|arg| arg.to_string_lossy().into_owned()) else {
        return Ok(());
    };
    if second.starts_with('-') {
        return Ok(());
    }
    let named_stack = names.is_stack(&second) && !names.is_service_of_current_stack(&second);
    if named_stack || NO_POSITIONAL.contains(&command) {
        let mut corrected = vec![OsString::from(second.clone()), OsString::from(command)];
        corrected.extend(args[2..].iter().cloned());
        let lead = if named_stack {
            format!("`{second}` is a stack, and the stack name goes first")
        } else {
            format!("`stako {command}` takes no `{second}`; if it is a stack, the name goes first")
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
