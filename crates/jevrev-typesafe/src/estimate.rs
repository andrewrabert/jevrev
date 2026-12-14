use std::fmt;

use crate::caller::{Bytes, Share, Text, Tokens};
use crate::error::JevError;
use serde_json::Value;

use crate::http::{self, Body};
use crate::question::{Assets, ContextLength, Request, State};

pub(crate) const PER_QUESTION_TOKEN_LIMIT: Tokens = Tokens::new(32_000);
pub(crate) const PER_REQUEST_TOKEN_LIMIT: Tokens = Tokens::new(64_000);
pub(crate) const LONG_CONTEXT_TOKEN_LIMIT: Tokens = Tokens::new(262_000);
pub(crate) const REQUEST_OVERHEAD: Tokens = Tokens::new(270);
pub(crate) const WARNING_SHARE: Share = Share::per_mille(900);
pub(crate) const TOO_LONG_SHARE: Share = Share::per_mille(1_200);
pub(crate) const BODY_SIZE_LIMIT: Bytes = Bytes::new(32 * 1_024 * 1_024);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    PerQuestion,
    PerRequest,
}

impl Context {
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

struct Estimate {
    per_question: Tokens,
    per_request: Tokens,
}

impl Estimate {
    fn of(request: &Request) -> Estimate {
        let assets = request.assets();
        let state = counted(&state_text(request.state()), assets);
        let questions: Vec<Tokens> = request
            .questions()
            .iter()
            .map(|(_, question)| counted(&http::render_question(question), assets))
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

    fn by_context(&self) -> [(Context, Tokens); 2] {
        [
            (Context::PerQuestion, self.per_question),
            (Context::PerRequest, self.per_request),
        ]
    }
}

fn state_text(state: &State) -> Text {
    match state.value() {
        Value::String(text) => Text::new(text),
        fields => Text::new(&fields.to_string()),
    }
}

fn counted(text: &Text, assets: &Assets) -> Tokens {
    assets.iter().fold(text.tokens(), |sum, asset| {
        sum.plus(asset.tokens().times(text.uses_of(asset.reference())))
    })
}

pub(crate) struct SizedRequest<'a> {
    request: &'a Request,
    body: Body,
}

impl<'a> SizedRequest<'a> {
    pub(crate) fn new(request: &'a Request) -> Result<SizedRequest<'a>, JevError> {
        let estimate = Estimate::of(request);
        let length = request.context_length();
        for (context, tokens) in estimate.by_context() {
            let limit = context.limit(length);
            if tokens >= TOO_LONG_SHARE.of_tokens(limit) {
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
        let body = http::render_body(request);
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

    pub(crate) fn body(&self) -> &Body {
        &self.body
    }
}
