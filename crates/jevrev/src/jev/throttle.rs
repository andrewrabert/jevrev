//! Pacing shared by every jev request, so that one request being rate limited slows all of them.
//!
//! Retries alone slow down only the request that was refused: the others keep sending at full
//! speed and are refused in turn, and every request told to wait the same `retry-after` sends
//! again at the same moment. After the `Throttle` of the `jev-client` crate.

use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

/// The gap between request starts after the first refusal.
const FIRST_SPACING: Duration = Duration::from_millis(100);

/// The widest gap between request starts.
const MAX_SPACING: Duration = Duration::from_secs(5);

/// Below this gap, pacing stops.
const MIN_SPACING: Duration = Duration::from_millis(10);

/// Pacing shared by the requests that hold it. Without refusals it does nothing. After a 429 or
/// 529, no request starts before the wait the refused one was given, and requests then start one
/// at a time, spaced apart. The gap doubles with each refusal, from 100 ms up to 5 s, and shrinks
/// by an eighth with each success until pacing stops.
#[derive(Debug, Default)]
pub(crate) struct Throttle {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// The gap between request starts; zero when requests are not paced.
    spacing: Duration,
    /// No request starts before this.
    next_start: Option<Instant>,
}

impl Throttle {
    /// Waits until this request may start, and books the next start after it.
    pub(crate) async fn wait(&self) {
        let now = Instant::now();
        let start = {
            let mut state = self.lock();
            let start = state.next_start.map_or(now, |next| next.max(now));
            state.next_start = if state.spacing.is_zero() && start == now {
                None
            } else {
                Some(start + state.spacing)
            };
            start
        };
        tokio::time::sleep_until(start).await;
    }

    /// A request was refused at `now` and told to wait `delay`: no request starts before then,
    /// and requests are spaced further apart.
    pub(crate) fn slow_down(&self, now: Instant, delay: Duration) {
        let mut state = self.lock();
        state.spacing = (state.spacing * 2).clamp(FIRST_SPACING, MAX_SPACING);
        let resume = now + delay;
        state.next_start = Some(state.next_start.map_or(resume, |next| next.max(resume)));
    }

    /// A request succeeded: requests may start a little closer together.
    pub(crate) fn speed_up(&self) {
        let mut state = self.lock();
        let narrower = state.spacing.saturating_sub(state.spacing / 8);
        state.spacing = if narrower < MIN_SPACING {
            Duration::ZERO
        } else {
            narrower
        };
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // The state is two plain values, valid after any panic, so a poisoned lock is usable.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn starts(throttle: &Throttle, n: usize) -> Vec<Duration> {
        let origin = Instant::now();
        let mut starts = Vec::new();
        for _ in 0..n {
            throttle.wait().await;
            starts.push(origin.elapsed());
        }
        starts
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_refusal_no_request_waits() {
        let throttle = Throttle::default();
        assert_eq!(starts(&throttle, 3).await, [Duration::ZERO; 3]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_holds_every_request_until_its_wait_is_over_then_spaces_them_out() {
        let throttle = Throttle::default();
        throttle.slow_down(Instant::now(), Duration::from_secs(2));
        let ms = Duration::from_millis;
        assert_eq!(starts(&throttle, 3).await, [ms(2000), ms(2100), ms(2200)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_later_refusal_never_shortens_a_wait_already_asked_for() {
        let throttle = Throttle::default();
        throttle.slow_down(Instant::now(), Duration::from_secs(10));
        throttle.slow_down(Instant::now(), Duration::from_secs(1));
        assert_eq!(starts(&throttle, 1).await, [Duration::from_secs(10)]);
    }

    #[test]
    fn refusals_widen_the_gap_up_to_a_limit_and_successes_narrow_it_to_nothing() {
        let throttle = Throttle::default();
        let now = Instant::now();
        let widths: Vec<u128> = (0..8)
            .map(|_| {
                throttle.slow_down(now, Duration::ZERO);
                throttle.lock().spacing.as_millis()
            })
            .collect();
        assert_eq!(widths, [100, 200, 400, 800, 1600, 3200, 5000, 5000]);
        let mut successes = 0;
        while !throttle.lock().spacing.is_zero() {
            throttle.speed_up();
            successes += 1;
        }
        assert_eq!(successes, 47);
    }
}
