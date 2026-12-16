use std::time::SystemTime;

use crate::error::{Error, Result};
use crate::fsutil;
use crate::paths::Paths;

pub fn record_activity(paths: &Paths, id: &str) -> Result<()> {
    record_activity_at(paths, id, SystemTime::now())
}

pub fn record_activity_at(paths: &Paths, id: &str, at: SystemTime) -> Result<()> {
    if !paths.stack_dir(id).is_dir() {
        return Err(Error::StackNotFound(id.to_string()));
    }
    let text = format!("{}\n", humantime::format_rfc3339_millis(at));
    fsutil::write_atomic(&paths.activity_path(id), text.as_bytes())
}

pub fn last_activity(paths: &Paths, id: &str) -> Result<Option<SystemTime>> {
    let path = paths.activity_path(id);
    let Some(bytes) = fsutil::read_optional(&path)? else {
        return Ok(None);
    };
    Ok(std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| humantime::parse_rfc3339(text.trim()).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn records_and_reads_activity() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_root(dir.path()).unwrap();
        assert!(matches!(
            record_activity(&paths, "abcd1234"),
            Err(Error::StackNotFound(_))
        ));
        std::fs::create_dir_all(paths.stack_dir("abcd1234")).unwrap();
        assert_eq!(last_activity(&paths, "abcd1234").unwrap(), None);
        let at = SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        record_activity_at(&paths, "abcd1234", at).unwrap();
        assert_eq!(last_activity(&paths, "abcd1234").unwrap(), Some(at));
        record_activity(&paths, "abcd1234").unwrap();
        assert!(last_activity(&paths, "abcd1234").unwrap().unwrap() > at);
    }
}
