use super::*;
use std::time::{Duration, UNIX_EPOCH};

/// America/Denver rules as a POSIX TZ string, independent of the host zone.
const DENVER: &str = "MST7MDT,M3.2.0,M11.1.0";

fn denver() -> TimeZone {
    TimeZone::posix(DENVER).unwrap()
}

fn instant(seconds: u64, nanos: u32) -> Zoned {
    in_zone(UNIX_EPOCH + Duration::new(seconds, nanos), &denver())
}

fn utc(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> u64 {
    jiff::civil::date(year, month, day)
        .at(hour, minute, 0, 0)
        .to_zoned(TimeZone::UTC)
        .unwrap()
        .timestamp()
        .as_second() as u64
}

/// Expected strings were recorded from the chrono implementation on main for
/// the same instants and the same zone rules, so these pin byte equality.
#[test]
fn stamps_match_the_recorded_chrono_output_across_daylight_saving() {
    // (seconds since epoch, nanoseconds, RFC 3339, file information)
    let recorded = [
        (
            1_772_960_399,
            999_999_999,
            "2026-03-08T01:59:59.999-07:00",
            "2026-03-08 01:59:59 -07:00",
        ),
        (
            1_772_960_400,
            1_500_000,
            "2026-03-08T03:00:00.001-06:00",
            "2026-03-08 03:00:00 -06:00",
        ),
        (
            1_793_519_999,
            999_000_000,
            "2026-11-01T01:59:59.999-06:00",
            "2026-11-01 01:59:59 -06:00",
        ),
        (
            1_793_520_000,
            0,
            "2026-11-01T01:00:00.000-07:00",
            "2026-11-01 01:00:00 -07:00",
        ),
        (
            1_794_932_165,
            123_456_789,
            "2026-11-17T09:16:05.123-07:00",
            "2026-11-17 09:16:05 -07:00",
        ),
    ];
    for (seconds, nanos, rfc3339, info) in recorded {
        let time = instant(seconds, nanos);
        assert_eq!(rfc3339_millis(&time), rfc3339);
        assert_eq!(date_second_offset(&time), info);
        assert_eq!(date_minute(&time), info[..16]);
    }
    assert_eq!(
        clock_millis(&instant(1_794_932_165, 123_456_789)),
        "09:16:05.123"
    );
    assert_eq!(
        rfc3339_millis(&in_zone(UNIX_EPOCH, &TimeZone::UTC)),
        "1970-01-01T00:00:00.000+00:00"
    );
}

#[test]
fn modified_labels_match_the_recorded_chrono_output() {
    let label = |modified: u64, now: u64| {
        crate::tui::format_modified_label(&instant(modified, 0), &instant(now, 0))
    };
    let now = utc(2026, 11, 17, 16, 16);
    let now = now + 5;
    // Current year, within two local days.
    assert_eq!(label(utc(2026, 11, 16, 6, 30), now), "11-15 23:30");
    // Current year, older.
    assert_eq!(label(utc(2026, 3, 1, 12, 0), now), "03-01");
    // Past year, within two local days of the new year.
    assert_eq!(
        label(utc(2026, 12, 31, 20, 0), utc(2027, 1, 1, 20, 0)),
        "2026-12-31 13:00"
    );
    // Past year, older.
    assert_eq!(label(utc(2025, 6, 30, 12, 0), now), "2025-06-30");
    // Local calendar days decide recency: two days back is recent, three is not.
    assert_eq!(
        label(utc(2026, 11, 15, 7, 0), utc(2026, 11, 17, 16, 0)),
        "11-15 00:00"
    );
    assert_eq!(
        label(utc(2026, 11, 14, 7, 0), utc(2026, 11, 17, 16, 0)),
        "11-14"
    );
    // Across the spring transition.
    assert_eq!(
        label(1_772_960_399, 1_772_960_401),
        "03-08 01:59",
        "a label an instant before the jump"
    );
    assert_eq!(
        label(utc(2026, 3, 7, 8, 0), utc(2026, 3, 9, 6, 59)),
        "03-07 01:00"
    );
}

/// The captured zone wins: after capture, a changed `TZ` neither reaches the
/// formatting nor needs another environment read.
#[test]
fn captured_zone_survives_a_changed_tz() {
    if !crate::test_fixtures::run_isolated(
        "tui::local_time::tests::captured_zone_survives_a_changed_tz",
        |command| {
            command.env("TZ", DENVER);
        },
    ) {
        return;
    }
    let time = UNIX_EPOCH + Duration::new(1_794_932_165, 123_456_789);
    assert_eq!(rfc3339_millis(&at(time)), "2026-11-17T09:16:05.123-07:00");
    // SAFETY: the isolated child runs this test alone.
    unsafe { std::env::set_var("TZ", "UTC") };
    assert_eq!(rfc3339_millis(&at(time)), "2026-11-17T09:16:05.123-07:00");
    assert_eq!(rfc3339_millis(&at(time)), rfc3339_millis(&at(time)));
    assert_eq!(date_second_offset(&at(time)), "2026-11-17 09:16:05 -07:00");
}
