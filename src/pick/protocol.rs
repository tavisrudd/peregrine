//! Bounded version-1 picker wire admission for external native consumers.
use super::PickResult;
use crate::platform::ffi::OsStringExt;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use std::path::PathBuf;

pub(crate) const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_RECORDS: usize = 4096;
const MAX_PATH_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct Record {
    version: u64,
    kind: String,
    path_bytes_base64: String,
    #[serde(default, deserialize_with = "present_path")]
    path: Option<String>,
    line: Option<u64>,
    column: Option<u64>,
    byte: Option<u64>,
    column_unit: Option<String>,
}

fn present_path<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Vec<PickResult>, String> {
    if bytes.len() > MAX_BYTES {
        return Err("picker output exceeds the byte limit".to_owned());
    }
    let mut records = Vec::new();
    let mut retained = 0usize;
    for line in bytes
        .strip_suffix(b"\n")
        .unwrap_or(bytes)
        .split(|byte| *byte == b'\n')
    {
        if records.len() == MAX_RECORDS {
            return Err("too many picker results".to_owned());
        }
        let record: Record = serde_json::from_slice(line).map_err(|error| error.to_string())?;
        if record.version != 1 {
            return Err("unsupported picker record version".to_owned());
        }
        let raw = STANDARD
            .decode(record.path_bytes_base64)
            .map_err(|error| error.to_string())?;
        if !raw.starts_with(b"/") || raw.contains(&0) {
            return Err("picker path must be absolute and NUL-free".to_owned());
        }
        if record.path.is_some_and(|path| path.as_bytes() != raw) {
            return Err("picker path disagrees with authoritative bytes".to_owned());
        }
        retained = retained.saturating_add(raw.len());
        if retained > MAX_PATH_BYTES {
            return Err("picker arguments exceed the retained path limit".to_owned());
        }
        let path = PathBuf::from(std::ffi::OsString::from_vec(raw));
        let coordinate = |value: Option<u64>, minimum| {
            value
                .filter(|value| *value >= minimum)
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| "invalid picker location coordinate".to_owned())
        };
        records.push(match record.kind.as_str() {
            "file" => PickResult::File { path },
            "directory" => PickResult::Directory { path },
            "location" => {
                if record.column_unit.as_deref() != Some("unicode-scalar") {
                    return Err("unsupported picker column unit".to_owned());
                }
                PickResult::Location {
                    path,
                    line: coordinate(record.line, 1)?,
                    column: coordinate(record.column, 1)?,
                    byte: coordinate(record.byte, 0)?,
                }
            }
            _ => return Err("unsupported picker result kind".to_owned()),
        });
    }
    if records.is_empty() {
        return Err("picker output needs a nonempty record batch".to_owned());
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_batches_never_return_partial_results() {
        let good = r#"{"version":1,"kind":"file","path_bytes_base64":"L3RtcC9h"}"#;
        for bad in ["{}", "", r#"{"version":1,"version":1}"#] {
            assert!(decode(format!("{good}\n{bad}\n").as_bytes()).is_err());
        }
        assert!(decode(&[]).is_err());
    }
    #[test]
    fn location_coordinates_and_authoritative_path_are_checked() {
        let good = r#"{"version":1,"kind":"location","path_bytes_base64":"L3RtcC9h","path":"/tmp/a","line":3,"column":7,"byte":0,"column_unit":"unicode-scalar"}"#;
        assert!(matches!(
            decode(good.as_bytes()).unwrap()[0],
            PickResult::Location {
                line: 3,
                column: 7,
                ..
            }
        ));
        for bad in [
            good.replace("\"line\":3", "\"line\":true"),
            good.replace("/tmp/a", "/tmp/b"),
            good.replace("unicode-scalar", "byte"),
        ] {
            assert!(decode(bad.as_bytes()).is_err());
        }
    }
}
