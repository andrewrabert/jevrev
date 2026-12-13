//! Pacing: when a request may start. Shared by every request of one client: the hold after a
//! refusal and the spacing of request starts.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use crate::caller::{ClockTime, RequestTimeout, Retries, Share, Wait};
use crate::clock::Waiting;
use crate::wire::RuntimeClock;

/// The longest wait jev may ask for that the client honours.
pub(crate) const LONGEST_HONOURED_WAIT: Wait = Wait::new(Duration::from_secs(60));
/// How many times in a row a refused request is sent again.
pub(crate) const RETRY_COUNT: Retries = Retries::new(4);
/// The retry backoff before the first retry; it doubles per retry.
const RETRY_BACKOFF_FIRST: Wait = Wait::new(Duration::from_secs(2));
/// The longest retry backoff.
const RETRY_BACKOFF_LONGEST: Wait = Wait::new(Duration::from_secs(30));
/// The most of a retry backoff taken off at random.
const RETRY_BACKOFF_RANDOM_SHARE: Share = Share::per_mille(250);
/// The gap between request starts when the client resumes after a refusal.
const RESUME_GAP: Wait = Wait::new(Duration::from_millis(100));
/// The widest the gap grows; it doubles per refusal.
const WIDEST_RESUME_GAP: Wait = Wait::new(Duration::from_secs(5));
/// Below this gap, spacing stops.
const NARROWEST_RESUME_GAP: Wait = Wait::new(Duration::from_millis(10));
/// The share of the gap each success takes off.
const GAP_NARROWING_SHARE: Share = Share::per_mille(125);
/// How jev refused a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// 429: the organization's rate limit.
    RateLimited,
    /// 529: jev is overloaded.
    Overloaded,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::RateLimited => formatter.write_str("rate limited"),
            Refusal::Overloaded => formatter.write_str("overloaded"),
        }
    }
}

/// Whether jev asked for a wait with a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AskedWait {
    /// jev asked for this wait.
    Asked(Wait),
    /// jev asked for no wait, or the request never reached jev.
    NotAsked,
}

/// One client's pacing: every request it sends is held and spaced together.
pub(crate) struct Pacing {
    clock: RuntimeClock,
    state: Mutex<PacingState>,
}

/// The mutable state of one pacing.
struct PacingState {
    hold_until: ClockTime,
    spacing: Spacing,
}

/// Whether request starts are spaced after a refusal.
#[derive(Clone, Copy)]
enum Spacing {
    /// Requests start as soon as they may.
    Unspaced,
    /// Requests start one at a time, gap apart.
    Spaced { gap: Wait, next_start: ClockTime },
}

/// Whether a request may start now.
enum StartAt {
    /// It starts now.
    Now,
    /// It may start no sooner than this.
    Later(ClockTime),
}

/// How a refusal holds requests.
pub(crate) enum Held {
    /// Every request waits out the asked wait or the backoff.
    Honoured,
    /// jev asked for longer than the longest honoured wait; requests wait that long and the
    /// call gives up.
    TooLong {
        /// The wait jev asked for.
        asked: Wait,
    },
}

impl Pacing {
    /// A pacing with no hold and no spacing, on a clock of its own.
    pub(crate) fn new() -> Pacing {
        let clock = RuntimeClock::new();
        Pacing {
            clock,
            state: Mutex::new(PacingState {
                hold_until: clock.now(),
                spacing: Spacing::Unspaced,
            }),
        }
    }

    /// Waits until a request may start, and starts it.
    pub(crate) async fn start(&self) {
        loop {
            match self.try_start() {
                StartAt::Now => return,
                StartAt::Later(time) => self.clock.wait_until(time).await,
            }
        }
    }

    /// Starts a request now if the hold and the spacing allow it.
    fn try_start(&self) -> StartAt {
        let now = self.clock.now();
        let mut state = self.lock();
        if state.hold_until > now {
            return StartAt::Later(state.hold_until);
        }
        if let Spacing::Spaced { next_start, .. } = state.spacing
            && next_start > now
        {
            return StartAt::Later(next_start);
        }
        if let Spacing::Spaced { gap, next_start } = &mut state.spacing {
            *next_start = now.after(*gap);
        }
        StartAt::Now
    }

    /// Settles a start that jev answered: the spacing narrows.
    pub(crate) fn answered(&self) {
        let mut state = self.lock();
        state.spacing = state.spacing.narrowed();
    }

    /// Settles a refusal or connection failure. Every request is held for the wait jev asked,
    /// up to the longest honoured wait, or else for the retry backoff. A hold already in place
    /// is never shortened. The spacing widens.
    pub(crate) fn refused(&self, asked: AskedWait, retries: Retries) -> Held {
        let (wait, held) = match asked {
            AskedWait::Asked(wait) if wait <= LONGEST_HONOURED_WAIT => (wait, Held::Honoured),
            AskedWait::Asked(wait) => (LONGEST_HONOURED_WAIT, Held::TooLong { asked: wait }),
            AskedWait::NotAsked => (backoff(retries), Held::Honoured),
        };
        let now = self.clock.now();
        let mut state = self.lock();
        let until = now.after(wait);
        if until > state.hold_until {
            state.hold_until = until;
        }
        state.spacing = state.spacing.widened(now);
        held
    }

    /// Waiting that ends when a request started now has run out of time.
    pub(crate) fn timeout(&self, timeout: RequestTimeout) -> Waiting {
        self.clock
            .wait_until(self.clock.now().after(timeout.wait()))
    }

    /// The shared state, even if a holder panicked.
    fn lock(&self) -> MutexGuard<'_, PacingState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Spacing {
    /// After a refusal: start spacing at the resume gap, or double the gap up to the widest.
    fn widened(self, now: ClockTime) -> Spacing {
        match self {
            Spacing::Unspaced => Spacing::Spaced {
                gap: RESUME_GAP,
                next_start: now,
            },
            Spacing::Spaced { gap, next_start } => Spacing::Spaced {
                gap: gap.doubled().capped(WIDEST_RESUME_GAP),
                next_start,
            },
        }
    }

    /// After a success: shrink the gap by its narrowing share; below the narrowest, stop.
    fn narrowed(self) -> Spacing {
        match self {
            Spacing::Unspaced => Spacing::Unspaced,
            Spacing::Spaced { gap, next_start } => {
                let gap = gap.less(GAP_NARROWING_SHARE.of_wait(gap));
                if gap < NARROWEST_RESUME_GAP {
                    Spacing::Unspaced
                } else {
                    Spacing::Spaced { gap, next_start }
                }
            }
        }
    }
}

/// The retry backoff after this many retries: doubled per retry, capped, less a random part.
fn backoff(retries: Retries) -> Wait {
    RETRY_BACKOFF_FIRST
        .doubled_times(retries)
        .capped(RETRY_BACKOFF_LONGEST)
        .less_random_part(RETRY_BACKOFF_RANDOM_SHARE)
}
