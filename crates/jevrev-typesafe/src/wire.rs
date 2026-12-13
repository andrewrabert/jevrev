//! Wire edge: domain values to and from HTTP and JSON. The HTTP client, status codes,
//! headers, JSON values, URLs and the runtime clock appear only here. A response leaves this
//! module as domain values or a typed error; nothing raw travels inward.

use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use serde_json::{Map, Value};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::answer::{
    Answer, Answers, BoxAnswer, BoxConfidence, ChoiceAnswer, Response, ScoreAnswer, Usage,
};
use crate::caller::{
    ApiKey, Bytes, ClockTime, Concurrency, Confidence, Detail, ExpectedScore, Fraction, Level,
    Model, Nesting, Probability, QuestionName, Text, Tokens, UserAgent, Wait,
};
use crate::clock::Waiting;
use crate::error::JevError;
use crate::estimate::{BODY_SIZE_LIMIT, SizedRequest};
use crate::pacing::{AskedWait, Refusal};
use crate::question::{
    ContextLength, Entry, ImageFormat, NESTING_LIMIT, Question, Questions, Request,
};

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
/// The code in a 400 body that means the request is longer than the context length.
const MAX_TOKENS_EXCEEDED: &str = "max_tokens_exceeded";
/// The URL schemes an endpoint may use.
const HTTP_SCHEMES: [&str; 2] = ["http", "https"];
/// Characters below this are escaped as \u00XX in JSON strings.
const CONTROL_CHARACTERS_BELOW: u32 = 0x20;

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
    let error = if status == StatusCode::BAD_REQUEST && text.contains(MAX_TOKENS_EXCEEDED) {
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
    let mut out = String::new();
    out.push_str("{\"model\":");
    push_string(&mut out, request.model().as_str());
    out.push_str(",\"state\":");
    push_entry(&mut out, request.state().entry());
    out.push_str(",\"questions\":{");
    for (index, (name, question)) in request.questions().iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_string(&mut out, name.as_str());
        out.push(':');
        push_question(&mut out, question);
    }
    out.push('}');
    let mut assets = request.assets().iter().peekable();
    if assets.peek().is_some() {
        out.push_str(",\"assets\":{");
        for (index, asset) in assets.enumerate() {
            if index > 0 {
                out.push(',');
            }
            push_string(&mut out, asset.reference().as_str());
            out.push_str(":{\"type\":\"image\",\"format\":");
            push_string(
                &mut out,
                match asset.format() {
                    ImageFormat::Png => "png",
                    ImageFormat::Jpg => "jpg",
                },
            );
            out.push_str(",\"data_base64\":");
            push_string(&mut out, asset.data().as_str());
            out.push('}');
        }
        out.push('}');
    }
    out.push('}');
    Body { text: out }
}

/// Renders one question as compact JSON, as it is sent, for the token estimate.
pub(crate) fn render_question(question: &Question) -> Text {
    let mut out = String::new();
    push_question(&mut out, question);
    Text::new(&out)
}

/// Appends one question as compact JSON.
fn push_question(out: &mut String, question: &Question) {
    match question {
        Question::Noul(noul) => {
            out.push_str("{\"type\":\"noul\",\"instructions\":");
            push_entry(out, noul.instructions());
            if let Some(criteria) = noul.criteria() {
                out.push_str(",\"criteria\":{\"true\":");
                push_entry(out, criteria.yes());
                out.push_str(",\"false\":");
                push_entry(out, criteria.no());
                out.push('}');
            }
            out.push('}');
        }
        Question::Choice(choice) => {
            out.push_str("{\"type\":\"choice\",\"instructions\":");
            push_entry(out, choice.instructions());
            out.push_str(",\"criteria\":{");
            for (index, (name, description)) in choice.options().iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                push_string(out, name.as_str());
                out.push(':');
                push_entry(out, description);
            }
            out.push_str("}}");
        }
        Question::Score(score) => {
            out.push_str("{\"type\":\"score\",\"instructions\":");
            push_entry(out, score.instructions());
            out.push_str(",\"criteria\":[");
            for (index, level) in score.levels().iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                push_entry(out, level);
            }
            out.push_str("]}");
        }
        Question::Box(found) => {
            out.push_str("{\"type\":\"box\",\"instructions\":");
            push_entry(out, found.instructions());
            out.push('}');
        }
    }
}

/// Appends text as a JSON string, or structure as its compact JSON.
fn push_entry(out: &mut String, entry: &Entry) {
    match entry {
        Entry::Text(text) => push_string(out, text.as_str()),
        Entry::Structure(structure) => out.push_str(structure.json().as_str()),
    }
}

