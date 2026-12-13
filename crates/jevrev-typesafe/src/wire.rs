//! Wire edge: domain values to and from HTTP and JSON. The HTTP client, status codes,
//! headers, JSON values, URLs and the runtime clock appear only here. A response leaves this
//! module as domain values or a typed error; nothing raw travels inward.

use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::answer::{
    Answer, Answers, BoxAnswer, BoxConfidence, ChoiceAnswer, Response, ScoreAnswer, Usage,
};
use crate::caller::{
    ApiKey, Bytes, ClockTime, Concurrency, Confidence, Detail, ExpectedScore, Fraction, Level,
    Model, Probability, QuestionName, Text, Tokens, UserAgent, Wait,
};
use crate::clock::Waiting;
use crate::error::JevError;
use crate::estimate::{BODY_SIZE_LIMIT, SizedRequest};
use crate::pacing::{AskedWait, Refusal};
use crate::question::{ContextLength, Question, Questions, Request};

/// The System One endpoint jev documents.
pub const SYSTEM_ONE_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
/// The content type of every body.
const JSON_CONTENT_TYPE: &str = "application/json";
/// The header that raises both context limits.
const LONG_CONTEXT_HEADER: &str = "TypeSafe-Danger-Zone-Long-Context";
/// The header that allows images and Box questions.
const IMAGES_HEADER: &str = "TypeSafe-Danger-Zone-Images";
/// The value that turns a TypeSafe-Danger-Zone header on.
const HEADER_ON: &str = "true";
/// The header that asks for a wait in milliseconds.
const RETRY_AFTER_MS: &str = "retry-after-ms";
/// Milliseconds in a second.
const MILLISECONDS_PER_SECOND: f64 = 1_000.0;
/// Seconds in a second.
const SECONDS_PER_SECOND: f64 = 1.0;
/// The status jev answers when overloaded.
const STATUS_OVERLOADED: u16 = 529;
const MAX_TOKENS_EXCEEDED: &str = "max_tokens_exceeded";
/// The URL schemes an endpoint may use.
const HTTP_SCHEMES: [&str; 2] = ["http", "https"];

/// Where requests are sent: an http or https URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    url: reqwest::Url,
}

impl Endpoint {
    /// Parses an http or https URL, such as `SYSTEM_ONE_ENDPOINT`.
    pub fn parse(url: &str) -> Result<Endpoint, JevError> {
        let url = reqwest::Url::parse(url).map_err(|_| JevError::InvalidEndpoint)?;
        if !HTTP_SCHEMES.contains(&url.scheme()) {
            return Err(JevError::InvalidEndpoint);
        }
        Ok(Endpoint { url })
    }
}

/// The async runtime's clock: real time, or paused time under the runtime's test utilities.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RuntimeClock {
    origin: tokio::time::Instant,
}

impl RuntimeClock {
    /// A clock whose origin is now.
    pub(crate) fn new() -> RuntimeClock {
        RuntimeClock {
            origin: tokio::time::Instant::now(),
        }
    }

    /// The time now, on this clock.
    pub(crate) fn now(&self) -> ClockTime {
        ClockTime::from_elapsed(self.origin.elapsed())
    }

    /// Waiting that completes once this clock reaches the given time.
    pub(crate) fn wait_until(&self, time: ClockTime) -> Waiting {
        match self.origin.checked_add(time.elapsed()) {
            Some(deadline) => Waiting::new(tokio::time::sleep_until(deadline)),
            None => Waiting::new(std::future::pending::<()>()),
        }
    }
}

/// A rendered request body: compact UTF-8 JSON.
pub(crate) struct Body {
    text: String,
}

impl Body {
    /// The body's size in bytes.
    pub(crate) fn size(&self) -> Bytes {
        Bytes::new(u64::try_from(self.text.len()).unwrap_or(u64::MAX))
    }
}

