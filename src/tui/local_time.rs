//! The one owner of local wall-clock time.
//!
//! The system zone, with its daylight-saving rules, is resolved once by the
//! startup environment capture ([`super::bootstrap::time_zone`]). Every
//! conversion of an instant to local time and every local-time format goes
//! through this module, on the UI thread and on workers alike, so nothing
//! reads `TZ` or probes `/etc/localtime` after startup. A change of the
//! system zone during a session is followed only after a restart.

use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};
use std::time::SystemTime;

/// The current instant in the captured zone.
pub(super) fn now() -> Zoned {
    Timestamp::now().to_zoned(super::bootstrap::time_zone().clone())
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
