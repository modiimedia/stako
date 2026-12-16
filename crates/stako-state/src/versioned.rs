use std::path::Path;

use arri::{Decode, Encode, Value};

use crate::error::{Error, Result};
use crate::fsutil;

pub(crate) fn decode<T: Decode>(path: &Path, bytes: &[u8], expected: u32) -> Result<T> {
    let corrupt = |message: String| Error::Corrupt {
        path: path.to_path_buf(),
        message,
    };
    let value: Value = arri::json::from_slice(bytes).map_err(|error| corrupt(error.to_string()))?;
    let version = value
        .get("version")
        .and_then(Value::as_number)
        .and_then(|number| number.as_u64())
        .ok_or_else(|| corrupt("missing or invalid \"version\"".to_string()))?;
    if version != u64::from(expected) {
        return Err(Error::UnsupportedVersion {
            path: path.to_path_buf(),
            version: u32::try_from(version).unwrap_or(u32::MAX),
        });
    }
    arri::from_value(value).map_err(|error| corrupt(error.to_string()))
}

pub(crate) fn read<T: Decode>(path: &Path, expected: u32) -> Result<Option<T>> {
    match fsutil::read_optional(path)? {
        Some(bytes) => decode(path, &bytes, expected).map(Some),
        None => Ok(None),
    }
}

pub(crate) fn write<T: Encode>(path: &Path, value: &T) -> Result<()> {
    let mut bytes = arri::json::to_vec(value).map_err(|error| Error::Encode {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    bytes.push(b'\n');
    fsutil::write_atomic(path, &bytes)
}