/// Why one attempt got no answers.
pub(crate) enum Unanswered {
    /// jev refused the request, perhaps asking for a wait.
    Refused(Refusal, AskedWait),
    /// The request did not reach jev or timed out.
    ConnectionFailed,
    /// The call fails with this error and is not retried.
    Failed(JevError),
}

/// One client's connection to jev: the HTTP client, endpoint, key and concurrency slots.
pub(crate) struct Wire {
    http: reqwest::Client,
    endpoint: Endpoint,
    api_key: ApiKey,
    slots: Semaphore,
}

/// One of the client's concurrency slots, held while a request is in flight.
pub(crate) struct InFlight<'a> {
    _permit: Option<SemaphorePermit<'a>>,
}

impl Wire {
    /// A connection with this key, endpoint and concurrency, naming itself by this user agent.
    pub(crate) fn new(
        api_key: ApiKey,
        user_agent: &UserAgent,
        endpoint: Endpoint,
        concurrency: Concurrency,
    ) -> Result<Wire, JevError> {
        let http = reqwest::Client::builder()
            .user_agent(user_agent.as_str())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| JevError::TransportUnavailable)?;
        let slots = Semaphore::new(concurrency.requests().get().min(Semaphore::MAX_PERMITS));
        Ok(Wire {
            http,
            endpoint,
            api_key,
            slots,
        })
    }

    /// Waits for a concurrency slot. The semaphore is never closed, so a slot always comes.
    pub(crate) async fn in_flight(&self) -> InFlight<'_> {
        InFlight {
            _permit: self.slots.acquire().await.ok(),
        }
    }

    /// Sends a sized request once, holding the slot until the answer is read or the timeout ends.
    pub(crate) async fn send(
        &self,
        in_flight: InFlight<'_>,
        sized: &SizedRequest<'_>,
        timeout: Waiting,
    ) -> Result<Response, Unanswered> {
        let request = sized.request();
        let mut builder = self
            .http
            .post(self.endpoint.url.clone())
            .bearer_auth(self.api_key.as_str())
            .header(ACCEPT, JSON_CONTENT_TYPE)
            .header(CONTENT_TYPE, JSON_CONTENT_TYPE)
            .body(sized.body().text.clone());
        if request.context_length() == ContextLength::Long {
            builder = builder.header(LONG_CONTEXT_HEADER, HEADER_ON);
        }
        if needs_images(request) {
            builder = builder.header(IMAGES_HEADER, HEADER_ON);
        }
        let exchange = async move {
            let response = builder.send().await?;
            let status = response.status();
            let headers = response.headers().clone();
            let body = response.bytes().await?;
            Ok::<(StatusCode, HeaderMap, Vec<u8>), reqwest::Error>((status, headers, body.to_vec()))
        };
        let outcome = tokio::select! {
            exchanged = exchange => match exchanged {
                Ok((status, headers, body)) => read(status, &headers, &body, sized),
                Err(_) => Err(Unanswered::ConnectionFailed),
            },
            () = timeout => Err(Unanswered::ConnectionFailed),
        };
        drop(in_flight);
        outcome
    }
}

/// Whether a request carries images or a Box question, and so needs the images header.
fn needs_images(request: &Request) -> bool {
    request.assets().iter().next().is_some()
        || request
            .questions()
            .iter()
            .any(|(_, question)| matches!(question, Question::Box(_)))
}

