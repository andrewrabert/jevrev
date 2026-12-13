//! Request size: the token estimate of a request, the limits it is held to, and the
//! sized request that is the only thing the wire sends.

use std::fmt;

use crate::caller::{Bytes, Share, Text, Tokens};
use crate::error::JevError;
use serde_json::Value;

use crate::question::{Assets, ContextLength, Request, State};
use crate::wire::{self, Body};

/// The per-question context limit: the state plus one question.
pub(crate) const PER_QUESTION_TOKEN_LIMIT: Tokens = Tokens::new(32_000);
/// The per-request context limit: the state once plus all questions.
pub(crate) const PER_REQUEST_TOKEN_LIMIT: Tokens = Tokens::new(64_000);
/// Both context limits under long context.
pub(crate) const LONG_CONTEXT_TOKEN_LIMIT: Tokens = Tokens::new(262_000);
/// The fixed overhead every request adds, in both estimates.
pub(crate) const REQUEST_OVERHEAD: Tokens = Tokens::new(270);
/// At or above this share of a limit, the client logs a warning and sends.
pub(crate) const WARNING_SHARE: Share = Share::per_mille(900);
/// At or above this share of a limit, the client refuses to send.
pub(crate) const REFUSAL_SHARE: Share = Share::per_mille(1_200);
/// The largest body jev accepts: 32 MiB.
pub(crate) const BODY_SIZE_LIMIT: Bytes = Bytes::new(32 * 1_024 * 1_024);

/// The two context limits a request must fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    /// The state plus any one question.
    PerQuestion,
    /// The state once plus all questions.
    PerRequest,
}

impl Context {
    /// This context's limit at a context length.
    fn limit(self, length: ContextLength) -> Tokens {
        match (length, self) {
            (ContextLength::Long, _) => LONG_CONTEXT_TOKEN_LIMIT,
            (ContextLength::Default, Context::PerQuestion) => PER_QUESTION_TOKEN_LIMIT,
            (ContextLength::Default, Context::PerRequest) => PER_REQUEST_TOKEN_LIMIT,
        }
    }
}

impl fmt::Display for Context {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Context::PerQuestion => formatter.write_str("per-question context"),
            Context::PerRequest => formatter.write_str("per-request context"),
        }
    }
}

/// The two estimates of one request, each including the overhead.
struct Estimate {
    per_question: Tokens,
    per_request: Tokens,
}

impl Estimate {
    /// Estimates the state plus the longest question, and the state plus all questions.
    fn of(request: &Request) -> Estimate {
        let assets = request.assets();
        let state = counted(&state_text(request.state()), assets);
        let questions: Vec<Tokens> = request
            .questions()
            .iter()
            .map(|(_, question)| counted(&wire::render_question(question), assets))
            .collect();
        let all = questions
            .iter()
            .fold(Tokens::NONE, |sum, question| sum.plus(*question));
        let longest = questions.iter().copied().max().unwrap_or(Tokens::NONE);
        Estimate {
            per_question: state.plus(longest).plus(REQUEST_OVERHEAD),
            per_request: state.plus(all).plus(REQUEST_OVERHEAD),
        }
    }

    /// Each estimate with the context it is held to.
    fn by_context(&self) -> [(Context, Tokens); 2] {
        [
            (Context::PerQuestion, self.per_question),
            (Context::PerRequest, self.per_request),
        ]
    }
}

/// The text a state is counted over: the text itself, or its fields as sent.
fn state_text(state: &State) -> Text {
    match state.value() {
        Value::String(text) => Text::new(text),
        fields => Text::new(&fields.to_string()),
    }
}

/// The tokens of a text plus the stated tokens of every use of an image in it.
fn counted(text: &Text, assets: &Assets) -> Tokens {
    assets.iter().fold(text.tokens(), |sum, asset| {
        sum.plus(asset.tokens().times(text.uses_of(asset.reference())))
    })
}

/// A request that has passed sizing: within both refusal shares and the body size limit,
/// with its body rendered. Only a sized request can be sent.
pub(crate) struct SizedRequest<'a> {
    request: &'a Request,
    body: Body,
}

impl<'a> SizedRequest<'a> {
    /// Sizes a request: refuses one at or above a refusal share or over the body size limit,
    /// and logs a warning for each estimate at or above the warning share.
    pub(crate) fn new(request: &'a Request) -> Result<SizedRequest<'a>, JevError> {
        let estimate = Estimate::of(request);
        let length = request.context_length();
        for (context, tokens) in estimate.by_context() {
            let limit = context.limit(length);
            if tokens >= REFUSAL_SHARE.of_tokens(limit) {
                return Err(JevError::TooLongEstimated {
                    context,
                    estimate: tokens,
                    limit,
                });
            }
        }
        for (context, tokens) in estimate.by_context() {
            let limit = context.limit(length);
            if tokens >= WARNING_SHARE.of_tokens(limit) {
                tracing::warn!(
                    "jev request estimated at {tokens} tokens for the {context}, at or above {WARNING_SHARE} of its {limit}-token limit; sending it"
                );
            }
        }
        let body = wire::render_body(request);
        let size = body.size();
        if size > BODY_SIZE_LIMIT {
            return Err(JevError::BodyTooLarge {
                size,
                limit: BODY_SIZE_LIMIT,
            });
        }
        Ok(SizedRequest { request, body })
    }

    pub(crate) fn request(&self) -> &'a Request {
        self.request
    }

    /// The rendered body.
    pub(crate) fn body(&self) -> &Body {
        &self.body
    }
}
