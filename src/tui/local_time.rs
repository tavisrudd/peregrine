//! The one owner of local wall-clock time.
//!
//! The system zone, with its daylight-saving rules, is resolved once per
//! process ([`super::bootstrap::time_zone`]) from the `TZ` captured at startup
//! or else `/etc/localtime`, by the viewer's startup prefetch or by the first
//! conversion, whichever comes first. Every
//! conversion of an instant to local time and every local-time format goes
//! through this module, on the UI thread and on workers alike, so nothing
//! reads `TZ` after startup and the zone is read at most once. A change of the
//! system zone during a session is followed only after a restart.

use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};
use std::time::SystemTime;

/// Where Unix systems keep the system zone when `TZ` is unset.
pub(super) const LOCALTIME: &str = "/etc/localtime";

/// The system zone from the TZif file at `path` (normally [`LOCALTIME`]),
/// named after the part of its link target that follows `zoneinfo/`.
///
/// Unlike `TimeZone::system`, this never opens jiff's zone database, whose
/// first use walks every directory of the zoneinfo tree to list zone names;
/// only the one file is read. Names label the zone and are not displayed, so
/// a file that is not such a link is labelled `localtime`. A missing or
/// unreadable file gives UTC, as `TimeZone::system` does.
pub(super) fn localtime_zone(path: &std::path::Path) -> TimeZone {
    let Ok(data) = std::fs::read(path) else {
        return TimeZone::UTC;
    };
    let link = std::fs::read_link(path).ok();
    let name = link
        .as_deref()
        .and_then(std::path::Path::to_str)
        .and_then(|target| {
            let needle = "zoneinfo/";
            target
                .rfind(needle)
                .map(|start| &target[start + needle.len()..])
        })
        .filter(|name| !name.is_empty())
        .unwrap_or("localtime");
    TimeZone::tzif(name, &data).unwrap_or(TimeZone::UTC)
}

/// The zone an explicit `TZ` value names, read as jiff reads it: a leading
/// `:` is dropped, an absolute path is a TZif file, a name comes from the zone
/// database (whose first use walks the zoneinfo tree, on whichever thread
/// resolves the zone), and anything else is a POSIX rule. An empty or
/// unusable value gives UTC.
pub(super) fn tz_zone(value: &std::ffi::OsStr) -> TimeZone {
    let Some(value) = value.to_str() else {
        return TimeZone::UTC;
    };
    let value = value.strip_prefix(':').unwrap_or(value);
    if value.is_empty() {
        return TimeZone::UTC;
    }
    if value.starts_with('/') {
        return localtime_zone(std::path::Path::new(value));
    }
    jiff::tz::db()
        .get(value)
        .or_else(|_| TimeZone::posix(value))
        .unwrap_or(TimeZone::UTC)
}

/// The current instant in the captured zone.
pub(super) fn now() -> Zoned {
    Timestamp::now().to_zoned(super::bootstrap::time_zone().clone())
}

/// A recorded instant in the captured zone.
pub(super) fn of(instant: Timestamp) -> Zoned {
    instant.to_zoned(super::bootstrap::time_zone().clone())
}

/// A file or log instant in the captured zone.
pub(super) fn at(instant: SystemTime) -> Zoned {
    in_zone(instant, super::bootstrap::time_zone())
}

/// An instant in a given zone; times before the epoch or beyond jiff's range
/// clamp to its bounds.
pub(super) fn in_zone(instant: SystemTime, zone: &TimeZone) -> Zoned {
    Timestamp::try_from(instant)
        .unwrap_or_else(|_| {
            if instant < SystemTime::UNIX_EPOCH {
                Timestamp::MIN
            } else {
                Timestamp::MAX
            }
        })
        .to_zoned(zone.clone())
}

/// An RFC 3339 stamp with millisecond precision and a numeric offset, such as
/// `2026-11-17T09:16:05.123-07:00` (an offset of zero is `+00:00`).
pub(super) fn rfc3339_millis(time: &Zoned) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%S.%3f%:z").to_string()
}

/// Time of day with milliseconds, as a message log entry shows it.
pub(super) fn clock_millis(time: &Zoned) -> String {
    time.strftime("%H:%M:%S%.3f").to_string()
}

/// Date and minute, as the selection details show it.
pub(super) fn date_minute(time: &Zoned) -> String {
    time.strftime("%Y-%m-%d %H:%M").to_string()
}

/// Date, second and numeric offset, as full file information shows it.
pub(super) fn date_second_offset(time: &Zoned) -> String {
    time.strftime("%Y-%m-%d %H:%M:%S %:z").to_string()
}

#[cfg(test)]
mod tests;