/// Reads jev's answer to one attempt: its answers, or why there are none.
fn read(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    sized: &SizedRequest<'_>,
) -> Result<Response, Unanswered> {
    if status.is_success() {
        return parse_response(body, sized.request().questions()).map_err(Unanswered::Failed);
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(Unanswered::Refused(
            Refusal::RateLimited,
            asked_wait(headers),
        ));
    }
    if status.as_u16() == STATUS_OVERLOADED {
        return Err(Unanswered::Refused(
            Refusal::Overloaded,
            asked_wait(headers),
        ));
    }
    let text = String::from_utf8_lossy(body);
    let detail = Detail::new(&text);
    let too_long = serde_json::from_slice::<schema::HTTPBadRequestError>(body)
        .is_ok_and(|failure| failure.detail.error_type() == MAX_TOKENS_EXCEEDED);
    let error = if status == StatusCode::BAD_REQUEST && too_long {
        JevError::TooLongAnswered { detail }
    } else if status == StatusCode::BAD_REQUEST {
        JevError::BrokenRequestRule { detail }
    } else if status == StatusCode::UNAUTHORIZED {
        JevError::BadKey
    } else if status == StatusCode::PAYLOAD_TOO_LARGE {
        JevError::BodyTooLarge {
            size: sized.body().size(),
            limit: BODY_SIZE_LIMIT,
        }
    } else if status == StatusCode::UNSUPPORTED_MEDIA_TYPE {
        JevError::UnsupportedEncoding { detail }
    } else if status == StatusCode::UNPROCESSABLE_ENTITY {
        JevError::ValidationFailed { detail }
    } else {
        JevError::ServerFailure { detail }
    };
    Err(Unanswered::Failed(error))
}

/// The wait a refusal asks for: retry-after-ms first, then retry-after in seconds.
fn asked_wait(headers: &HeaderMap) -> AskedWait {
    header_wait(headers, RETRY_AFTER_MS, MILLISECONDS_PER_SECOND)
        .or_else(|| header_wait(headers, RETRY_AFTER.as_str(), SECONDS_PER_SECOND))
        .map_or(AskedWait::NotAsked, AskedWait::Asked)
}

/// A wait read from a header holding a non-negative number of units.
fn header_wait(headers: &HeaderMap, name: &str, units_per_second: f64) -> Option<Wait> {
    let units: f64 = headers.get(name)?.to_str().ok()?.trim().parse().ok()?;
    Duration::try_from_secs_f64(units / units_per_second)
        .ok()
        .map(Wait::new)
}

/// Renders a request as its body.
pub(crate) fn render_body(request: &Request) -> Body {
    Body {
        text: serde_json::to_string(&schema::SystemOneRequest::of(request))
            .expect("a request body serializes"),
    }
}

/// Renders one question as compact JSON, as it is sent, for the token estimate.
pub(crate) fn render_question(question: &Question) -> Text {
    Text::new(
        &serde_json::to_string(&schema::Question::of(question)).expect("a question serializes"),
    )
}

/// Parses a success body into a response with exactly one answer per question asked.
fn parse_response(body: &[u8], questions: &Questions) -> Result<Response, JevError> {
    let body: schema::SystemOneResponse =
        serde_json::from_slice(body).map_err(|error| malformed(&error.to_string()))?;
    let model =
        Model::new(&body.model).map_err(|_| malformed("the response names an empty model"))?;
    let usage = Usage::new(
        Tokens::new(body.usage.input_tokens),
        Tokens::new(body.usage.output_tokens),
    );
    for name in body.answers.keys() {
        let name = QuestionName::new(name);
        if questions.iter().all(|(asked, _)| *asked != name) {
            return Err(JevError::UnaskedAnswer { name });
        }
    }
    let mut answers = Vec::new();
    for (name, question) in questions.iter() {
        let answer = body
            .answers
            .get(name.as_str())
            .ok_or_else(|| JevError::MissingAnswer { name: name.clone() })?;
        answers.push((name.clone(), parse_answer(answer, question)?));
    }
    Ok(Response::new(model, Answers::new(answers), usage))
}

