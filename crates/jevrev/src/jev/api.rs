use anyhow::{Context, anyhow, bail};
use std::ffi::OsStr;
use std::time::{Duration, SystemTime};

use indexmap::IndexMap;
use reqwest_middleware::ClientWithMiddleware;
use rig_core::ProviderResponseError;
use rig_core::error::ErrorReport;

use crate::Error;
use crate::jev::ask::{Criteria, Instructions};
use crate::jev::cache::{Cache, CacheKey};
use crate::jev::throttle::Throttle;
use crate::retry::{RetryPolicy, Verdict};

const MAX_ERROR_BODY_LENGTH: usize = 200;

#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn try_new(value: impl AsRef<OsStr>) -> Result<ApiKey, Error> {
        let value = value.as_ref();
        let value = value
            .to_str()
            .ok_or_else(|| anyhow!("the API key is not UTF-8"))?;
        if value.is_empty() {
            bail!("the API key is empty");
        }
        Ok(ApiKey(value.to_string()))
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseUrl(url::Url);

impl Default for BaseUrl {
    fn default() -> BaseUrl {
        BaseUrl(url::Url::parse("https://api.typesafe.ai").expect("a valid URL"))
    }
}

impl BaseUrl {
    pub fn try_new(value: impl AsRef<OsStr>) -> Result<BaseUrl, Error> {
        let value = value.as_ref();
        let value = value
            .to_str()
            .ok_or_else(|| anyhow!("the base URL: {value:?} is not UTF-8"))?;
        match url::Url::parse(value) {
            Ok(url) if url.has_host() => Ok(BaseUrl(url)),
            _ => bail!("{value:?} is not an absolute URL"),
        }
    }

