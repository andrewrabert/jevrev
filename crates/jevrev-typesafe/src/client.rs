use std::time::Duration;

use crate::answer::Response;
use crate::caller::{ApiKey, Concurrency, RequestTimeout, RetryAfter, UserAgent};
use crate::error::JevError;
use crate::estimate::SizedRequest;
use crate::http::{Endpoint, Transport, Unanswered};
use crate::question::Request;

pub(crate) const MAX_RETRIES: u32 = 4;
const DEFAULT_RETRY_AFTER: RetryAfter = RetryAfter::new(Duration::from_secs(2));

pub struct Client {
    transport: Transport,
    timeout: RequestTimeout,
}

impl Client {
    pub fn new(
        api_key: ApiKey,
        user_agent: &UserAgent,
        endpoint: Endpoint,
        concurrency: Concurrency,
        timeout: RequestTimeout,
    ) -> Result<Client, JevError> {
        Ok(Client {
            transport: Transport::new(api_key, user_agent, endpoint, concurrency)?,
            timeout,
        })
    }

    pub async fn ask(&self, request: &Request) -> Result<Response, JevError> {
        let sized = SizedRequest::new(request)?;
        let mut retries = 0;
        loop {
            let in_flight = self.transport.in_flight().await;
            let (error, retry_after) =
                match self.transport.send(in_flight, &sized, self.timeout).await {
                    Ok(response) => return Ok(response),
                    Err(Unanswered::Failed(error)) => return Err(error),
                    Err(Unanswered::RateLimited(retry_after)) => (
                        JevError::RateLimited,
                        retry_after.unwrap_or(DEFAULT_RETRY_AFTER),
                    ),
                    Err(Unanswered::Overloaded(retry_after)) => (
                        JevError::Overloaded,
                        retry_after.unwrap_or(DEFAULT_RETRY_AFTER),
                    ),
                    Err(Unanswered::ConnectionFailed) => {
                        (JevError::ConnectionFailed, DEFAULT_RETRY_AFTER)
                    }
                };
            if retries == MAX_RETRIES {
                return Err(error);
            }
            retries += 1;
            tokio::time::sleep(retry_after.duration()).await;
        }
    }
}
