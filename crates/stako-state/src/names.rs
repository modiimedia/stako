use crate::error::{Error, Result};
use crate::fsutil::random_alphanumeric;

pub const STACK_ID_LEN: usize = 8;
pub const MAX_NAME_LEN: usize = 63;
const NAME_SUFFIX_LEN: usize = 4;

pub const RESERVED_NAMES: &[&str] = &[
    "up",
    "run",
    "ls",
    "prune",
    "validate",
    "schema",
    "help",
    "status",
    "exec",
    "env",
    "logs",
    "restart",
    "stop",
    "start",
    "down",
    "__supervise",
];

pub fn generate_stack_id() -> String {
    random_alphanumeric(STACK_ID_LEN)
}

pub fn is_valid_stack_id(id: &str) -> bool {
    id.len() == STACK_ID_LEN
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

pub fn validate_name(name: &str) -> Result<()> {
    let invalid = |reason: &str| {
        Err(Error::InvalidName {
            name: name.to_string(),
            reason: reason.to_string(),
        })
    };
    if RESERVED_NAMES.contains(&name) {
        return invalid("it is the name of a stako command");
    }
    if name.is_empty() {
        return invalid("it is empty");
    }
    if name.len() > MAX_NAME_LEN {
        return invalid(&format!("it is longer than {MAX_NAME_LEN} characters"));
    }
    if !name.starts_with(|c: char| c.is_ascii_lowercase()) {
        return invalid("it must start with a lowercase letter");
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-'))
    {
        return invalid(&format!(
            "{bad:?} is not allowed; use lowercase letters, digits and '-'"
        ));
    }
    Ok(())
}

pub fn default_name_prefix(manifest_name: &str) -> String {
    let mut prefix: String = manifest_name
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '-'
            }
        })
        .collect();
    let first_letter = prefix
        .find(|c: char| c.is_ascii_lowercase())
        .unwrap_or(prefix.len());
    prefix.drain(..first_letter);
    prefix.truncate(MAX_NAME_LEN - NAME_SUFFIX_LEN - 1);
    let trimmed = prefix.trim_end_matches('-');
    if trimmed.is_empty() {
        "stack".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn generate_name(manifest_name: &str) -> String {
    format!(
        "{}-{}",
        default_name_prefix(manifest_name),
        random_alphanumeric(NAME_SUFFIX_LEN)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_names() {
        for name in ["a", "shop-1", "my-stack-", "x".repeat(63).as_str()] {
            validate_name(name).unwrap();
        }
    }

    #[test]
    fn rejects_invalid_names() {
        for name in [
            "",
            "1shop",
            "-shop",
            "Shop",
            "shop_1",
            "shop.1",
            "shöp",
            "x".repeat(64).as_str(),
        ] {
            assert!(validate_name(name).is_err(), "{name:?} should be rejected");
        }
    }

    #[test]
    fn rejects_command_names() {
        for name in RESERVED_NAMES {
            let error = validate_name(name).unwrap_err().to_string();
            assert!(error.contains("stako command"), "{error}");
        }
    }

    #[test]
    fn generated_ids_are_valid() {
        for _ in 0..100 {
            assert!(is_valid_stack_id(&generate_stack_id()));
        }
        assert!(!is_valid_stack_id("ABCD1234"));
        assert!(!is_valid_stack_id("abc"));
    }

    #[test]
    fn generated_names_are_valid() {
        for manifest in [
            "shopfront",
            "Shop_Front",
            "123",
            "",
            "--x",
            &"long".repeat(40),
        ] {
            let name = generate_name(manifest);
            validate_name(&name).unwrap();
        }
        let name = generate_name("shopfront");
        assert!(name.starts_with("shopfront-"));
        assert_eq!(name.len(), "shopfront-".len() + 4);
        assert!(generate_name("123").starts_with("stack-"));
        assert!(generate_name(&"long".repeat(40)).len() <= MAX_NAME_LEN);
    }
}