/// Appends text as a JSON string.
fn push_string(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            control if u32::from(control) < CONTROL_CHARACTERS_BELOW => {
                out.push_str(&format!("\\u{:04x}", u32::from(control)));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

/// Parses caller JSON into compact JSON and its nesting, enforcing the request rules.
pub(crate) fn parse_structure(json: &str) -> Result<(Text, Nesting), JevError> {
    let value: Value = serde_json::from_str(json).map_err(|_| JevError::NotJson)?;
    if !(value.is_object() || value.is_array()) {
        return Err(JevError::NotStructure);
    }
    let nesting = nesting_of(&value);
    if nesting > NESTING_LIMIT {
        return Err(JevError::TooDeep {
            nesting,
            limit: NESTING_LIMIT,
        });
    }
    let compact = serde_json::to_string(&value).map_err(|_| JevError::NotJson)?;
    Ok((Text::new(&compact), nesting))
}

/// How many levels of objects and arrays a JSON value nests.
fn nesting_of(value: &Value) -> Nesting {
    match value {
        Value::Array(items) => items
            .iter()
            .map(nesting_of)
            .max()
            .unwrap_or(Nesting::FLAT)
            .deeper(),
        Value::Object(fields) => fields
            .values()
            .map(nesting_of)
            .max()
            .unwrap_or(Nesting::FLAT)
            .deeper(),
        _ => Nesting::FLAT,
    }
}

/// Parses a success body into a response with exactly one answer per question asked.
fn parse_response(body: &[u8], questions: &Questions) -> Result<Response, JevError> {
    let value: Value =
        serde_json::from_slice(body).map_err(|_| malformed("the response body is not JSON"))?;
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("the response names no model"))?;
    let model = Model::new(model).map_err(|_| malformed("the response names an empty model"))?;
    let usage = value
        .get("usage")
        .ok_or_else(|| malformed("the response has no usage"))?;
    let usage = Usage::new(
        tokens(usage, "input_tokens")?,
        tokens(usage, "output_tokens")?,
    );
    let given = value
        .get("answers")
        .and_then(Value::as_object)
        .ok_or_else(|| malformed("the response has no answers"))?;
    for name in given.keys() {
        let name = QuestionName::new(name);
        if questions.iter().all(|(asked, _)| *asked != name) {
            return Err(JevError::UnaskedAnswer { name });
        }
    }
    let mut answers = Vec::new();
    for (name, question) in questions.iter() {
        let answer = given
            .get(name.as_str())
            .ok_or_else(|| JevError::MissingAnswer { name: name.clone() })?;
        answers.push((name.clone(), parse_answer(answer, question)?));
    }
    Ok(Response::new(model, Answers::new(answers), usage))
}

/// Parses one answer; its type must match its question's.
fn parse_answer(answer: &Value, question: &Question) -> Result<Answer, JevError> {
    let kind = answer
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("an answer has no type"))?;
    match (question, kind) {
        (Question::Noul(_), "noul") => Ok(Answer::Noul(Probability::new(number(answer, "noul")?)?)),
        (Question::Choice(choice), "choice") => {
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
            let chosen = answer
                .get("choice")
                .and_then(Value::as_str)
                .ok_or_else(|| malformed("a choice answer has no choice"))?;
            let chosen = offered(chosen)?;
            let confidence = Confidence::new(number(answer, "confidence")?)?;
            let mut probabilities = Vec::new();
            for (key, value) in object(answer, "probabilities")? {
                probabilities.push((offered(key.as_str())?, probability(value)?));
            }
            Ok(Answer::Choice(ChoiceAnswer::new(
                chosen,
                confidence,
                probabilities,
            )))
        }
        (Question::Score(score), "score") => {
            let levels = score.levels().len();
            let expected = ExpectedScore::new(number(answer, "score")?);
            let confidence = Confidence::new(number(answer, "confidence")?)?;
            let mut probabilities = Vec::new();
            for (key, value) in object(answer, "probabilities")? {
                let index: usize = key
                    .parse()
                    .map_err(|_| malformed("a score probability is not keyed by a level number"))?;
                if index >= levels {
                    return Err(malformed(
                        "a score probability names a level the question lacks",
                    ));
                }
                probabilities.push((Level::new(index), probability(value)?));
            }
            Ok(Answer::Score(ScoreAnswer::new(
                expected,
                confidence,
                probabilities,
            )))
        }
        (Question::Box(_), "box") => {
            let edges = answer
                .get("box")
                .ok_or_else(|| malformed("a box answer has no box"))?;
            let confidence = match answer.get("confidence") {
                None | Some(Value::Null) => BoxConfidence::NotGiven,
                Some(value) => BoxConfidence::Given(Confidence::new(
                    value
                        .as_f64()
                        .ok_or_else(|| malformed("a box confidence is not a number"))?,
                )?),
            };
            Ok(Answer::Box(BoxAnswer::new(
                fraction(edges, "top")?,
                fraction(edges, "bottom")?,
                fraction(edges, "left")?,
                fraction(edges, "right")?,
                confidence,
            )))
        }
        _ => Err(malformed("an answer's type does not match its question's")),
    }
}

/// A token count from the usage object.
fn tokens(usage: &Value, field: &str) -> Result<Tokens, JevError> {
    usage
        .get(field)
        .and_then(Value::as_u64)
        .map(Tokens::new)
        .ok_or_else(|| malformed("the usage lacks a token count"))
}

/// A number field of an answer.
fn number(value: &Value, field: &str) -> Result<f64, JevError> {
    value
        .get(field)
        .and_then(Value::as_f64)
        .ok_or_else(|| malformed("an answer lacks a number"))
}

fn object<'a>(value: &'a Value, field: &str) -> Result<&'a Map<String, Value>, JevError> {
    value
        .get(field)
        .and_then(Value::as_object)
        .ok_or_else(|| malformed("an answer lacks its probabilities"))
}

/// A probability value.
fn probability(value: &Value) -> Result<Probability, JevError> {
    Probability::new(
        value
            .as_f64()
            .ok_or_else(|| malformed("a probability is not a number"))?,
    )
}

/// One edge of a box.
fn fraction(edges: &Value, field: &str) -> Result<Fraction, JevError> {
    Fraction::new(number(edges, field)?)
}

/// A malformed-response error saying what was wrong.
fn malformed(what: &str) -> JevError {
    JevError::MalformedResponse {
        detail: Detail::new(what),
    }
}
