//! When to send a failed call again. The wait is the one the server asks for. When it asks for
//! none, the wait doubles with each retry, less a random part so that concurrent calls spread
//! out. After too many retries, or when the server asks for too long a wait, the call fails.

use std::time::{Duration, SystemTime};

use rig_core::error::{ErrorKind, ErrorReport};

/// What to do about a failed call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Send the same call again after this wait.
    Retry(Duration),
    /// The call failed in a way worth retrying, but the policy gives up, for this reason.
    GaveUp(String),
    /// The call failed in a way that sending it again meets again.
    Final,
}

/// How often and how long a failed call is retried.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetryPolicy {
    /// Retries of one call in a row before giving up.
    pub max_retries: u32,
    /// The first wait; each retry doubles it, up to `max_backoff`.
    pub first_backoff: Duration,
    /// The longest wait the policy picks itself.
    pub max_backoff: Duration,
    /// The longest wait a provider may ask for; past it the policy gives up.
    pub max_asked_wait: Duration,
    /// The most of each wait the policy picks that is randomly taken off, from 0 to 1.
    pub jitter: f64,
}

impl Default for RetryPolicy {
    fn default() -> RetryPolicy {
        RetryPolicy {
            max_retries: 4,
            first_backoff: Duration::from_secs(2),
            max_backoff: Duration::from_secs(30),
            max_asked_wait: Duration::from_secs(60),
            jitter: 0.25,
        }
    }
}

impl RetryPolicy {
    /// What to do about `report`, the failure of a call already retried `retries` times in a
    /// row, at `now`.
    pub fn verdict(&self, report: &ErrorReport, retries: u32, now: SystemTime) -> Verdict {
        if report.is_context_overflow()
            || !report.is_retryable()
            || report.kind == ErrorKind::Cancelled
        {
            return Verdict::Final;
        }
        self.retry(retries, report.retry_after(now))
    }

    /// What to do about a failure worth retrying, of a call already retried `retries` times in
    /// a row, whose server asked to wait `asked`.
    pub fn retry(&self, retries: u32, asked: Option<Duration>) -> Verdict {
        if retries >= self.max_retries {
            return Verdict::GaveUp(format!("it failed {} times in a row", retries + 1));
        }
        match asked {
            Some(asked) if asked > self.max_asked_wait => Verdict::GaveUp(format!(
                "the provider asks to wait {}s, more than {}s",
                asked.as_secs(),
                self.max_asked_wait.as_secs()
            )),
            Some(asked) => Verdict::Retry(asked),
            None => Verdict::Retry(self.backoff(retries)),
        }
    }

    /// How long every other call should hold off after a call, already retried `retries` times in
    /// a row, was rate limited and asked to wait `asked`: the wait asked, up to `max_asked_wait`,
    /// or else the backoff. It holds whether or not this call is sent again.
    pub fn pause(&self, retries: u32, asked: Option<Duration>) -> Duration {
        match asked {
            Some(asked) => asked.min(self.max_asked_wait),
            None => self.backoff(retries),
        }
    }

    /// The wait before retry `retries + 1`: doubling from `first_backoff`, up to `max_backoff`,
    /// less a random part of at most `jitter` of it.
    fn backoff(&self, retries: u32) -> Duration {
        let wait = self
            .first_backoff
            .saturating_mul(1 << retries.min(16))
            .min(self.max_backoff);
        wait.mul_f64(1.0 - self.jitter * fastrand::f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate_limited(retry_after: Option<&str>) -> ErrorReport {
        let mut headers = http::HeaderMap::new();
        if let Some(value) = retry_after {
            headers.insert("retry-after", value.parse().unwrap());
        }
        rig_core::ProviderError::ProviderResponse(
            rig_core::ProviderResponseError::new(http::StatusCode::TOO_MANY_REQUESTS, "slow down")
                .with_headers(Some(headers)),
        )
        .report()
    }

    #[test]
    fn a_rate_limit_waits_as_long_as_the_provider_asks() {
        let policy = RetryPolicy::default();
        let now = SystemTime::now();
        assert_eq!(
            policy.verdict(&rate_limited(Some("7")), 0, now),
            Verdict::Retry(Duration::from_secs(7))
        );
        assert!(matches!(
            policy.verdict(&rate_limited(Some("120")), 0, now),
            Verdict::GaveUp(_)
        ));
    }

    #[test]
    fn the_others_pause_as_long_as_asked_up_to_its_most_or_else_the_backoff() {
        let policy = RetryPolicy {
            jitter: 0.0,
            ..RetryPolicy::default()
        };
        let secs = Duration::from_secs;
        assert_eq!(policy.pause(0, Some(secs(7))), secs(7));
        assert_eq!(policy.pause(0, Some(secs(120))), secs(60));
        assert_eq!(policy.pause(4, None), secs(30));
    }

    #[test]
    fn without_an_asked_wait_the_wait_doubles_up_to_its_most() {
        let policy = RetryPolicy {
            jitter: 0.0,
            ..RetryPolicy::default()
        };
        let now = SystemTime::now();
        let waits: Vec<_> = (0..4)
            .map(|retries| policy.verdict(&rate_limited(None), retries, now))
            .collect();
        let secs = [2, 4, 8, 16].map(|s| Verdict::Retry(Duration::from_secs(s)));
        assert_eq!(waits, secs);
        assert!(matches!(
            policy.verdict(&rate_limited(None), 4, now),
            Verdict::GaveUp(_)
        ));
    }

    #[test]
    fn jitter_takes_at_most_its_part_off_a_wait() {
        let policy = RetryPolicy::default();
        for _ in 0..100 {
            let Verdict::Retry(wait) = policy.retry(0, None) else {
                panic!("the first retry gives up");
            };
            assert!(wait <= Duration::from_secs(2), "{wait:?}");
            assert!(wait >= Duration::from_millis(1500), "{wait:?}");
        }
    }

    #[test]
    fn a_failure_that_sending_again_meets_again_is_final() {
        let report = rig_core::ProviderError::ProviderResponse(
            rig_core::ProviderResponseError::new(http::StatusCode::UNAUTHORIZED, "bad key"),
        )
        .report();
        assert_eq!(
            RetryPolicy::default().verdict(&report, 0, SystemTime::now()),
            Verdict::Final
        );
    }
}