    fn systemone(&self) -> url::Url {
        let mut url = self.0.clone();
        url.path_segments_mut()
            .expect("a URL with a host has path segments")
            .pop_if_empty()
            .extend(["v1", "systemone"]);
        url
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeout(Option<Duration>);

impl Default for Timeout {
    fn default() -> Timeout {
        Timeout(Some(Duration::from_secs(90)))
    }
}

impl Timeout {
    pub fn try_new(value: impl AsRef<OsStr>) -> Result<Timeout, Error> {
        let value = value.as_ref();
        let value = value
            .to_str()
            .ok_or_else(|| anyhow!("the timeout: {value:?} is not UTF-8"))?;
        match value.parse::<f64>() {
            Ok(seconds) if seconds > 0.0 => Ok(Timeout(Duration::try_from_secs_f64(seconds).ok())),
            _ => bail!("{value:?} is not a positive number"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(transparent)]
pub struct Model(String);

impl Default for Model {
    fn default() -> Model {
        Model("jev-latest".to_string())
    }
}

impl Model {
    pub fn try_new(value: impl AsRef<OsStr>) -> Result<Model, Error> {
        let value = value.as_ref();
        let value = value
            .to_str()
            .ok_or_else(|| anyhow!("the model: {value:?} is not UTF-8"))?;
        if value.is_empty() {
            bail!("the model is empty");
        }
        Ok(Model(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AskRequest {
    pub(crate) url: url::Url,
    pub(crate) body: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NoulAnswer {
    pub question: String,
    pub probability: Probability,
}

#[derive(Clone)]
pub struct Client {
    http: ClientWithMiddleware,
    api_key: ApiKey,
    url: url::Url,
    model: Model,
    caches: Vec<Cache>,
    retry: RetryPolicy,
    /// Shared by this client's clones, so a rate limit on one request slows every request.
    throttle: std::sync::Arc<Throttle>,
}

/// Why a request to jev got no answer.
enum Failure {
    /// jev answered with an error status, as rig reports it.
    Status(reqwest::StatusCode, Box<ErrorReport>, String),
    /// The request did not get a response.
    Transport(reqwest_middleware::Error),
    /// The response did not read or decode.
    Response(String),
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SystemOneRequest {
    pub model: Model,
    pub state: String,
    pub questions: Questions,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Questions(IndexMap<String, Question>);

impl Questions {
    pub fn try_new(questions: IndexMap<String, Question>) -> Result<Questions, Error> {
        if questions.is_empty() {
            bail!("questions: none given");
        }
        Ok(Questions(questions))
    }

    pub fn contains(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }
}

impl PartialEq for Questions {
    fn eq(&self, other: &Questions) -> bool {
        self.0.iter().eq(other.0.iter())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Question {
    Noul {
        instructions: Instructions,
        #[serde(skip_serializing_if = "Option::is_none")]
        criteria: Option<Criteria>,
    },
}

#[nutype::nutype(
    validate(finite, greater_or_equal = 0.0, less_or_equal = 1.0),
    derive(
        Debug,
        Clone,
        Copy,
        PartialEq,
        PartialOrd,
        Serialize,
        Deserialize,
        Into
    )
)]
pub struct Probability(f64);

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemOneResponse {
    model: String,
    answers: IndexMap<String, Answer>,
    usage: Usage,
}

impl SystemOneResponse {
    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn answers(&self) -> &IndexMap<String, Answer> {
        &self.answers
    }

    pub fn usage(&self) -> Usage {
        self.usage
    }
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Answer {
    Noul { noul: Probability },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl Client {
    pub fn new(
        api_key: ApiKey,
        base_url: &BaseUrl,
        model: Model,
        timeout: Timeout,
        caches: Vec<Cache>,
    ) -> Result<Client, Error> {
        Client::build(api_key, base_url, model, timeout, caches, None)
    }

    #[cfg(test)]
    fn with_transport(
        api_key: ApiKey,
        base_url: &BaseUrl,
        model: Model,
        caches: Vec<Cache>,
        transport: std::sync::Arc<dyn reqwest_middleware::Middleware>,
    ) -> Result<Client, Error> {
        Client::build(
            api_key,
            base_url,
            model,
            Timeout::default(),
            caches,
            Some(transport),
        )
    }

    fn build(
        api_key: ApiKey,
        base_url: &BaseUrl,
        model: Model,
        timeout: Timeout,
        caches: Vec<Cache>,
        transport: Option<std::sync::Arc<dyn reqwest_middleware::Middleware>>,
    ) -> Result<Client, Error> {
        let mut builder = reqwest::Client::builder()
            .user_agent(format!("{}/{}", crate::APP_NAME, crate::APP_VERSION))
            .redirect(reqwest::redirect::Policy::none());
        if let Timeout(Some(timeout)) = timeout {
            builder = builder.connect_timeout(timeout).read_timeout(timeout);
        }
        let http = builder.build().with_context(|| "HTTP".to_string())?;
        let mut http = reqwest_middleware::ClientBuilder::new(http);
        if let Some(transport) = transport {
            http = http.with_arc(transport);
        }
        Ok(Client {
            http: http.build(),
            api_key,
            url: base_url.systemone(),
            model,
            caches,
            retry: RetryPolicy::default(),
            throttle: Default::default(),
        })
    }

    #[cfg(test)]
    fn with_retry(self, retry: RetryPolicy) -> Client {
        Client { retry, ..self }
    }

    pub async fn ask(&self, questions: Questions, state: String) -> Result<NoulAnswers, Error> {
        let keys: Vec<CacheKey> = questions
            .0
            .values()
            .map(|question| CacheKey::new(&self.url, &self.model, &state, question))
            .collect();
        let mut found: Vec<Option<Probability>> = vec![None; keys.len()];
        for (n, cache) in self.caches.iter().enumerate() {
            let missing: Vec<usize> = (0..keys.len()).filter(|&i| found[i].is_none()).collect();
            if missing.is_empty() {
                break;
            }
            let cached = cache
                .get(missing.iter().map(|&i| keys[i]).collect())
                .await?;
            for (i, probability) in missing.into_iter().zip(cached) {
                if let Some(probability) = probability {
                    for earlier in &self.caches[..n] {
                        earlier.put(keys[i], probability)?;
                    }
                    found[i] = Some(probability);
                }
            }
        }
        let missed: IndexMap<String, Question> = questions
            .0
            .iter()
            .zip(&found)
            .filter(|(_, probability)| probability.is_none())
            .map(|((name, question), _)| (name.clone(), question.clone()))
            .collect();
        if !missed.is_empty() {
            let request = SystemOneRequest {
                model: self.model.clone(),
                state,
                questions: Questions(missed),
            };
            let ask_request = AskRequest {
                url: self.url.clone(),
                body: serde_json::to_string(&request).expect("a request serializes"),
            };
            let response = self.ask_request(&ask_request).await?;
            let answers = NoulAnswers::try_new(&response, &request.questions)
                .map_err(|e| anyhow!("POST {}: {e}", self.url))?;
            let unanswered = keys
                .iter()
                .zip(found.iter_mut())
                .filter(|(_, probability)| probability.is_none());
            for ((key, slot), answer) in unanswered.zip(answers.0) {
                for cache in &self.caches {
                    cache.put(*key, answer.probability)?;
                }
                *slot = Some(answer.probability);
            }
        }
        questions
            .0
            .into_keys()
            .zip(found)
            .map(|(question, probability)| {
                let probability = probability
                    .ok_or_else(|| anyhow!("answers: question {question:?} has no answer"))?;
                Ok(NoulAnswer {
                    question,
                    probability,
                })
            })
            .collect::<Result<_, _>>()
            .map(NoulAnswers)
    }

    /// Writes every answer the caches hold back; the first error, after every cache is done.
    pub fn finish(&self) -> Result<(), Error> {
        let mut first = Ok(());
        for cache in &self.caches {
            let done = cache.finish();
            if first.is_ok() {
                first = done;
            }
        }
        first
    }

    /// jev's response to `request`. A failure worth retrying is sent again as long as
    /// `self.retry` says: a status rig calls retryable, such as 429, after the wait the
    /// response asks for, or a connection that failed or timed out. Every attempt waits its turn
    /// under `self.throttle`, and a 429 or 529 holds every request until its wait is over.
    async fn ask_request(&self, request: &AskRequest) -> Result<SystemOneResponse, Error> {
        let endpoint = format!("POST {}", request.url);
        let mut retries = 0;
        loop {
            self.throttle.wait().await;
            let failure = match self.send(request).await {
                Ok(response) => {
                    self.throttle.speed_up();
                    return Ok(response);
                }
                Err(failure) => failure,
            };
            let (verdict, message) = match failure {
                Failure::Status(status, report, message) => {
                    let now = SystemTime::now();
                    let verdict = self.retry.verdict(&report, retries, now);
                    if status.as_u16() == 429 || status.as_u16() == 529 {
                        // Every other request holds off, even when this one is not sent again.
                        let pause = match verdict {
                            Verdict::Retry(wait) => wait,
                            Verdict::GaveUp(_) | Verdict::Final => {
                                self.retry.pause(retries, report.retry_after(now))
                            }
                        };
                        self.throttle.slow_down(tokio::time::Instant::now(), pause);
                    }
                    (verdict, message)
                }
                Failure::Transport(e) if e.is_connect() || e.is_timeout() => {
                    (self.retry.retry(retries, None), e.to_string())
                }
                Failure::Transport(e) => (Verdict::Final, e.to_string()),
                Failure::Response(message) => (Verdict::Final, message),
            };
            match verdict {
                Verdict::Retry(wait) => {
                    retries += 1;
                    eprintln!(
                        "jev: {endpoint}: {message}; retrying in {:.1}s (retry {retries}/{})",
                        wait.as_secs_f64(),
                        self.retry.max_retries
                    );
                    tokio::time::sleep(wait).await;
                }
                Verdict::GaveUp(why) => bail!("{endpoint}: {message}; giving up: {why}"),
                Verdict::Final => bail!("{endpoint}: {message}"),
            }
        }
    }

    /// Sends `request` once.
    async fn send(&self, request: &AskRequest) -> Result<SystemOneResponse, Failure> {
        let response = self
            .http
            .post(request.url.clone())
            .bearer_auth(&self.api_key.0)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(request.body.clone())
            .send()
            .await
            .map_err(Failure::Transport)?;
        let status = response.status();
        if !status.is_success() {
            let headers = response.headers().clone();
            let body = response
                .text()
                .await
                .map_err(|e| Failure::Response(e.to_string()))?;
            let shown: String = body.trim().chars().take(MAX_ERROR_BODY_LENGTH).collect();
            let report = rig_core::ProviderError::ProviderResponse(
                ProviderResponseError::new(status, body).with_headers(Some(headers)),
            )
            .report();
            return Err(Failure::Status(
                status,
                Box::new(report),
                format!("{status} {shown}"),
            ));
        }
        let body = response
            .bytes()
            .await
            .map_err(|e| Failure::Response(e.to_string()))?;
        serde_json::from_slice(&body).map_err(|e| Failure::Response(e.to_string()))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NoulAnswers(Vec<NoulAnswer>);

impl NoulAnswers {
    pub fn try_new(
        response: &SystemOneResponse,
        questions: &Questions,
    ) -> Result<NoulAnswers, Error> {
        if let Some(name) = response.answers.keys().find(|n| !questions.contains(n)) {
            bail!("answers: {name:?} is not a question that was asked");
        }
        questions
            .names()
            .map(|name| match response.answers.get(name) {
                Some(Answer::Noul { noul }) => Ok(NoulAnswer {
                    question: name.to_string(),
                    probability: *noul,
                }),
                None => bail!("answers: question {name:?} has no answer"),
            })
            .collect::<Result<_, _>>()
            .map(NoulAnswers)
    }

    pub fn iter(&self) -> impl Iterator<Item = &NoulAnswer> {
        self.0.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(body: &str) -> serde_json::Result<SystemOneResponse> {
        serde_json::from_str(body)
    }

    fn body(answers: &str) -> String {
        format!(
            r#"{{"model": "jev-1.14.0", "answers": {answers}, "usage": {{"input_tokens": 120, "output_tokens": 12}}}}"#
        )
    }

    #[test]
    fn parses_a_full_response() {
        let response = parse(&body(r#"{"q1": {"type": "noul", "noul": 0.98}}"#)).unwrap();
        assert_eq!(response.model(), "jev-1.14.0");
        assert_eq!(
            *response.answers(),
            IndexMap::from([(
                "q1".to_string(),
                Answer::Noul {
                    noul: Probability::try_new(0.98).unwrap()
                }
            )])
        );
        assert_eq!(
            response.usage(),
            Usage {
                input_tokens: 120,
                output_tokens: 12
            }
        );
    }

    #[test]
    fn parses_the_probability_bounds() {
        for noul in ["0", "1", "0.0", "1.0"] {
            let answers = format!(r#"{{"q1": {{"type": "noul", "noul": {noul}}}}}"#);
            assert!(parse(&body(&answers)).is_ok(), "{noul}");
        }
    }

    #[test]
    fn a_probability_out_of_range_fails_to_construct() {
        for noul in ["-0.01", "1.01", "2"] {
            let answers = format!(r#"{{"q1": {{"type": "noul", "noul": {noul}}}}}"#);
            assert!(parse(&body(&answers)).is_err(), "{noul}");
        }
    }

    #[test]
    fn a_response_missing_a_field_fails_to_construct() {
        for body in [
            r#"{"answers": {"q1": {"type": "noul", "noul": 0.5}}, "usage": {"input_tokens": 1, "output_tokens": 1}}"#,
            r#"{"model": "m", "usage": {"input_tokens": 1, "output_tokens": 1}}"#,
            r#"{"model": "m", "answers": {"q1": {"type": "noul", "noul": 0.5}}}"#,
            r#"{"model": "m", "answers": {"q1": {"type": "noul", "noul": 0.5}}, "usage": {"input_tokens": 1}}"#,
            r#"{"model": "m", "answers": {"q1": {"type": "noul"}}, "usage": {"input_tokens": 1, "output_tokens": 1}}"#,
        ] {
            assert!(parse(body).is_err(), "{body}");
        }
    }

    #[test]
    fn a_response_with_an_unknown_field_fails_to_construct() {
        for body in [
            r#"{"model": "m", "answers": {"q1": {"type": "noul", "noul": 0.5}}, "usage": {"input_tokens": 1, "output_tokens": 1}, "fart": 1}"#,
            r#"{"model": "m", "answers": {"q1": {"type": "noul", "noul": 0.5, "fart": 1}}, "usage": {"input_tokens": 1, "output_tokens": 1}}"#,
            r#"{"model": "m", "answers": {"q1": {"type": "noul", "noul": 0.5}}, "usage": {"input_tokens": 1, "output_tokens": 1, "fart": 1}}"#,
            r#"{"model": "m", "answers": {"q1": {"type": "choice", "choice": "a"}}, "usage": {"input_tokens": 1, "output_tokens": 1}}"#,
        ] {
            assert!(parse(body).is_err(), "{body}");
        }
    }

    fn written(request: &SystemOneRequest) -> serde_json::Value {
        serde_json::to_value(request).unwrap()
    }

    fn noul(criteria: Option<Criteria>) -> Questions {
        Questions::try_new(IndexMap::from([(
            "q1".to_string(),
            Question::Noul {
                instructions: Instructions {
                    task: "t".into(),
                    flags: "f".into(),
                },
                criteria,
            },
        )]))
        .unwrap()
    }

    #[test]
    fn a_request_serializes_as_documented() {
        let request = SystemOneRequest {
            model: Model::try_new("m").unwrap(),
            state: "s".into(),
            questions: noul(Some(Criteria {
                when_true: "y".into(),
                when_false: "n".into(),
            })),
        };
        assert_eq!(
            written(&request),
            serde_json::json!({
                "model": "m",
                "state": "s",
                "questions": {"q1": {
                    "type": "noul",
                    "instructions": {"task": "t", "flags": "f"},
                    "criteria": {"true": "y", "false": "n"},
                }},
            })
        );
    }

    #[test]
    fn a_question_without_criteria_serializes_without_them() {
        let request = SystemOneRequest {
            model: Model::try_new("m").unwrap(),
            state: "s".into(),
            questions: noul(None),
        };
        assert_eq!(
            written(&request)["questions"]["q1"],
            serde_json::json!({"type": "noul", "instructions": {"task": "t", "flags": "f"}})
        );
    }

    #[test]
    fn no_questions_fail_to_construct() {
        assert!(Questions::try_new(IndexMap::new()).is_err());
    }

    #[test]
    fn questions_in_another_order_are_not_equal() {
        let question = |flags: &str| Question::Noul {
            instructions: Instructions {
                task: "t".into(),
                flags: flags.into(),
            },
            criteria: None,
        };
        let forward = Questions::try_new(IndexMap::from([
            ("q1".to_string(), question("a")),
            ("q2".to_string(), question("b")),
        ]))
        .unwrap();
        let backward = Questions::try_new(IndexMap::from([
            ("q2".to_string(), question("b")),
            ("q1".to_string(), question("a")),
        ]))
        .unwrap();
        assert_ne!(forward, backward);
    }

    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use redb::{ConcurrencyMode, Database, ReadableDatabase, ReadableTable, TableDefinition};

    use crate::jev::api::{
        ApiKey, BaseUrl, Client, Model, NoulAnswer, Probability, Question, Questions,
    };
    use crate::jev::ask::Instructions;
    use crate::jev::cache::{Cache, CacheFile, CacheKey};
    use crate::retry::RetryPolicy;

    const RESPONSE: &str = r#"{"model": "jev-1.14.0", "answers": {"q1": {"type": "noul", "noul": 0.25}}, "usage": {"input_tokens": 10, "output_tokens": 1}}"#;

    type Transport = Arc<dyn reqwest_middleware::Middleware>;

    fn middleware<F>(answer: F) -> F
    where
        F: for<'a> Fn(
            reqwest::Request,
            &'a mut http::Extensions,
            reqwest_middleware::Next<'a>,
        ) -> futures::future::BoxFuture<
            'a,
            reqwest_middleware::Result<reqwest::Response>,
        >,
    {
        answer
    }

    fn serve() -> (Transport, Arc<AtomicUsize>) {
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&requests);
        let transport = middleware(move |_, _, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            let response = http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(RESPONSE)
                .expect("a canned response builds");
            Box::pin(async move { Ok(reqwest::Response::from(response)) })
        });
        (Arc::new(transport), requests)
    }

    fn client(transport: &Transport, cache: Option<&Path>) -> Client {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        Client::with_transport(
            ApiKey::try_new("key").unwrap(),
            &BaseUrl::try_new("https://jev.test").unwrap(),
            Model::try_new("fartburger").unwrap(),
            cache
                .map(|dir| {
                    Cache::open(&CacheFile::try_new(dir.join("cache.redb")).unwrap()).unwrap()
                })
                .into_iter()
                .collect(),
            Arc::clone(transport),
        )
        .unwrap()
    }

    fn questions() -> Questions {
        questions_named(&["q1"])
    }

    fn questions_named(names: &[&str]) -> Questions {
        Questions::try_new(
            names
                .iter()
                .map(|name| {
                    let question = Question::Noul {
                        instructions: Instructions {
                            task: "task".into(),
                            flags: "flags".into(),
                        },
                        criteria: None,
                    };
                    (name.to_string(), question)
                })
                .collect(),
        )
        .unwrap()
    }

    fn answers() -> Vec<NoulAnswer> {
        vec![NoulAnswer {
            question: "q1".into(),
            probability: Probability::try_new(0.25).unwrap(),
        }]
    }

    async fn ask(client: &Client, state: &str) -> Vec<NoulAnswer> {
        client
            .ask(questions(), state.into())
            .await
            .unwrap()
            .iter()
            .cloned()
            .collect()
    }

    const ANSWERS: TableDefinition<&[u8], &[u8]> = TableDefinition::new("noul_probabilities");

    fn database(dir: &Path) -> Database {
        let mut builder = Database::builder();
        builder.set_concurrency_mode(ConcurrencyMode::MultiWriter);
        builder.create(dir.join("cache.redb")).unwrap()
    }

    fn entries(dir: &Path) -> Vec<(Vec<u8>, Vec<u8>)> {
        let db = database(dir);
        let read = db.begin_read().unwrap();
        let table = match read.open_table(ANSWERS) {
            Ok(table) => table,
            Err(redb::TableError::TableDoesNotExist(_)) => return Vec::new(),
            Err(e) => panic!("{e}"),
        };
        table
            .iter()
            .unwrap()
            .map(|entry| {
                let (key, value) = entry.unwrap();
                (key.value().to_vec(), value.value().to_vec())
            })
            .collect()
    }

    #[tokio::test]
    async fn a_cached_request_is_not_asked_again() {
        let (transport, requests) = serve();
        let dir = tempfile::tempdir().unwrap();
        let first = client(&transport, Some(dir.path()));
        assert_eq!(ask(&first, "state").await, answers());
        first.finish().unwrap();
        drop(first);
        let second = client(&transport, Some(dir.path()));
        assert_eq!(ask(&second, "state").await, answers());
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_cached_answer_that_does_not_decode_is_an_error() {
        let (transport, requests) = serve();
        let dir = tempfile::tempdir().unwrap();
        let first = client(&transport, Some(dir.path()));
        ask(&first, "state").await;
        first.finish().unwrap();
        drop(first);
        let (key, _) = entries(dir.path()).remove(0);
        {
            let db = database(dir.path());
            let write = db.begin_write().unwrap();
            write
                .open_table(ANSWERS)
                .unwrap()
                .insert(key.as_slice(), [0xff_u8; 3].as_slice())
                .unwrap();
            write.commit().unwrap();
        }
        let second = client(&transport, Some(dir.path()));
        let error = second.ask(questions(), "state".into()).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("does not decode"),
            "{error:#}"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn each_request_has_its_own_entry() {
        let (transport, requests) = serve();
        let dir = tempfile::tempdir().unwrap();
        let client = client(&transport, Some(dir.path()));
        ask(&client, "one").await;
        ask(&client, "two").await;
        client.finish().unwrap();
        drop(client);
        assert_eq!(entries(dir.path()).len(), 2);
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrent_requests_are_all_written() {
        let (transport, requests) = serve();
        let dir = tempfile::tempdir().unwrap();
        let client = client(&transport, Some(dir.path()));
        let states: Vec<String> = (0..20).map(|n| format!("state {n}")).collect();
        futures::future::join_all(states.iter().map(|state| ask(&client, state))).await;
        client.finish().unwrap();
        drop(client);
        assert_eq!(entries(dir.path()).len(), 20);
        assert_eq!(requests.load(Ordering::SeqCst), 20);
    }

    #[tokio::test]
    async fn no_cache_reads_and_writes_nothing() {
        let (transport, requests) = serve();
        let dir = tempfile::tempdir().unwrap();
        let cached = client(&transport, Some(dir.path()));
        ask(&cached, "state").await;
        cached.finish().unwrap();
        drop(cached);
        let uncached = client(&transport, None);
        assert_eq!(ask(&uncached, "state").await, answers());
        assert_eq!(ask(&uncached, "two").await, answers());
        uncached.finish().unwrap();
        assert_eq!(entries(dir.path()).len(), 1);
        assert_eq!(requests.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_cached_probability_out_of_range_is_an_error() {
        let (transport, requests) = serve();
        let dir = tempfile::tempdir().unwrap();
        let first = client(&transport, Some(dir.path()));
        ask(&first, "state").await;
        first.finish().unwrap();
        drop(first);
        let [(key, _)] = entries(dir.path()).try_into().unwrap();
        {
            let db = database(dir.path());
            let write = db.begin_write().unwrap();
            let two = postcard::to_stdvec(&2.0_f64).unwrap();
            write
                .open_table(ANSWERS)
                .unwrap()
                .insert(key.as_slice(), two.as_slice())
                .unwrap();
            write.commit().unwrap();
        }
        let second = client(&transport, Some(dir.path()));
        let error = second.ask(questions(), "state".into()).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("does not decode"),
            "{error:#}"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    /// A transport answering every question it is asked with 0.25; it keeps each request's
    /// questions, by name.
    fn echo() -> (Transport, Arc<std::sync::Mutex<Vec<Vec<String>>>>) {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = Arc::clone(&asked);
        let transport = middleware(move |request, _, _| {
            let body: serde_json::Value =
                serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
            let names: Vec<String> = body["questions"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect();
            let answers: serde_json::Map<String, serde_json::Value> = names
                .iter()
                .map(|name| {
                    (
                        name.clone(),
                        serde_json::json!({"type": "noul", "noul": 0.25}),
                    )
                })
                .collect();
            kept.lock().unwrap().push(names);
            let body = serde_json::json!({
                "model": "jev-1.14.0",
                "answers": answers,
                "usage": {"input_tokens": 10, "output_tokens": 1},
            })
            .to_string();
            let response = http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(body)
                .expect("a canned response builds");
            Box::pin(async move { Ok(reqwest::Response::from(response)) })
        });
        (Arc::new(transport), asked)
    }

    /// Questions named by the first of each pair, with the second as their task.
    fn tasks(questions: &[(&str, &str)]) -> Questions {
        Questions::try_new(
            questions
                .iter()
                .map(|(name, task)| {
                    let question = Question::Noul {
                        instructions: Instructions {
                            task: (*task).into(),
                            flags: "flags".into(),
                        },
                        criteria: None,
                    };
                    (name.to_string(), question)
                })
                .collect(),
        )
        .unwrap()
    }

    async fn names(client: &Client, questions: Questions) -> Vec<String> {
        client
            .ask(questions, "state".into())
            .await
            .unwrap()
            .iter()
            .map(|answer| answer.question.clone())
            .collect()
    }

    #[tokio::test]
    async fn only_the_uncached_questions_are_asked() {
        let (transport, asked) = echo();
        let dir = tempfile::tempdir().unwrap();
        let first = client(&transport, Some(dir.path()));
        names(&first, tasks(&[("b", "two")])).await;
        first.finish().unwrap();
        drop(first);
        let client = client(&transport, Some(dir.path()));
        let answered = names(
            &client,
            tasks(&[("a", "one"), ("b", "two"), ("c", "three")]),
        )
        .await;
        assert_eq!(answered, ["a", "b", "c"]);
        assert_eq!(*asked.lock().unwrap(), [vec!["b"], vec!["a", "c"]]);
    }

    #[tokio::test]
    async fn a_renamed_question_is_cached() {
        let (transport, asked) = echo();
        let dir = tempfile::tempdir().unwrap();
        let first = client(&transport, Some(dir.path()));
        names(&first, tasks(&[("a", "one")])).await;
        first.finish().unwrap();
        drop(first);
        let client = client(&transport, Some(dir.path()));
        assert_eq!(names(&client, tasks(&[("z", "one")])).await, ["z"]);
        assert_eq!(asked.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_answer_is_copied_into_the_caches_before_the_one_holding_it() {
        let (transport, asked) = echo();
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let open =
            |dir: &Path| Cache::open(&CacheFile::try_new(dir.join("cache.redb")).unwrap()).unwrap();
        let only_second = Client::with_transport(
            ApiKey::try_new("key").unwrap(),
            &BaseUrl::try_new("https://jev.test").unwrap(),
            Model::try_new("fartburger").unwrap(),
            vec![open(second.path())],
            Arc::clone(&transport),
        )
        .unwrap();
        names(&only_second, tasks(&[("a", "one")])).await;
        only_second.finish().unwrap();
        drop(only_second);
        let both = Client::with_transport(
            ApiKey::try_new("key").unwrap(),
            &BaseUrl::try_new("https://jev.test").unwrap(),
            Model::try_new("fartburger").unwrap(),
            vec![open(first.path()), open(second.path())],
            Arc::clone(&transport),
        )
        .unwrap();
        names(&both, tasks(&[("a", "one"), ("b", "two")])).await;
        both.finish().unwrap();
        drop(both);
        assert_eq!(*asked.lock().unwrap(), [vec!["a"], vec!["b"]]);
        assert_eq!(entries(first.path()).len(), 2);
        assert_eq!(entries(second.path()).len(), 2);
    }

    #[test]
    fn a_cache_key_is_the_url_model_state_and_question() {
        let url = url::Url::parse("https://jev.test/a").unwrap();
        let model = Model::try_new("m").unwrap();
        let question = |task: &str| Question::Noul {
            instructions: Instructions {
                task: task.into(),
                flags: "f".into(),
            },
            criteria: None,
        };
        let key = CacheKey::new(&url, &model, "s", &question("t"));
        assert_eq!(key, CacheKey::new(&url, &model, "s", &question("t")));
        for other in [
            CacheKey::new(
                &url::Url::parse("https://jev.test/b").unwrap(),
                &model,
                "s",
                &question("t"),
            ),
            CacheKey::new(&url, &Model::try_new("n").unwrap(), "s", &question("t")),
            CacheKey::new(&url, &model, "z", &question("t")),
            CacheKey::new(&url, &model, "s", &question("u")),
        ] {
            assert_ne!(key, other);
        }
    }

    #[test]
    fn a_cache_table_of_other_types_is_an_error_on_open() {
        let dir = tempfile::tempdir().unwrap();
        {
            let db = database(dir.path());
            let write = db.begin_write().unwrap();
            let other: TableDefinition<u64, u64> = TableDefinition::new("noul_probabilities");
            write.open_table(other).unwrap().insert(1, 2).unwrap();
            write.commit().unwrap();
        }
        let error = Cache::open(&CacheFile::try_new(dir.path().join("cache.redb")).unwrap())
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("cache.redb"), "{error:#}");
    }

    #[tokio::test]
    async fn an_entry_is_the_probability_under_the_noul_hash() {
        let (transport, _) = serve();
        let dir = tempfile::tempdir().unwrap();
        let client = client(&transport, Some(dir.path()));
        ask(&client, "state").await;
        client.finish().unwrap();
        drop(client);
        let [(key, value)] = entries(dir.path()).try_into().unwrap();
        assert_eq!(key.len(), 32);
        assert_eq!(postcard::from_bytes::<f64>(&value).unwrap(), 0.25);
        assert_eq!(value.len(), 8);
    }

    #[test]
    fn a_cache_that_cannot_open_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let error = Cache::open(&CacheFile::try_new(file.join("cache.redb")).unwrap())
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("file"), "{error:#}");
    }

    #[test]
    fn an_empty_cache_file_is_an_error() {
        assert!(CacheFile::try_new("").is_err());
    }

    #[tokio::test]
    async fn a_response_without_an_answer_to_a_question_is_an_error_and_not_cached() {
        let (transport, _) = serve();
        let dir = tempfile::tempdir().unwrap();
        let client = client(&transport, Some(dir.path()));
        let error = client
            .ask(questions_named(&["q1", "q2"]), "state".into())
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("\"q2\" has no answer"),
            "{error:#}"
        );
        client.finish().unwrap();
        drop(client);
        assert!(entries(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn a_response_answering_no_question_is_an_error_and_not_cached() {
        let (transport, _) = serve();
        let dir = tempfile::tempdir().unwrap();
        let client = client(&transport, Some(dir.path()));
        let error = client
            .ask(questions_named(&["q2"]), "state".into())
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("\"q1\" is not a question that was asked"),
            "{error:#}"
        );
        client.finish().unwrap();
        drop(client);
        assert!(entries(dir.path()).is_empty());
    }

    /// A transport answering each request with the next of `responses`, each a status, a
    /// retry-after header or none, and a body; it counts the requests.
    fn scripted(
        responses: Vec<(u16, Option<&'static str>, &'static str)>,
    ) -> (Transport, Arc<AtomicUsize>) {
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&requests);
        let transport = middleware(move |_, _, _| {
            let n = counted.fetch_add(1, Ordering::SeqCst);
            let (status, retry_after, body) = responses[n.min(responses.len() - 1)];
            let mut response = http::Response::builder()
                .status(status)
                .header("content-type", "application/json");
            if let Some(seconds) = retry_after {
                response = response.header("retry-after", seconds);
            }
            let response = response.body(body).expect("a canned response builds");
            Box::pin(async move { Ok(reqwest::Response::from(response)) })
        });
        (Arc::new(transport), requests)
    }

    const RATE_LIMITED: &str = r#"{"detail":{"error_type":"api_usage_error","message":"Rate limit exceeded. Please retry shortly."}}"#;

    #[tokio::test(start_paused = true)]
    async fn a_rate_limited_request_is_sent_again_after_the_wait_it_asks() {
        let (transport, requests) = scripted(vec![
            (429, Some("3"), RATE_LIMITED),
            (429, None, RATE_LIMITED),
            (200, None, RESPONSE),
        ]);
        let client = client(&transport, None);
        let started = tokio::time::Instant::now();
        assert_eq!(ask(&client, "state").await, answers());
        assert_eq!(requests.load(Ordering::SeqCst), 3);
        // 3s asked, then the second retry's backoff: 4s, less at most a quarter.
        let waited = started.elapsed();
        assert!(waited >= Duration::from_secs(6), "{waited:?}");
        assert!(waited <= Duration::from_secs(7), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_rate_limit_on_one_request_holds_the_others_then_spaces_them_out() {
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&sent);
        let origin = tokio::time::Instant::now();
        let transport: Transport = Arc::new(middleware(move |_, _, _| {
            let mut sent = recorded.lock().unwrap();
            let status = if sent.is_empty() { 429 } else { 200 };
            sent.push(origin.elapsed());
            let mut response = http::Response::builder()
                .status(status)
                .header("content-type", "application/json");
            if status == 429 {
                response = response.header("retry-after", "3");
            }
            let body = if status == 429 {
                RATE_LIMITED
            } else {
                RESPONSE
            };
            let response = response.body(body).expect("a canned response builds");
            Box::pin(async move { Ok(reqwest::Response::from(response)) })
        }));
        let client = client(&transport, None);
        let later = |seconds| {
            let client = client.clone();
            async move {
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                ask(&client, "state").await
            }
        };
        let (first, second, third) = tokio::join!(later(0), later(1), later(2));
        assert_eq!([first, second, third], [answers(), answers(), answers()]);
        // The first is refused and asked to wait 3s; the others, started meanwhile, wait with
        // it, then all three start 100ms apart.
        let ms = Duration::from_millis;
        assert_eq!(*sent.lock().unwrap(), [ms(0), ms(3000), ms(3100), ms(3200)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_rate_limited_request_that_gives_up_still_holds_the_others() {
        let (transport, requests) = scripted(vec![
            (429, Some("120"), RATE_LIMITED),
            (200, None, RESPONSE),
        ]);
        let client = client(&transport, None);
        let started = tokio::time::Instant::now();
        // Asked to wait past the most the policy waits, the first request gives up.
        assert!(client.ask(questions(), "first".into()).await.is_err());
        assert_eq!(ask(&client, "second").await, answers());
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        // The second is held for the most the policy waits, not sent into the rate limit.
        assert_eq!(started.elapsed(), Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_still_rate_limited_after_every_retry_fails() {
        let (transport, requests) = scripted(vec![(429, None, RATE_LIMITED)]);
        let client = client(&transport, None).with_retry(RetryPolicy {
            max_retries: 2,
            ..RetryPolicy::default()
        });
        let error = client.ask(questions(), "state".into()).await.unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains("429 Too Many Requests"), "{error}");
        assert!(error.contains("giving up"), "{error}");
        assert_eq!(requests.load(Ordering::SeqCst), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_too_long_for_jev_is_not_sent_again() {
        let (transport, requests) = scripted(vec![(
            400,
            None,
            r#"{"detail":{"error_type":"max_tokens_exceeded"}}"#,
        )]);
        let client = client(&transport, None);
        let error = client.ask(questions(), "state".into()).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("max_tokens_exceeded"),
            "{error:#}"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }
}
