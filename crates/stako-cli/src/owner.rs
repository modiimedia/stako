use std::collections::BTreeMap;
use std::ffi::CStr;

use crate::error::{CliError, Result};

pub const OWNER_ENV: &str = "STAKO_OWNER";
pub const STACK_ENV: &str = "STAKO_STACK";
pub const PURPOSE_LABEL: &str = "purpose";

pub fn current_owner() -> String {
    if let Some(owner) = non_empty_env(OWNER_ENV) {
        return owner;
    }
    os_user()
        .or_else(|| non_empty_env("USER"))
        .unwrap_or_else(|| format!("uid:{}", unsafe { libc::geteuid() }))
}

pub fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn os_user() -> Option<String> {
    let uid = unsafe { libc::geteuid() };
    let mut buffer = vec![0 as libc::c_char; 4096];
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    loop {
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE && buffer.len() < 1 << 20 {
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        if status != 0 || result.is_null() || entry.pw_name.is_null() {
            return None;
        }
        let name = unsafe { CStr::from_ptr(entry.pw_name) };
        return name
            .to_str()
            .ok()
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
    }
}

pub fn parse_label(text: &str) -> Result<(String, String)> {
    let Some((key, value)) = text.split_once('=') else {
        return Err(CliError::usage(format!(
            "invalid label {text:?}: write labels as KEY=VALUE"
        )));
    };
    let key = key.trim();
    if key.is_empty() {
        return Err(CliError::usage(format!(
            "invalid label {text:?}: the key is empty"
        )));
    }
    Ok((key.to_owned(), value.to_owned()))
}

pub fn parse_labels(labels: &[String]) -> Result<BTreeMap<String, String>> {
    let mut parsed = BTreeMap::new();
    for label in labels {
        let (key, value) = parse_label(label)?;
        if parsed.insert(key.clone(), value).is_some() {
            return Err(CliError::usage(format!("the label {key:?} is given twice")));
        }
    }
    Ok(parsed)
}

pub fn stack_labels(labels: &[String], purpose: Option<&str>) -> Result<BTreeMap<String, String>> {
    let mut parsed = parse_labels(labels)?;
    if let Some(purpose) = purpose {
        if parsed.contains_key(PURPOSE_LABEL) {
            return Err(CliError::usage(
                "--purpose and -l purpose=… both set the purpose; give only one",
            ));
        }
        parsed.insert(PURPOSE_LABEL.to_owned(), purpose.to_owned());
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_key_value_pairs() {
        assert_eq!(
            parse_label("ticket=SHOP-412").unwrap(),
            ("ticket".to_owned(), "SHOP-412".to_owned())
        );
        assert_eq!(
            parse_label("note=a=b").unwrap(),
            ("note".to_owned(), "a=b".to_owned())
        );
        assert!(parse_label("ticket").is_err());
        assert!(parse_label("=x").is_err());
        assert!(parse_labels(&["a=1".to_owned(), "a=2".to_owned()]).is_err());
    }

    #[test]
    fn purpose_is_a_label() {
        let labels = stack_labels(&["a=1".to_owned()], Some("review")).unwrap();
        assert_eq!(
            labels.get(PURPOSE_LABEL).map(String::as_str),
            Some("review")
        );
        assert!(stack_labels(&["purpose=x".to_owned()], Some("y")).is_err());
    }

    #[test]
    fn the_os_user_is_found() {
        assert!(os_user().is_some());
    }
}
