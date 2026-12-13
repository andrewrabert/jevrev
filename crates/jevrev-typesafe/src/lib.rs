//! jevrev-typesafe: the jev System One API.
//!
//! Build a [Request] from checked domain values, send it with a [Client], and get back a
//! typed [Response] or a typed [`JevError`]. The client sizes every request before sending,
//! paces requests by concurrency and refusals, and retries refused requests.
//!
//! Raw input enters only through the caller edge (module caller) and leaves only through
//! its accessors; HTTP and JSON live only in the wire edge (module wire).

mod answer;
mod caller;
mod client;
mod clock;
mod error;
mod estimate;
mod pacing;
mod question;
mod wire;

pub use answer::{
    Answer, Answers, BoxAnswer, BoxConfidence, ChoiceAnswer, Response, ScoreAnswer, Usage,
};
pub use caller::{
    ApiKey, AssetReference, Attempts, Bytes, Concurrency, Confidence, Count, Detail, ExpectedScore,
    Fraction, ImageData, Level, Model, Nesting, OptionName, Probability, QuestionName,
    RequestTimeout, Tokens, UserAgent, Wait,
};
pub use client::Client;
pub use error::JevError;
pub use estimate::Context;
pub use pacing::Refusal;
pub use question::{
    Asset, Assets, BoxQuestion, ChoiceQuestion, ContextLength, Criterion, ImageFormat,
    Instructions, NoulCriteria, NoulQuestion, Question, Questions, Request, ScoreQuestion, State,
};
pub use wire::{Endpoint, SYSTEM_ONE_ENDPOINT};
