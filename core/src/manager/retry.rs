use std::hash::{BuildHasher, RandomState};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct RetryPolicy {
    /// Number of automatic retries allowed for a newly queued download.
    pub max_retries: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(30),
        }
    }
}

pub(super) fn retry_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Delay {
    Automatic(Duration),
    Deferred(Duration),
}

pub(super) fn delay(policy: &RetryPolicy, used: u32, retry_after: Option<&str>) -> Delay {
    let entropy = RandomState::new().hash_one(used);
    delay_at(policy, used, retry_after, SystemTime::now(), entropy)
}

fn delay_at(
    policy: &RetryPolicy,
    used: u32,
    retry_after: Option<&str>,
    now: SystemTime,
    entropy: u64,
) -> Delay {
    let exponent = 1u32 << used.min(31);
    let base = policy
        .base_delay
        .saturating_mul(exponent)
        .min(policy.max_delay);
    let jitter_ms = (base.as_millis() / 4).min(u64::MAX as u128 - 1) as u64;
    let delay = base.saturating_add(Duration::from_millis(entropy % (jitter_ms + 1)));
    let server = retry_after
        .and_then(|value| retry_after_at(value, now))
        .unwrap_or_default();
    if server > policy.max_delay {
        Delay::Deferred(server)
    } else {
        Delay::Automatic(delay.min(policy.max_delay).max(server))
    }
}

fn retry_after_at(value: &str, now: SystemTime) -> Option<Duration> {
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(Duration::from_secs(value.parse().unwrap_or(u64::MAX)));
    }
    let seconds = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let now_days = seconds / 86_400;
    let current_year = (1970..=9999)
        .rev()
        .find(|year| days_before_year(*year) - days_before_year(1970) <= now_days as i64)?;
    let date = parse_date(value, current_year)?;
    Some(
        (UNIX_EPOCH + Duration::from_secs(date))
            .duration_since(now)
            .unwrap_or_default(),
    )
}

fn days_before_year(year: i64) -> i64 {
    let prior = year - 1;
    prior * 365 + prior / 4 - prior / 100 + prior / 400
}

fn parse_date(value: &str, current_year: i64) -> Option<u64> {
    let words: Vec<_> = value.split_ascii_whitespace().collect();
    let (day, month, year, time) = match words.as_slice() {
        [weekday, day, month, year, time, "GMT"] if weekday.ends_with(',') && year.len() == 4 => {
            (*day, *month, year.parse::<i64>().ok()?, *time)
        }
        [weekday, date, time, "GMT"] if weekday.ends_with(',') => {
            let mut parts = date.split('-');
            let day = parts.next()?;
            let month = parts.next()?;
            let short = parts.next()?;
            if parts.next().is_some() || short.len() != 2 {
                return None;
            }
            let mut year = current_year / 100 * 100 + short.parse::<i64>().ok()?;
            if year > current_year + 50 {
                year -= 100;
            }
            (day, month, year, *time)
        }
        [_, month, day, time, year] if year.len() == 4 => {
            (*day, *month, year.parse::<i64>().ok()?, *time)
        }
        _ => return None,
    };
    if !(1970..=9999).contains(&year) {
        return None;
    }
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|name| *name == month)?;
    let day: i64 = day.parse().ok()?;
    let mut lengths = [31i64, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
        lengths[1] = 29;
    }
    if !(1..=lengths[month]).contains(&day) {
        return None;
    }
    let mut fields = time.split(':').map(|part| {
        if part.len() == 2 {
            part.parse::<u64>().ok()
        } else {
            None
        }
    });
    let hour = fields.next()??;
    let minute = fields.next()??;
    let second = fields.next()??;
    if hour > 23 || minute > 59 || second > 60 || fields.next().is_some() {
        return None;
    }
    let days = days_before_year(year) - days_before_year(1970)
        + lengths[..month].iter().sum::<i64>()
        + day
        - 1;
    Some(days as u64 * 86_400 + hour * 3600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_dates_and_seconds_are_bounded() {
        let now = UNIX_EPOCH + Duration::from_secs(784_111_770);
        for date in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            assert_eq!(retry_after_at(date, now), Some(Duration::from_secs(7)));
        }
        let policy = RetryPolicy::default();
        assert_eq!(
            delay_at(
                &RetryPolicy {
                    max_delay: Duration::from_secs(2),
                    ..policy.clone()
                },
                0,
                Some("Sun, 06 Nov 1994 08:49:37 GMT"),
                now,
                0
            ),
            Delay::Deferred(Duration::from_secs(7))
        );
        assert_eq!(
            delay_at(&policy, 0, Some("9"), now, 0),
            Delay::Automatic(Duration::from_secs(9))
        );
        assert_eq!(
            delay_at(&policy, 0, Some("999999999999999999999999"), now, 0),
            Delay::Deferred(Duration::from_secs(u64::MAX))
        );
        assert_eq!(
            delay_at(&policy, 2, Some("invalid"), now, 0),
            Delay::Automatic(Duration::from_secs(4))
        );
        assert!(matches!(delay_at(&policy, 2, None, now, 750),
            Delay::Automatic(delay) if delay <= Duration::from_secs(5)));
        assert_eq!(
            delay_at(&policy, u32::MAX, None, now, 100),
            Delay::Automatic(policy.max_delay)
        );
    }
}
