//! Cron evaluation in a source's IANA time zone (five fields, see `domain::parse_cron`).
//!
//! DST follows croner (Vixie-cron/OCPS semantics): a fixed-time job whose wall-clock time
//! falls into a spring-forward gap runs once right after the gap; in a fall-back overlap it
//! runs once. Wildcard/interval jobs skip times inside a gap.

use jiff::Timestamp;

use crate::domain;

/// Missed ticks older than this are not looked at (they coalesce into one catch-up run
/// anyway); bounds the work after a long downtime.
const LOOKBACK_SECS: i64 = 31 * 24 * 3600;
/// Safety bound on the number of occurrences walked per evaluation.
const MAX_STEPS: usize = 100_000;

fn to1(t: Timestamp) -> jiff1::Timestamp {
    jiff1::Timestamp::from_second(t.as_second()).expect("timestamp in range")
}

fn from1(t: jiff1::Timestamp) -> Timestamp {
    Timestamp::from_second(t.as_second()).expect("timestamp in range")
}

pub struct Schedule {
    cron: croner::Cron,
    tz: jiff1::tz::TimeZone,
}

impl Schedule {
    pub fn parse(expr: &str, timezone: &str) -> Result<Self, String> {
        Ok(Self {
            cron: domain::parse_cron(expr)?,
            tz: jiff1::tz::TimeZone::get(timezone).map_err(|e| e.to_string())?,
        })
    }

    /// First occurrence strictly after `t`.
    pub fn next_after(&self, t: Timestamp) -> Option<Timestamp> {
        let z = to1(t).to_zoned_datetime(self.tz.clone());
        self.cron
            .find_next_occurrence(&z, false)
            .ok()
            .map(|z| from1(z.timestamp()))
    }

    /// The latest occurrence in `(last, now]`, if any. Several missed occurrences coalesce
    /// into this one (PLAN.md §5: one catch-up run, no backlog replay).
    pub fn due(&self, last: Timestamp, now: Timestamp) -> Option<Timestamp> {
        let start = last.max(Timestamp::from_second(now.as_second() - LOOKBACK_SECS).ok()?);
        let mut latest = None;
        let mut cursor = start;
        for _ in 0..MAX_STEPS {
            match self.next_after(cursor) {
                Some(next) if next <= now => {
                    latest = Some(next);
                    cursor = next;
                }
                _ => break,
            }
        }
        latest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn due_returns_latest_missed_tick_only() {
        let s = Schedule::parse("0 * * * *", "UTC").unwrap();
        let last = t("2026-01-01T00:00:00Z");
        assert_eq!(s.due(last, t("2026-01-01T00:59:59Z")), None);
        assert_eq!(
            s.due(last, t("2026-01-01T01:00:00Z")),
            Some(t("2026-01-01T01:00:00Z"))
        );
        // Five missed ticks coalesce into the latest one.
        assert_eq!(
            s.due(last, t("2026-01-01T05:30:00Z")),
            Some(t("2026-01-01T05:00:00Z"))
        );
        // Very long downtime: still exactly one, bounded work.
        assert_eq!(
            s.due(t("2020-01-01T00:00:00Z"), t("2026-01-01T05:30:00Z")),
            Some(t("2026-01-01T05:00:00Z"))
        );
    }

    #[test]
    fn local_time_and_dst() {
        // Melbourne: DST starts 2026-10-04 02:00 → 03:00 (+10 → +11),
        // ends 2026-04-05 03:00 → 02:00 (+11 → +10).
        let s = Schedule::parse("0 2 * * *", "Australia/Melbourne").unwrap();
        // Normal day: 02:00 AEST (+10) = 16:00 UTC the previous day.
        assert_eq!(
            s.next_after(t("2026-07-01T00:00:00Z")),
            Some(t("2026-07-01T16:00:00Z"))
        );
        // Spring forward: 02:00 does not exist; runs once right after the gap (03:00 +11).
        assert_eq!(
            s.next_after(t("2026-10-03T12:00:00Z")),
            Some(t("2026-10-03T16:00:00Z"))
        );
        // Fall back: 02:30 exists twice; a fixed-time job runs once.
        let s = Schedule::parse("30 2 * * *", "Australia/Melbourne").unwrap();
        let first = s.next_after(t("2026-04-04T12:00:00Z")).unwrap();
        assert_eq!(first, t("2026-04-04T15:30:00Z")); // 02:30 +11
        let second = s.next_after(first).unwrap();
        assert_eq!(second, t("2026-04-05T16:30:00Z")); // next day 02:30 +10
    }
}
