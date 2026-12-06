//! The client: one call sizes a request, then sends it, paced and retried, until jev answers
//! or the call gives up.

use crate::answer::Response;
use crate::caller::{ApiKey, Concurrency, RequestTimeout, Retries, UserAgent};
use crate::error::JevError;
use crate::estimate::SizedRequest;
use crate::pacing::{AskedWait, Held, LONGEST_HONOURED_WAIT, Pacing, RETRY_COUNT, Refusal};
use crate::question::Request;
use crate::wire::{Endpoint, Unanswered, Wire};

/// Sends System One requests to jev.
pub struct Client {
    wire: Wire,
    pacing: Pacing,
    timeout: RequestTimeout,
}

/// Why an attempt is retried.
enum Retried {
    /// jev refused it.
    Refused(Refusal),
    /// It did not reach jev, or timed out.
    ConnectionFailed,
}

impl Client {
    /// A client that keeps at most `concurrency` requests in flight, each within `timeout`.
    pub fn new(
        api_key: ApiKey,
        user_agent: &UserAgent,
        endpoint: Endpoint,
        concurrency: Concurrency,
        timeout: RequestTimeout,
    ) -> Result<Client, JevError> {
        Ok(Client {
            wire: Wire::new(api_key, user_agent, endpoint, concurrency)?,
            pacing: Pacing::new(),
            timeout,
        })
    }

    /// Asks jev a request: its answers, or why there are none.
    pub async fn ask(&self, request: &Request) -> Result<Response, JevError> {
        let sized = SizedRequest::new(request)?;
        let mut retries = Retries::NONE;
        loop {
            let in_flight = self.wire.in_flight().await;
            self.pacing.start().await;
            let timeout = self.pacing.timeout(self.timeout);
            let retried = match self.wire.send(in_flight, &sized, timeout).await {
                Ok(response) => {
                    self.pacing.answered();
                    return Ok(response);
                }
                Err(Unanswered::Failed(error)) => return Err(error),
                Err(Unanswered::Refused(refusal, asked)) => {
                    if let Held::TooLong { asked: wait } = self.pacing.refused(asked, retries) {
                        return Err(JevError::RateLimitedWaitTooLong {
                            refusal,
                            asked: wait,
                            longest: LONGEST_HONOURED_WAIT,
                        });
                    }
                    Retried::Refused(refusal)
                }
                Err(Unanswered::ConnectionFailed) => {
                    self.pacing.refused(AskedWait::NotAsked, retries);
                    Retried::ConnectionFailed
                }
            };
            if retries >= RETRY_COUNT {
                let attempts = retries.attempts();
                return Err(match retried {
                    Retried::Refused(refusal) => {
                        JevError::RateLimitedAttempts { refusal, attempts }
                    }
                    Retried::ConnectionFailed => JevError::ConnectionFailed { attempts },
                });
            }
            retries = retries.next();
        }
    }
}