/// Parses one answer; its type must match its question's.
fn parse_answer(answer: &schema::Answer, question: &Question) -> Result<Answer, JevError> {
    match (question, answer) {
        (Question::Noul(_), schema::Answer::Noul(schema::NoulAnswer { noul })) => {
            Ok(Answer::Noul(Probability::new(*noul)?))
        }
        (
            Question::Choice(choice),
            schema::Answer::Choice(schema::ChoiceAnswer {
                choice: chosen,
                confidence,
                probabilities,
            }),
        ) => {
            let options = choice.options();
            let offered = |key: &str| {
                options
                    .iter()
                    .find(|(name, _)| name.as_str() == key)
                    .map(|(name, _)| name.clone())
                    .ok_or_else(|| {
                        malformed("a choice answer names an option that was not offered")
                    })
            };
            let mut by_option = Vec::new();
            for (key, probability) in probabilities {
                by_option.push((offered(key)?, Probability::new(*probability)?));
            }
            Ok(Answer::Choice(ChoiceAnswer::new(
                offered(chosen)?,
                Confidence::new(*confidence)?,
                by_option,
            )))
        }
        (
            Question::Score(score),
            schema::Answer::Score(schema::ScoreAnswer {
                score: expected,
                confidence,
                probabilities,
            }),
        ) => {
            let levels = score.levels().len();
            let mut by_level = Vec::new();
            for (index, probability) in probabilities {
                if *index >= levels {
                    return Err(malformed(
                        "a score probability names a level the question lacks",
                    ));
                }
                by_level.push((Level::new(*index), Probability::new(*probability)?));
            }
            Ok(Answer::Score(ScoreAnswer::new(
                ExpectedScore::new(*expected),
                Confidence::new(*confidence)?,
                by_level,
            )))
        }
        (
            Question::Box(_),
            schema::Answer::Box(schema::BoxAnswer {
                coordinates,
                confidence,
            }),
        ) => {
            let confidence = match confidence {
                None => BoxConfidence::NotGiven,
                Some(confidence) => BoxConfidence::Given(Confidence::new(*confidence)?),
            };
            Ok(Answer::Box(BoxAnswer::new(
                Fraction::new(coordinates.top)?,
                Fraction::new(coordinates.bottom)?,
                Fraction::new(coordinates.left)?,
                Fraction::new(coordinates.right)?,
                confidence,
            )))
        }
        _ => Err(malformed("an answer's type does not match its question's")),
    }
}

fn malformed(what: &str) -> JevError {
    JevError::MalformedResponse {
        detail: Detail::new(what),
    }
}

mod schema {
    use std::collections::BTreeMap;

    use serde_json::Value;

    use crate::question;

