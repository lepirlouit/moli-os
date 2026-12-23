//! When an alarm rings, and what its dawn looks like: no clock, no house,
//! only the rules.

use jiff::civil::{Date, Weekday};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, Zoned};

/// What the person set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Hours and minutes of the music.
    pub time: (i8, i8),
    pub on: bool,
    pub saturday: bool,
    pub sunday: bool,
}

/// `HH:MM`, 00:00 to 23:59.
#[must_use]
pub fn parse_time(text: &str) -> Option<(i8, i8)> {
    let (h, m) = text.trim().split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let (h, m) = (h.parse::<i8>().ok()?, m.parse::<i8>().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h, m))
}

#[must_use]
pub fn show_time((h, m): (i8, i8)) -> String {
    format!("{h:02}:{m:02}")
}

/// Whether the alarm rings that day.
fn rings_on(s: &Settings, day: Date) -> bool {
    match day.weekday() {
        Weekday::Saturday => s.saturday,
        Weekday::Sunday => s.sunday,
        _ => true,
    }
}

/// The next ring whose moment (the music) is not past by more than
/// `late`; `None` when the alarm is off.
#[must_use]
pub fn next_ring(
    s: &Settings,
    now: Timestamp,
    tz: &TimeZone,
    late: SignedDuration,
) -> Option<Zoned> {
    if !s.on {
        return None;
    }
    let today = now.to_zoned(tz.clone()).date();
    (0..9).find_map(|n| {
        let day = today.checked_add(jiff::Span::new().days(n)).ok()?;
        if !rings_on(s, day) {
            return None;
        }
        let at = day.at(s.time.0, s.time.1, 0, 0).to_zoned(tz.clone()).ok()?;
        (at.timestamp() + late > now).then_some(at)
    })
}

/// Whether to ring: the person's own place (`home`), else what the house
/// network says (`fallback`); unknown both: it rings (better woken in vain
/// than not at all).
#[must_use]
pub fn rings(home: Option<bool>, fallback: Option<bool>) -> bool {
    home.or(fallback) != Some(false)
}

/// The dawn at `x` (0 to 1): a brightness (1 to 100 %) and a colour, from
/// a dim red to a warm white.
#[must_use]
pub fn dawn(x: f64) -> (u8, String) {
    let x = x.clamp(0.0, 1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 0..=255
    let c = |from: f64, to: f64| (from + (to - from) * x).round() as u8;
    let brightness = c(1.0, 100.0).max(1);
    (
        brightness,
        format!("#{:02x}{:02x}{:02x}", 255, c(60.0, 255.0), c(10.0, 241.0)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tz() -> TimeZone {
        TimeZone::get("Europe/Brussels").unwrap()
    }

    fn at(text: &str) -> Timestamp {
        jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", text)
            .unwrap()
            .to_zoned(tz())
            .unwrap()
            .timestamp()
    }

    fn settings(on: bool, saturday: bool, sunday: bool) -> Settings {
        Settings {
            time: (7, 50),
            on,
            saturday,
            sunday,
        }
    }

    fn next(s: &Settings, now: &str) -> Option<String> {
        next_ring(s, at(now), &tz(), SignedDuration::from_mins(2))
            .map(|z| z.strftime("%Y-%m-%d %H:%M").to_string())
    }

    #[test]
    fn a_time_is_hours_and_minutes() {
        assert_eq!(parse_time("07:50"), Some((7, 50)));
        assert_eq!(parse_time(" 23:59 "), Some((23, 59)));
        for wrong in ["7:50", "24:00", "07:60", "0750", "", "aa:bb"] {
            assert_eq!(parse_time(wrong), None, "{wrong}");
        }
        assert_eq!(show_time((7, 5)), "07:05");
    }

    #[test]
    fn the_next_ring_skips_the_weekend_unless_asked() {
        // 2026-12-25 is a Friday.
        let s = settings(true, false, false);
        assert_eq!(
            next(&s, "2026-12-25 06:00").as_deref(),
            Some("2026-12-25 07:50")
        );
        assert_eq!(
            next(&s, "2026-12-25 07:51").as_deref(),
            Some("2026-12-25 07:50"),
            "just begun"
        );
        assert_eq!(
            next(&s, "2026-12-25 07:53").as_deref(),
            Some("2026-12-28 07:50")
        );
        let s = settings(true, false, true);
        assert_eq!(
            next(&s, "2026-12-25 08:00").as_deref(),
            Some("2026-12-27 07:50")
        );
        assert_eq!(next(&settings(false, true, true), "2026-12-25 06:00"), None);
    }

    #[test]
    fn a_ring_keeps_the_house_s_hour_across_a_clock_change() {
        // 2027-03-28: the clocks go forward at 02:00.
        let s = Settings {
            time: (7, 0),
            on: true,
            saturday: true,
            sunday: true,
        };
        let z = next_ring(&s, at("2027-03-28 01:00"), &tz(), SignedDuration::ZERO).unwrap();
        assert_eq!(z.strftime("%H:%M %:z").to_string(), "07:00 +02:00");
    }

    #[test]
    fn it_rings_unless_someone_is_known_away() {
        assert!(rings(Some(true), Some(false)), "the phone's place first");
        assert!(!rings(Some(false), Some(true)));
        assert!(!rings(None, Some(false)), "then the network");
        assert!(rings(None, None), "nothing known: it rings");
    }

    #[test]
    fn a_dawn_goes_from_dim_red_to_warm_white() {
        assert_eq!(dawn(0.0), (1, "#ff3c0a".to_owned()));
        assert_eq!(dawn(1.0), (100, "#fffff1".to_owned()));
        assert_eq!(dawn(2.0), dawn(1.0));
        assert!(dawn(0.5).0 > 40 && dawn(0.5).0 < 60);
    }
}
