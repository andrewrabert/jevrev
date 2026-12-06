//! Waiting: every pause the crate makes is one of these, made by the runtime clock.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

/// A wait in progress on a clock; completes when the clock reaches its time.
pub(crate) struct Waiting {
    future: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl Waiting {
    /// Wraps the future a clock uses to wait.
    pub(crate) fn new<F>(future: F) -> Waiting
    where
        F: Future<Output = ()> + Send + 'static,
    {
        Waiting {
            future: Box::pin(future),
        }
    }
}

impl Future for Waiting {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, context: &mut TaskContext<'_>) -> Poll<()> {
        self.future.as_mut().poll(context)
    }
}
