use std::fmt;

use crate::caller::{
    AssetReference, Bytes, Count, Detail, Nesting, OptionName, QuestionName, Tokens,
};
use crate::client::MAX_RETRIES;
use crate::estimate::Context;

#[derive(Clone, Debug, PartialEq)]
pub enum JevError {
    InvalidApiKey,
    InvalidUserAgent,
    EmptyModel,
    InvalidEndpoint,
    Unserializable,
    NotFields,
    TooDeep {
        nesting: Nesting,
        limit: Nesting,
    },
    InvalidAssetReference,
    ImageTooLarge {
        size: Bytes,
        limit: Bytes,
    },
    ChoiceOptionCount {
        count: Count,
        least: Count,
        most: Count,
    },
    ScoreLevelCount {
        count: Count,
        least: Count,
        most: Count,
    },
    DuplicateOptionName {
        name: OptionName,
    },
    NoQuestions,
    DuplicateQuestionName {
        name: QuestionName,
    },
    DuplicateAssetReference {
        reference: AssetReference,
    },
    AssetReferencesTooLong {
        size: Bytes,
        limit: Bytes,
    },
    BoxWithoutImage,
    TransportUnavailable,
    TooLongEstimated {
        context: Context,
        estimate: Tokens,
        limit: Tokens,
    },
    BodyTooLarge {
        size: Bytes,
        limit: Bytes,
    },
    TooLongAnswered {
        detail: Detail,
    },
    BrokenRequestRule {
        detail: Detail,
    },
    BadKey,
    UnsupportedEncoding {
        detail: Detail,
    },
    ValidationFailed {
        detail: Detail,
    },
    RateLimited,
    Overloaded,
    ConnectionFailed,
    ServerFailure {
        detail: Detail,
    },
    MalformedResponse {
        detail: Detail,
    },
    UnaskedAnswer {
        name: QuestionName,
    },
    MissingAnswer {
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
            JevError::Unserializable => write!(formatter, "the fields do not serialize"),
            JevError::NotFields => write!(formatter, "the fields are not named fields or a list"),
            JevError::TooDeep { nesting, limit } => {
                write!(
                    formatter,
                    "a value nests {nesting} levels, over the limit of {limit}"
                )
            }
            JevError::InvalidAssetReference => {
                write!(
                    formatter,
                    "an asset reference is empty, only whitespace, or too long"
                )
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
            JevError::RateLimited => {
                write!(
                    formatter,
                    "jev answered rate limited after {MAX_RETRIES} retries"
                )
            }
            JevError::Overloaded => {
                write!(
                    formatter,
                    "jev answered overloaded after {MAX_RETRIES} retries"
                )
            }
            JevError::ConnectionFailed => {
                write!(
                    formatter,
                    "the request could not reach jev after {MAX_RETRIES} retries"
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
