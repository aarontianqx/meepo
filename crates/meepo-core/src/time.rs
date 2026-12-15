//! Time as the model reads it: ISO 8601 in a named IANA timezone, with its UTC offset.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::DomainError;

/// Fails unless `name` is an IANA timezone this build knows (the database is bundled, so the
/// answer does not depend on the host).
pub fn validate_timezone(name: &str) -> Result<(), DomainError> {
    TimeZone::get(name)
        .map(drop)
        .map_err(|_| DomainError::Validation(format!("unknown timezone {name:?}")))
}

/// `2026-12-12T20:20:00+08:00`: the instant `ms` (Unix milliseconds) to the second in `timezone`.
/// An unknown timezone or an instant outside the supported range falls back to UTC (`+00:00`), so
/// a turn is never blocked on formatting.
pub fn format_time(ms: i64, timezone: &str) -> String {
    let zone = TimeZone::get(timezone).unwrap_or(TimeZone::UTC);
    let instant = Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH);
    instant
        .to_zoned_datetime(zone)
        .strftime("%Y-%m-%dT%H:%M:%S%:z")
        .to_string()
}

/// The instant of an ISO 8601 time that carries a UTC offset (`2026-11-17T09:00:00+08:00` or
/// `...Z`), in Unix milliseconds. A time without an offset is refused rather than read in a
/// guessed zone.
pub fn parse_instant(text: &str) -> Result<i64, DomainError> {
    text.trim()
        .parse::<Timestamp>()
        .map(Timestamp::as_millisecond)
        .map_err(|_| {
            DomainError::Validation(format!(
                "invalid time {text:?}: use ISO 8601 with a UTC offset, e.g. \"2026-11-17T09:00:00+08:00\""
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instants_render_with_the_offset_of_their_zone() {
        assert_eq!(format_time(0, "UTC"), "1970-01-01T00:00:00+00:00");
        assert_eq!(
            format_time(1_797_078_000_000, "Asia/Shanghai"),
            "2026-12-12T20:20:00+08:00"
        );
        // The same wall clock in winter and in summer shows the zone's own offset.
        assert_eq!(
            format_time(1_797_078_000_000, "America/New_York"),
            "2026-12-12T07:20:00-05:00"
        );
        assert_eq!(
            format_time(1_782_000_000_000, "America/New_York"),
            "2026-06-20T20:00:00-04:00"
        );
        assert_eq!(format_time(-1_000, "UTC"), "1969-12-31T23:59:59+00:00");
    }

    #[test]
    fn an_unknown_zone_formats_as_utc() {
        assert_eq!(format_time(0, "Mars/Olympus"), "1970-01-01T00:00:00+00:00");
    }

    #[test]
    fn a_time_needs_an_offset_to_be_read() {
        assert_eq!(
            parse_instant("2026-12-12T20:20:00+08:00"),
            Ok(1_797_078_000_000)
        );
        assert_eq!(parse_instant(" 1970-01-01T00:00:00Z "), Ok(0));
        for bad in [
            "2026-12-12T20:20:00",
            "2026-02-30T00:00:00Z",
            "tomorrow",
            "",
        ] {
            assert!(
                matches!(parse_instant(bad), Err(DomainError::Validation(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn only_known_zones_validate() {
        assert!(validate_timezone("Europe/Berlin").is_ok());
        assert!(validate_timezone("UTC").is_ok());
        assert!(matches!(
            validate_timezone("Mars/Olympus"),
            Err(DomainError::Validation(_))
        ));
    }
}
