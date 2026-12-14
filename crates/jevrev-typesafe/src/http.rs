use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use serde_json::Value;
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::answer::{self, Answers, BoxConfidence, Response};
use crate::caller::{
    ApiKey, Bytes, Concurrency, Confidence, Detail, ExpectedScore, Fraction, Level, Model,
    Probability, QuestionName, RequestTimeout, RetryAfter, Text, Tokens, UserAgent,
};
use crate::error::JevError;
use crate::estimate::{BODY_SIZE_LIMIT, SizedRequest};
use crate::question::{self, ContextLength, Questions, Request};

pub const SYSTEM_ONE_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
const JSON_CONTENT_TYPE: &str = "application/json";
const LONG_CONTEXT_HEADER: &str = "TypeSafe-Danger-Zone-Long-Context";
const IMAGES_HEADER: &str = "TypeSafe-Danger-Zone-Images";
const HEADER_ON: &str = "true";
const RETRY_AFTER_MS: &str = "retry-after-ms";
const MILLISECONDS_PER_SECOND: f64 = 1_000.0;
const SECONDS_PER_SECOND: f64 = 1.0;
const STATUS_OVERLOADED: u16 = 529;
const MAX_TOKENS_EXCEEDED: &str = "max_tokens_exceeded";
const HTTP_SCHEMES: [&str; 2] = ["http", "https"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    url: reqwest::Url,
}

impl Endpoint {
    pub fn parse(url: &str) -> Result<Endpoint, JevError> {
        let url = reqwest::Url::parse(url).map_err(|_| JevError::InvalidEndpoint)?;
        if !HTTP_SCHEMES.contains(&url.scheme()) {
            return Err(JevError::InvalidEndpoint);
        }
        Ok(Endpoint { url })
    }
}

pub(crate) struct Body {
    text: String,
}

impl Body {
    pub(crate) fn size(&self) -> Bytes {
        Bytes::new(u64::try_from(self.text.len()).unwrap_or(u64::MAX))
    }
}

pub(crate) enum Unanswered {
    RateLimited(Option<RetryAfter>),
    Overloaded(Option<RetryAfter>),
    ConnectionFailed,
    Failed(JevError),
}

pub(crate) struct Transport {
    http: reqwest::Client,
    endpoint: Endpoint,
    api_key: ApiKey,
    slots: Semaphore,
}

pub(crate) struct InFlight<'a> {
    _permit: Option<SemaphorePermit<'a>>,
}

impl Transport {
    pub(crate) fn new(
        api_key: ApiKey,
        user_agent: &UserAgent,
        endpoint: Endpoint,
        concurrency: Concurrency,
    ) -> Result<Transport, JevError> {
        let http = reqwest::Client::builder()
            .user_agent(user_agent.as_str())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| JevError::TransportUnavailable)?;
        let slots = Semaphore::new(concurrency.requests().get().min(Semaphore::MAX_PERMITS));
        Ok(Transport {
            http,
            endpoint,
            api_key,
            slots,
        })
    }

    pub(crate) async fn in_flight(&self) -> InFlight<'_> {
        InFlight {
            _permit: self.slots.acquire().await.ok(),
        }
    }

    pub(crate) async fn send(
        &self,
        in_flight: InFlight<'_>,
        sized: &SizedRequest<'_>,
        timeout: RequestTimeout,
    ) -> Result<Response, Unanswered> {
        let request = sized.request();
        let mut builder = self
            .http
            .post(self.endpoint.url.clone())
            .bearer_auth(self.api_key.as_str())
            .header(ACCEPT, JSON_CONTENT_TYPE)
            .header(CONTENT_TYPE, JSON_CONTENT_TYPE)
            .timeout(timeout.duration())
            .body(sized.body().text.clone());
        if request.context_length() == ContextLength::Long {
            builder = builder.header(LONG_CONTEXT_HEADER, HEADER_ON);
        }
        if needs_images(request) {
            builder = builder.header(IMAGES_HEADER, HEADER_ON);
        }
        let exchanged = async {
            let response = builder.send().await?;
            let status = response.status();
            let headers = response.headers().clone();
            let body = response.bytes().await?;
            Ok::<_, reqwest::Error>((status, headers, body))
        }
        .await;
        drop(in_flight);
        match exchanged {
            Ok((status, headers, body)) => read(status, &headers, &body, sized),
            Err(_) => Err(Unanswered::ConnectionFailed),
        }
    }
}

fn needs_images(request: &Request) -> bool {
    request.assets().iter().next().is_some()
        || request
            .questions()
            .iter()
            .any(|(_, question)| matches!(question, question::Question::Box(_)))
}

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
        return Err(Unanswered::RateLimited(retry_after(headers)));
    }
    if status.as_u16() == STATUS_OVERLOADED {
        return Err(Unanswered::Overloaded(retry_after(headers)));
    }
    let text = String::from_utf8_lossy(body);
    let detail = Detail::new(&text);
    let too_long = serde_json::from_slice::<HTTPBadRequestError>(body)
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

fn retry_after(headers: &HeaderMap) -> Option<RetryAfter> {
    retry_after_header(headers, RETRY_AFTER_MS, MILLISECONDS_PER_SECOND)
        .or_else(|| retry_after_header(headers, RETRY_AFTER.as_str(), SECONDS_PER_SECOND))
}

