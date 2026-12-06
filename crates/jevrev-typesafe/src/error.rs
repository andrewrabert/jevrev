//! The crate's one error type: every way a call or a construction can fail.

use std::fmt;

use crate::caller::{
    AssetReference, Attempts, Bytes, Count, Detail, Nesting, OptionName, QuestionName, Tokens, Wait,
};
use crate::estimate::Context;
use crate::pacing::Refusal;

/// What went wrong, and what the caller can do about it.
#[derive(Clone, Debug, PartialEq)]
pub enum JevError {
    /// The API key is empty or has characters a bearer token cannot carry. Fix the key.
    InvalidApiKey,
    /// The user agent is blank or has characters a header cannot carry. Fix the user agent.
    InvalidUserAgent,
    /// The model name is empty. Name a model or alias.
    EmptyModel,
    /// The endpoint is not an http or https URL. Fix the endpoint.
    InvalidEndpoint,
    /// The structure is not JSON, or holds a number that is not finite. Fix the JSON.
    NotJson,
    /// The structure is JSON but not an object or array. Send it as text instead.
    NotStructure,
    /// A value nests deeper than the nesting limit. Flatten it.
    TooDeep {
        /// How deeply it nests.
        nesting: Nesting,
        /// The nesting limit.
        limit: Nesting,
    },
    /// A request timeout of zero. Allow some time.
    ZeroTimeout,
    /// An asset reference is empty, only whitespace, or over 1,024 bytes. Use a short unique one.
    InvalidAssetReference,
    /// Image data is not padded standard base64. Encode it again.
    InvalidImageData,
    /// An image file is over the size limit. Send a smaller image.
    ImageTooLarge {
        /// The decoded size.
        size: Bytes,
        /// The largest image file.
        limit: Bytes,
    },
    /// A Choice has too few or too many options. Offer between least and most.
    ChoiceOptionCount {
        /// How many options were given.
        count: Count,
        /// The fewest allowed.
        least: Count,
        /// The most allowed.
        most: Count,
    },
    /// A Score has too few or too many levels. Give between least and most.
    ScoreLevelCount {
        /// How many levels were given.
        count: Count,
        /// The fewest allowed.
        least: Count,
        /// The most allowed.
        most: Count,
    },
    /// Two options of one Choice share a name. Rename one.
    DuplicateOptionName {
        /// The repeated name.
        name: OptionName,
    },
    /// A request has no questions. Ask at least one.
    NoQuestions,
    /// Two questions of one request share a name. Rename one.
    DuplicateQuestionName {
        /// The repeated name.
        name: QuestionName,
    },
    /// Two assets of one request share a reference. Give each its own.
    DuplicateAssetReference {
        /// The repeated reference.
        reference: AssetReference,
    },
    /// All asset references of a request together are too long. Use shorter references.
    AssetReferencesTooLong {
        /// Their total size.
        size: Bytes,
        /// The most allowed.
        limit: Bytes,
    },
    /// A Box question in a request without an image. Add the image as an asset.
    BoxWithoutImage,
    /// The HTTP client could not be set up. Check the platform's TLS support.
    TransportUnavailable,
    /// The request was not sent: its estimate reached the refusal share of a context limit.
    /// Shorten the state or questions, split the request, or use long context.
    TooLongEstimated {
        /// Which context limit.
        context: Context,
        /// The estimated tokens.
        estimate: Tokens,
        /// The limit.
        limit: Tokens,
    },
    /// The body is over the body size limit (checked before sending, or reported by jev).
    /// Send less.
    BodyTooLarge {
        /// The body size.
        size: Bytes,
        /// The limit.
        limit: Bytes,
    },
    /// jev answered that the request is longer than the model's context length. Shorten it.
    TooLongAnswered {
        /// What jev said.
        detail: Detail,
    },
    /// jev answered that the request breaks a request rule. Fix the request.
    BrokenRequestRule {
        /// What jev said.
        detail: Detail,
    },
    /// jev rejected the API key. Use a valid key.
    BadKey,
    /// jev does not accept the body's encoding. Send plain UTF-8 JSON.
    UnsupportedEncoding {
        /// What jev said.
        detail: Detail,
    },
    /// jev found the request invalid. Fix the field the detail names.
    ValidationFailed {
        /// What jev said.
        detail: Detail,
    },
    /// jev refused the request and asked for a wait longer than the longest honoured wait.
    /// Try again after the wait.
    RateLimitedWaitTooLong {
        /// Rate limited or overloaded.
        refusal: Refusal,
        /// The wait jev asked for.
        asked: Wait,
        /// The longest wait the client honours.
        longest: Wait,
    },
    /// jev refused the request every time it was sent. Try again later or send less.
    RateLimitedAttempts {
        /// The last refusal.
        refusal: Refusal,
        /// How many times the request was sent.
        attempts: Attempts,
    },
    /// The request could not reach jev, or timed out, every time it was sent. Check the
    /// network and the endpoint.
    ConnectionFailed {
        /// How many times the request was sent.
        attempts: Attempts,
    },
    /// jev failed in a way the API does not document. Try again later.
    ServerFailure {
        /// What jev said.
        detail: Detail,
    },
    /// jev answered with a body that does not match the response schema.
    MalformedResponse {
        /// What was wrong.
        detail: Detail,
    },
    /// jev answered a question that was not asked.
    UnaskedAnswer {
        /// The name jev answered.
        name: QuestionName,
    },
    /// jev gave no answer to a question that was asked.
    MissingAnswer {
        /// The name left unanswered.
        name: QuestionName,
    },
}

