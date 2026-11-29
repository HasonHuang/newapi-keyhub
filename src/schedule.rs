use std::str::FromStr;

use chrono::{DateTime, Duration, NaiveTime, TimeZone};
use cron::Schedule;
use thiserror::Error;

#[derive(Debug, Clone)]
pub enum ScheduleSpec {
    Daily(NaiveTime),
    Cron(Box<Schedule>),
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScheduleError {
    #[error("schedule must not be empty")]
    Empty,
    #[error("daily time must use HH:MM:SS, got {0}")]
    InvalidDaily(String),
    #[error("cron expression must have 5, 6, or 7 fields, got {0}")]
    CronFieldCount(usize),
    #[error("invalid cron expression: {0}")]
    InvalidCron(String),
}

impl ScheduleSpec {
    pub fn parse(expression: &str) -> Result<Self, ScheduleError> {
        let trimmed = expression.trim();
        if trimmed.is_empty() {
            return Err(ScheduleError::Empty);
        }
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if trimmed.contains(':') {
            if fields.len() != 1 {
                return Err(ScheduleError::InvalidDaily(trimmed.to_string()));
            }
            let time = NaiveTime::parse_from_str(trimmed, "%H:%M:%S")
                .map_err(|_| ScheduleError::InvalidDaily(trimmed.to_string()))?;
            return Ok(Self::Daily(time));
        }

        let normalized = match fields.len() {
            5 => format!("0 {trimmed}"),
            6 | 7 => trimmed.to_string(),
            count => return Err(ScheduleError::CronFieldCount(count)),
        };
        Schedule::from_str(&normalized)
            .map(|schedule| Self::Cron(Box::new(schedule)))
            .map_err(|error| ScheduleError::InvalidCron(error.to_string()))
    }

    pub fn next_after<Tz: TimeZone>(&self, after: &DateTime<Tz>) -> Option<DateTime<Tz>> {
        match self {
            Self::Daily(time) => next_daily_after(*time, after),
            Self::Cron(schedule) => schedule.after(after).next(),
        }
    }
}

pub fn next_daily_after<Tz: TimeZone>(
    time: NaiveTime,
    after: &DateTime<Tz>,
) -> Option<DateTime<Tz>> {
    let timezone = after.timezone();
    let date = after.date_naive();
    for day_offset in 0..=3 {
        let date = date + Duration::days(day_offset);
        if let Some(candidate) = timezone
            .from_local_datetime(&date.and_time(time))
            .earliest()
            && candidate > *after
        {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use chrono::{Datelike, FixedOffset, TimeZone, Timelike, Utc};

    use super::*;

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn parses_daily_time() {
        let spec = ScheduleSpec::parse("00:00:00").unwrap();
        assert!(matches!(spec, ScheduleSpec::Daily(_)));
        assert_eq!(
            ScheduleSpec::parse("23:59:59")
                .unwrap()
                .next_after(&utc("2026-01-01T00:00:00Z"))
                .unwrap()
                .to_string(),
            "2026-01-01 23:59:59 UTC"
        );
    }

    #[test]
    fn rejects_invalid_daily_time() {
        assert!(matches!(
            ScheduleSpec::parse("25:00:00"),
            Err(ScheduleError::InvalidDaily(_))
        ));
        assert!(matches!(
            ScheduleSpec::parse("12:30"),
            Err(ScheduleError::InvalidDaily(_))
        ));
    }

    #[test]
    fn next_daily_time_uses_next_occurrence() {
        let noon = NaiveTime::from_hms_opt(12, 0, 0).unwrap();
        let now = utc("2026-01-01T10:00:00Z");
        assert_eq!(
            next_daily_after(noon, &now).unwrap().to_rfc3339(),
            "2026-01-01T12:00:00+00:00"
        );

        let now = utc("2026-01-01T13:00:00Z");
        assert_eq!(
            next_daily_after(noon, &now).unwrap().to_rfc3339(),
            "2026-01-02T12:00:00+00:00"
        );

        let exact = utc("2026-01-01T12:00:00Z");
        assert_eq!(
            next_daily_after(noon, &exact).unwrap().to_rfc3339(),
            "2026-01-02T12:00:00+00:00"
        );
    }

    #[test]
    fn daily_time_respects_fixed_offset() {
        let tz = FixedOffset::east_opt(8 * 3600).unwrap();
        let now = tz.with_ymd_and_hms(2026, 1, 1, 23, 0, 0).unwrap();
        let at = NaiveTime::from_hms_opt(0, 0, 0).unwrap();
        let next = next_daily_after(at, &now).unwrap();
        assert_eq!(next.hour(), 0);
        assert_eq!(next.day(), 2);
        assert_eq!(next.offset().local_minus_utc(), 8 * 3600);
    }

    #[test]
    fn parses_standard_five_field_cron() {
        let spec = ScheduleSpec::parse("0 0 * * *").unwrap();
        assert!(matches!(spec, ScheduleSpec::Cron(_)));
        let next = spec.next_after(&utc("2026-01-01T00:00:00Z")).unwrap();
        assert_eq!(next.to_rfc3339(), "2026-01-02T00:00:00+00:00");
    }

    #[test]
    fn parses_six_field_cron_with_seconds() {
        let spec = ScheduleSpec::parse("*/10 * * * * *").unwrap();
        let next = spec.next_after(&utc("2026-01-01T12:00:01Z")).unwrap();
        assert_eq!(next.to_rfc3339(), "2026-01-01T12:00:10+00:00");
    }

    #[test]
    fn parses_seven_field_cron_with_year() {
        let spec = ScheduleSpec::parse("0 0 0 1 1 * 2027").unwrap();
        let next = spec.next_after(&utc("2026-01-01T00:00:00Z")).unwrap();
        assert_eq!(next.to_rfc3339(), "2027-01-01T00:00:00+00:00");
    }

    #[test]
    fn rejects_bad_cron() {
        assert!(matches!(
            ScheduleSpec::parse("* * *"),
            Err(ScheduleError::CronFieldCount(3))
        ));
        assert!(matches!(
            ScheduleSpec::parse("not a cron"),
            Err(ScheduleError::CronFieldCount(3))
        ));
        assert!(matches!(
            ScheduleSpec::parse("99 * * * * *"),
            Err(ScheduleError::InvalidCron(_))
        ));
    }

    #[test]
    fn rejects_empty_expression() {
        assert_eq!(
            ScheduleSpec::parse("   ").unwrap_err(),
            ScheduleError::Empty
        );
    }
}