fn retry_after_header(
    headers: &HeaderMap,
    name: &str,
    units_per_second: f64,
) -> Option<RetryAfter> {
    let units: f64 = headers.get(name)?.to_str().ok()?.trim().parse().ok()?;
    Duration::try_from_secs_f64(units / units_per_second)
        .ok()
        .map(RetryAfter::new)
}

pub(crate) fn render_body(request: &Request) -> Body {
    Body {
        text: serde_json::to_string(&SystemOneRequest::of(request))
            .expect("a request body serializes"),
    }
}

pub(crate) fn render_question(question: &question::Question) -> Text {
    Text::new(&serde_json::to_string(&Question::of(question)).expect("a question serializes"))
}

fn parse_response(body: &[u8], questions: &Questions) -> Result<Response, JevError> {
    let body: SystemOneResponse =
        serde_json::from_slice(body).map_err(|error| malformed(&error.to_string()))?;
    let model =
        Model::new(&body.model).map_err(|_| malformed("the response names an empty model"))?;
    let usage = answer::Usage::new(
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

fn parse_answer(
    answer: &Answer,
    question: &question::Question,
) -> Result<answer::Answer, JevError> {
    match (question, answer) {
        (question::Question::Noul(_), Answer::Noul(NoulAnswer { noul })) => {
            Ok(answer::Answer::Noul(Probability::new(*noul)?))
        }
        (
            question::Question::Choice(choice),
            Answer::Choice(ChoiceAnswer {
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
            Ok(answer::Answer::Choice(answer::ChoiceAnswer::new(
                offered(chosen)?,
                Confidence::new(*confidence)?,
                by_option,
            )))
        }
        (
            question::Question::Score(score),
            Answer::Score(ScoreAnswer {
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
            Ok(answer::Answer::Score(answer::ScoreAnswer::new(
                ExpectedScore::new(*expected),
                Confidence::new(*confidence)?,
                by_level,
            )))
        }
        (
            question::Question::Box(_),
            Answer::Box(BoxAnswer {
                coordinates,
                confidence,
            }),
        ) => {
            let confidence = match confidence {
                None => BoxConfidence::NotGiven,
                Some(confidence) => BoxConfidence::Given(Confidence::new(*confidence)?),
            };
            Ok(answer::Answer::Box(answer::BoxAnswer::new(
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

#[derive(serde::Serialize)]
struct SystemOneRequest<'r> {
    model: &'r str,
    state: &'r Value,
    questions: BTreeMap<&'r str, Question<'r>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    assets: BTreeMap<&'r str, Asset>,
}

impl<'r> SystemOneRequest<'r> {
    fn of(request: &'r question::Request) -> SystemOneRequest<'r> {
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
enum Question<'q> {
    Noul(NoulQuestion<'q>),
    Choice(ChoiceQuestion<'q>),
    Score(ScoreQuestion<'q>),
    Box(BoxQuestion<'q>),
}

impl<'q> Question<'q> {
    fn of(question: &'q question::Question) -> Question<'q> {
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
struct NoulQuestion<'q> {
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
struct ChoiceQuestion<'q> {
    instructions: &'q Value,
    criteria: BTreeMap<&'q str, &'q Value>,
}

#[derive(serde::Serialize)]
struct ScoreQuestion<'q> {
    instructions: &'q Value,
    criteria: Vec<&'q Value>,
}

#[derive(serde::Serialize)]
struct BoxQuestion<'q> {
    instructions: &'q Value,
}

#[derive(serde::Serialize)]
struct Asset {
    #[serde(rename = "type")]
    kind: &'static str,
    format: &'static str,
    data_base64: String,
}

impl Asset {
    fn of(asset: &question::Asset) -> Asset {
        Asset {
            kind: "image",
            format: match asset.format() {
                question::ImageFormat::Png => "png",
                question::ImageFormat::Jpg => "jpg",
            },
            data_base64: STANDARD.encode(asset.data().bytes()),
        }
    }
}

#[derive(serde::Deserialize)]
struct SystemOneResponse {
    model: String,
    answers: BTreeMap<String, Answer>,
    usage: Usage,
}

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Answer {
    Noul(NoulAnswer),
    Choice(ChoiceAnswer),
    Score(ScoreAnswer),
    Box(BoxAnswer),
}

#[derive(serde::Deserialize)]
struct NoulAnswer {
    noul: f64,
}

#[derive(serde::Deserialize)]
struct ChoiceAnswer {
    choice: String,
    confidence: f64,
    probabilities: BTreeMap<String, f64>,
}

#[derive(serde::Deserialize)]
struct ScoreAnswer {
    score: f64,
    confidence: f64,
    probabilities: BTreeMap<usize, f64>,
}

#[derive(serde::Deserialize)]
struct BoxAnswer {
    #[serde(rename = "box")]
    coordinates: BoxCoordinates,
    confidence: Option<f64>,
}

#[derive(serde::Deserialize)]
struct BoxCoordinates {
    top: f64,
    bottom: f64,
    left: f64,
    right: f64,
}

#[derive(serde::Deserialize)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
}

#[derive(serde::Deserialize)]
struct HTTPBadRequestError {
    detail: BadRequestDetail,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum BadRequestDetail {
    Message(String),
    Typed { error_type: String },
}

impl BadRequestDetail {
    fn error_type(&self) -> &str {
        match self {
            BadRequestDetail::Message(message) => message,
            BadRequestDetail::Typed { error_type } => error_type,
        }
    }
}