    #[derive(serde::Serialize)]
    pub(super) struct SystemOneRequest<'r> {
        model: &'r str,
        state: &'r Value,
        questions: BTreeMap<&'r str, Question<'r>>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        assets: BTreeMap<&'r str, Asset<'r>>,
    }

    impl<'r> SystemOneRequest<'r> {
        pub(super) fn of(request: &'r question::Request) -> SystemOneRequest<'r> {
            SystemOneRequest {
                model: request.model().as_str(),
                state: request.state().value(),
                questions: request
                    .questions()
                    .iter()
                    .map(|(name, question)| (name.as_str(), Question::of(question)))
                    .collect(),
                assets: request
                    .assets()
                    .iter()
                    .map(|asset| (asset.reference().as_str(), Asset::of(asset)))
                    .collect(),
            }
        }
    }

    #[derive(serde::Serialize)]
    #[serde(tag = "type", rename_all = "lowercase")]
    pub(super) enum Question<'q> {
        Noul(NoulQuestion<'q>),
        Choice(ChoiceQuestion<'q>),
        Score(ScoreQuestion<'q>),
        Box(BoxQuestion<'q>),
    }

    impl<'q> Question<'q> {
        pub(super) fn of(question: &'q question::Question) -> Question<'q> {
            match question {
                question::Question::Noul(noul) => Question::Noul(NoulQuestion {
                    instructions: noul.instructions().value(),
                    criteria: noul.criteria().map(|criteria| NoulCriteria {
                        yes: criteria.yes().value(),
                        no: criteria.no().value(),
                    }),
                }),
                question::Question::Choice(choice) => Question::Choice(ChoiceQuestion {
                    instructions: choice.instructions().value(),
                    criteria: choice
                        .options()
                        .iter()
                        .map(|(name, description)| (name.as_str(), description.value()))
                        .collect(),
                }),
                question::Question::Score(score) => Question::Score(ScoreQuestion {
                    instructions: score.instructions().value(),
                    criteria: score
                        .levels()
                        .iter()
                        .map(question::Criterion::value)
                        .collect(),
                }),
                question::Question::Box(found) => Question::Box(BoxQuestion {
                    instructions: found.instructions().value(),
                }),
            }
        }
    }

    #[derive(serde::Serialize)]
    pub(super) struct NoulQuestion<'q> {
        instructions: &'q Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        criteria: Option<NoulCriteria<'q>>,
    }

    #[derive(serde::Serialize)]
    struct NoulCriteria<'c> {
        #[serde(rename = "true")]
        yes: &'c Value,
        #[serde(rename = "false")]
        no: &'c Value,
    }

    #[derive(serde::Serialize)]
    pub(super) struct ChoiceQuestion<'q> {
        instructions: &'q Value,
        criteria: BTreeMap<&'q str, &'q Value>,
    }

    #[derive(serde::Serialize)]
    pub(super) struct ScoreQuestion<'q> {
        instructions: &'q Value,
        criteria: Vec<&'q Value>,
    }

    #[derive(serde::Serialize)]
    pub(super) struct BoxQuestion<'q> {
        instructions: &'q Value,
    }

    #[derive(serde::Serialize)]
    struct Asset<'a> {
        #[serde(rename = "type")]
        kind: &'static str,
        format: &'static str,
        data_base64: &'a str,
    }

    impl<'a> Asset<'a> {
        fn of(asset: &'a question::Asset) -> Asset<'a> {
            Asset {
                kind: "image",
                format: match asset.format() {
                    question::ImageFormat::Png => "png",
                    question::ImageFormat::Jpg => "jpg",
                },
                data_base64: asset.data().as_str(),
            }
        }
    }

    #[derive(serde::Deserialize)]
    pub(super) struct SystemOneResponse {
        pub(super) model: String,
        pub(super) answers: BTreeMap<String, Answer>,
        pub(super) usage: Usage,
    }

    #[derive(serde::Deserialize)]
    #[serde(tag = "type", rename_all = "lowercase")]
    pub(super) enum Answer {
        Noul(NoulAnswer),
        Choice(ChoiceAnswer),
        Score(ScoreAnswer),
        Box(BoxAnswer),
    }

    #[derive(serde::Deserialize)]
    pub(super) struct NoulAnswer {
        pub(super) noul: f64,
    }

    #[derive(serde::Deserialize)]
    pub(super) struct ChoiceAnswer {
        pub(super) choice: String,
        pub(super) confidence: f64,
        pub(super) probabilities: BTreeMap<String, f64>,
    }

    #[derive(serde::Deserialize)]
    pub(super) struct ScoreAnswer {
        pub(super) score: f64,
        pub(super) confidence: f64,
        pub(super) probabilities: BTreeMap<usize, f64>,
    }

    #[derive(serde::Deserialize)]
    pub(super) struct BoxAnswer {
        #[serde(rename = "box")]
        pub(super) coordinates: BoxCoordinates,
        pub(super) confidence: Option<f64>,
    }

    #[derive(serde::Deserialize)]
    pub(super) struct BoxCoordinates {
        pub(super) top: f64,
        pub(super) bottom: f64,
        pub(super) left: f64,
        pub(super) right: f64,
    }

    #[derive(serde::Deserialize)]
    pub(super) struct Usage {
        pub(super) input_tokens: u64,
        pub(super) output_tokens: u64,
    }

    #[derive(serde::Deserialize)]
    pub(super) struct HTTPBadRequestError {
        pub(super) detail: BadRequestDetail,
    }

    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    pub(super) enum BadRequestDetail {
        Message(String),
        Typed { error_type: String },
    }

    impl BadRequestDetail {
        pub(super) fn error_type(&self) -> &str {
            match self {
                BadRequestDetail::Message(message) => message,
                BadRequestDetail::Typed { error_type } => error_type,
            }
        }
    }
}