impl fmt::Display for JevError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JevError::InvalidApiKey => {
                write!(formatter, "the API key is empty or not visible ASCII")
            }
            JevError::InvalidUserAgent => {
                write!(
                    formatter,
                    "the user agent is blank or not visible ASCII and spaces"
                )
            }
            JevError::EmptyModel => write!(formatter, "the model name is empty"),
            JevError::InvalidEndpoint => {
                write!(formatter, "the endpoint is not an http or https URL")
            }
            JevError::NotJson => write!(formatter, "the structure is not JSON with finite numbers"),
            JevError::NotStructure => {
                write!(formatter, "the structure is not a JSON object or array")
            }
            JevError::TooDeep { nesting, limit } => {
                write!(
                    formatter,
                    "a value nests {nesting} levels, over the limit of {limit}"
                )
            }
            JevError::ZeroTimeout => write!(formatter, "a request timeout must be positive"),
            JevError::InvalidAssetReference => {
                write!(
                    formatter,
                    "an asset reference is empty, only whitespace, or too long"
                )
            }
            JevError::InvalidImageData => {
                write!(formatter, "image data is not padded standard base64")
            }
            JevError::ImageTooLarge { size, limit } => {
                write!(
                    formatter,
                    "an image file is {size} bytes, over the limit of {limit}"
                )
            }
            JevError::ChoiceOptionCount { count, least, most } => {
                write!(
                    formatter,
                    "a Choice has {count} options; it needs {least} to {most}"
                )
            }
            JevError::ScoreLevelCount { count, least, most } => {
                write!(
                    formatter,
                    "a Score has {count} levels; it needs {least} to {most}"
                )
            }
            JevError::DuplicateOptionName { name } => {
                write!(formatter, "the option name {name} is used twice")
            }
            JevError::NoQuestions => write!(formatter, "a request needs at least one question"),
            JevError::DuplicateQuestionName { name } => {
                write!(formatter, "the question name {name} is used twice")
            }
            JevError::DuplicateAssetReference { reference } => {
                write!(formatter, "the asset reference {reference} is used twice")
            }
            JevError::AssetReferencesTooLong { size, limit } => {
                write!(
                    formatter,
                    "asset references take {size} bytes, over the limit of {limit}"
                )
            }
            JevError::BoxWithoutImage => {
                write!(formatter, "a Box question needs an image in the request")
            }
            JevError::TransportUnavailable => {
                write!(formatter, "the HTTP client could not be set up")
            }
            JevError::TooLongEstimated {
                context,
                estimate,
                limit,
            } => write!(
                formatter,
                "the request is estimated at {estimate} tokens for the {context}, too long for its {limit}-token limit; not sent"
            ),
            JevError::BodyTooLarge { size, limit } => {
                write!(
                    formatter,
                    "the body is {size} bytes, over the limit of {limit}"
                )
            }
            JevError::TooLongAnswered { detail } => {
                write!(
                    formatter,
                    "jev answered that the request is too long: {detail}"
                )
            }
            JevError::BrokenRequestRule { detail } => {
                write!(
                    formatter,
                    "jev answered that the request breaks a request rule: {detail}"
                )
            }
            JevError::BadKey => write!(formatter, "jev rejected the API key"),
            JevError::UnsupportedEncoding { detail } => {
                write!(
                    formatter,
                    "jev does not accept the body's encoding: {detail}"
                )
            }
            JevError::ValidationFailed { detail } => {
                write!(formatter, "jev found the request invalid: {detail}")
            }
            JevError::RateLimitedWaitTooLong {
                refusal,
                asked,
                longest,
            } => write!(
                formatter,
                "jev answered {refusal} and asked for a wait of {asked}, longer than the longest honoured wait of {longest}"
            ),
            JevError::RateLimitedAttempts { refusal, attempts } => {
                write!(
                    formatter,
                    "jev answered {refusal} to all {attempts} attempts"
                )
            }
            JevError::ConnectionFailed { attempts } => {
                write!(
                    formatter,
                    "the request could not reach jev in {attempts} attempts"
                )
            }
            JevError::ServerFailure { detail } => write!(formatter, "jev failed: {detail}"),
            JevError::MalformedResponse { detail } => {
                write!(formatter, "jev's response is malformed: {detail}")
            }
            JevError::UnaskedAnswer { name } => {
                write!(formatter, "jev answered {name}, which was not asked")
            }
            JevError::MissingAnswer { name } => write!(formatter, "jev did not answer {name}"),
        }
    }
}

impl std::error::Error for JevError {}
