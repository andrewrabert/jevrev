use anyhow::{anyhow, bail};
use std::ffi::OsStr;
use std::sync::Arc;
use std::time::Duration;

use indexmap::IndexMap;
use jevrev_typesafe::{
    Assets, ContextLength, Endpoint, Entry, NoulCriteria, NoulQuestion, QuestionName,
    RequestTimeout, State, Structure, Text,
};

use crate::Error;
use crate::decision::ask::{Criteria, Instructions};
use crate::decision::cache::{Cache, CacheKey};
use crate::scan::Concurrency;

/// The most characters of a jev error that are shown.
const MAX_ERROR_LENGTH: usize = 300;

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

impl std::fmt::Display for BaseUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.as_str().trim_end_matches('/'))
    }
}

/// How long one request to jev may take, or no limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeout(Option<Duration>);

impl Default for Timeout {
    fn default() -> Timeout {
        Timeout(Some(Duration::from_secs(90)))
    }
}

/// A timeout reads as --timeout takes it: its seconds, or inf.
impl std::fmt::Display for Timeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(limit) => limit.as_secs_f64().fmt(f),
            None => f.write_str("inf"),
        }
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

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NoulAnswer {
    pub question: String,
    pub probability: Probability,
}

/// Asks jev through the `jevrev-typesafe` client, which sizes, paces and retries each request,
/// and keeps every answer in the caches.
#[derive(Clone)]
pub struct Client {
    /// Shared by this client's clones, so a rate limit on one request slows every request.
    jev: Arc<jevrev_typesafe::Client>,
    url: url::Url,
    model: Model,
    caches: Vec<Cache>,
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

impl Timeout {
    /// The timeout as jev's client takes it; no limit is the longest time there is.
    fn request(self) -> Result<RequestTimeout, Error> {
        Ok(RequestTimeout::new(self.0.unwrap_or(Duration::MAX))?)
    }
}

impl Question {
    /// The question as jev's client takes it.
    fn typed(&self) -> Result<jevrev_typesafe::Question, Error> {
        let Question::Noul {
            instructions,
            criteria,
        } = self;
        let instructions = serde_json::to_string(instructions).expect("instructions serialize");
        let criteria = criteria.as_ref().map(|criteria| {
            NoulCriteria::new(
                Entry::Text(Text::new(&criteria.when_true)),
                Entry::Text(Text::new(&criteria.when_false)),
            )
        });
        Ok(jevrev_typesafe::Question::Noul(NoulQuestion::new(
            Entry::Structure(Structure::parse(&instructions)?),
            criteria,
        )?))
    }
}

impl Client {
    /// A client sending at most `concurrency` requests at once, each within `timeout`.
    pub fn new(
        api_key: &ApiKey,
        base_url: &BaseUrl,
        model: Model,
        timeout: Timeout,
        concurrency: Concurrency,
        caches: Vec<Cache>,
    ) -> Result<Client, Error> {
        let url = base_url.systemone();
        let jev = jevrev_typesafe::Client::new(
            jevrev_typesafe::ApiKey::new(&api_key.0)?,
            &jevrev_typesafe::UserAgent::new(crate::USER_AGENT)?,
            Endpoint::parse(url.as_str()).map_err(|e| anyhow!("{url}: {e}"))?,
            jevrev_typesafe::Concurrency::new(concurrency.non_zero()),
            timeout.request()?,
        )?;
        Ok(Client {
            jev: Arc::new(jev),
            url,
            model,
            caches,
        })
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
        let missed: Vec<(&String, &Question)> = questions
            .0
            .iter()
            .zip(&found)
            .filter(|(_, probability)| probability.is_none())
            .map(|(question, _)| question)
            .collect();
        if !missed.is_empty() {
            let answers = self.ask_jev(&missed, &state).await?;
            let unanswered = keys
                .iter()
                .zip(found.iter_mut())
                .filter(|(_, probability)| probability.is_none());
            for ((key, slot), probability) in unanswered.zip(answers) {
                for cache in &self.caches {
                    cache.put(*key, probability)?;
                }
                *slot = Some(probability);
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

    /// jev's answer to each of `questions` about `state`, in their order.
    async fn ask_jev(
        &self,
        questions: &[(&String, &Question)],
        state: &str,
    ) -> Result<Vec<Probability>, Error> {
        let typed = questions
            .iter()
            .map(|(name, question)| Ok((QuestionName::new(name), question.typed()?)))
            .collect::<Result<_, Error>>()?;
        let request = jevrev_typesafe::Request::new(
            jevrev_typesafe::Model::new(self.model.as_str())?,
            State::new(Entry::Text(Text::new(state))),
            jevrev_typesafe::Questions::new(typed)?,
            Assets::new(Vec::new())?,
            ContextLength::Default,
        )?;
        let endpoint = format!("POST {}", self.url);
        let response = self.jev.ask(&request).await.map_err(|e| {
            let shown: String = e.to_string().chars().take(MAX_ERROR_LENGTH).collect();
            anyhow!("{endpoint}: {shown}")
        })?;
        // The response holds one answer to each question asked, in the order asked.
        response
            .answers()
            .iter()
            .map(|(name, answer)| match answer {
                jevrev_typesafe::Answer::Noul(noul) => Probability::try_new(noul.value())
                    .map_err(|e| anyhow!("{endpoint}: answers: {name}: {e}")),
                _ => bail!("{endpoint}: answers: {name} is not a noul"),
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NoulAnswers(Vec<NoulAnswer>);

impl NoulAnswers {
    pub fn iter(&self) -> impl Iterator<Item = &NoulAnswer> {
        self.0.iter()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use indexmap::IndexMap;
    use redb::{ConcurrencyMode, Database, ReadableDatabase, ReadableTable, TableDefinition};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::decision::api::{
        ApiKey, BaseUrl, Client, Model, NoulAnswer, Probability, Question, Questions, Timeout,
    };
    use crate::decision::ask::{Criteria, Instructions};
    use crate::decision::cache::{Cache, CacheFile, CacheKey};
    use crate::scan::Concurrency;

    const RESPONSE: &str = r#"{"model": "jev-1.14.0", "answers": {"q1": {"type": "noul", "noul": 0.25}}, "usage": {"input_tokens": 10, "output_tokens": 1}}"#;

    /// A stand-in for jev on a local socket: it answers each request with the status and body
    /// `answer` gives for the request's body.
    async fn stand_in<F>(answer: F) -> BaseUrl
    where
        F: Fn(&serde_json::Value) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(reply(stream, Arc::clone(&answer)));
            }
        });
        BaseUrl::try_new(format!("http://{address}")).unwrap()
    }

    /// Reads one request from `stream` and writes the stand-in's answer to it.
    async fn reply<F>(mut stream: tokio::net::TcpStream, answer: Arc<F>)
    where
        F: Fn(&serde_json::Value) -> (u16, String) + Send + Sync + 'static,
    {
        let mut received = Vec::new();
        let mut chunk = vec![0_u8; 64 * 1024];
        let request = loop {
            let Ok(read @ 1..) = stream.read(&mut chunk).await else {
                return;
            };
            received.extend_from_slice(&chunk[..read]);
            let Some(head) = received.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let length = String::from_utf8_lossy(&received[..head])
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if let Some(body) = received.get(head + 4..head + 4 + length) {
                break serde_json::from_slice(body).unwrap();
            }
        };
        let (status, body) = (*answer)(&request);
        let response = format!(
            "HTTP/1.1 {status} Reply\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
    }

    /// A stand-in answering every request with `RESPONSE`; it counts the requests.
    async fn serve() -> (BaseUrl, Arc<AtomicUsize>) {
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&requests);
        let jev = stand_in(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            (200, RESPONSE.to_string())
        })
        .await;
        (jev, requests)
    }

    fn client(jev: &BaseUrl, cache: Option<&Path>) -> Client {
        let caches = cache
            .map(|dir| Cache::open(&CacheFile::try_new(dir.join("cache.redb")).unwrap()).unwrap())
            .into_iter()
            .collect();
        client_over(jev, caches)
    }

    fn client_over(jev: &BaseUrl, caches: Vec<Cache>) -> Client {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        Client::new(
            &ApiKey::try_new("key").unwrap(),
            jev,
            Model::try_new("fartburger").unwrap(),
            Timeout::default(),
            Concurrency::default(),
            caches,
        )
        .unwrap()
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

    #[tokio::test]
    async fn a_request_is_sent_as_documented() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&sent);
        let jev = stand_in(move |request| {
            kept.lock().unwrap().push(request.clone());
            (200, RESPONSE.to_string())
        })
        .await;
        let client = client(&jev, None);
        let criteria = Criteria {
            when_true: "y".into(),
            when_false: "n".into(),
        };
        client.ask(noul(Some(criteria)), "s".into()).await.unwrap();
        client.ask(noul(None), "s".into()).await.unwrap();
        assert_eq!(
            *sent.lock().unwrap(),
            [
                serde_json::json!({
                    "model": "fartburger",
                    "state": "s",
                    "questions": {"q1": {
                        "type": "noul",
                        "instructions": {"task": "t", "flags": "f"},
                        "criteria": {"true": "y", "false": "n"},
                    }},
                }),
                serde_json::json!({
                    "model": "fartburger",
                    "state": "s",
                    "questions": {"q1": {
                        "type": "noul",
                        "instructions": {"task": "t", "flags": "f"},
                    }},
                }),
            ]
        );
    }

    #[test]
    fn a_probability_out_of_range_fails_to_construct() {
        for probability in [-0.01, 1.01, 2.0, f64::NAN] {
            assert!(Probability::try_new(probability).is_err(), "{probability}");
        }
    }

    #[test]
    fn a_timeout_is_a_positive_number_of_seconds_or_inf() {
        for timeout in ["1.5", "90", "inf"] {
            assert!(
                Timeout::try_new(timeout).unwrap().request().is_ok(),
                "{timeout}"
            );
        }
        for timeout in ["0", "-1", "soon"] {
            assert!(Timeout::try_new(timeout).is_err(), "{timeout}");
        }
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
        let (jev, requests) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let first = client(&jev, Some(dir.path()));
        assert_eq!(ask(&first, "state").await, answers());
        first.finish().unwrap();
        drop(first);
        let second = client(&jev, Some(dir.path()));
        assert_eq!(ask(&second, "state").await, answers());
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_cached_answer_that_does_not_decode_is_an_error() {
        let (jev, requests) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let first = client(&jev, Some(dir.path()));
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
        let second = client(&jev, Some(dir.path()));
        let error = second.ask(questions(), "state".into()).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("does not decode"),
            "{error:#}"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn each_request_has_its_own_entry() {
        let (jev, requests) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let client = client(&jev, Some(dir.path()));
        ask(&client, "one").await;
        ask(&client, "two").await;
        client.finish().unwrap();
        drop(client);
        assert_eq!(entries(dir.path()).len(), 2);
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrent_requests_are_all_written() {
        let (jev, requests) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let client = client(&jev, Some(dir.path()));
        let states: Vec<String> = (0..20).map(|n| format!("state {n}")).collect();
        futures::future::join_all(states.iter().map(|state| ask(&client, state))).await;
        client.finish().unwrap();
        drop(client);
        assert_eq!(entries(dir.path()).len(), 20);
        assert_eq!(requests.load(Ordering::SeqCst), 20);
    }

    #[tokio::test]
    async fn no_cache_reads_and_writes_nothing() {
        let (jev, requests) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let cached = client(&jev, Some(dir.path()));
        ask(&cached, "state").await;
        cached.finish().unwrap();
        drop(cached);
        let uncached = client(&jev, None);
        assert_eq!(ask(&uncached, "state").await, answers());
        assert_eq!(ask(&uncached, "two").await, answers());
        uncached.finish().unwrap();
        assert_eq!(entries(dir.path()).len(), 1);
        assert_eq!(requests.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_cached_probability_out_of_range_is_an_error() {
        let (jev, requests) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let first = client(&jev, Some(dir.path()));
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
        let second = client(&jev, Some(dir.path()));
        let error = second.ask(questions(), "state".into()).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("does not decode"),
            "{error:#}"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }

    /// A stand-in answering every question it is asked with 0.25; it keeps each request's
    /// questions, by name.
    async fn echo() -> (BaseUrl, Arc<Mutex<Vec<Vec<String>>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&asked);
        let jev = stand_in(move |request| {
            let names: Vec<String> = request["questions"]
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
            });
            (200, body.to_string())
        })
        .await;
        (jev, asked)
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
        let (jev, asked) = echo().await;
        let dir = tempfile::tempdir().unwrap();
        let first = client(&jev, Some(dir.path()));
        names(&first, tasks(&[("b", "two")])).await;
        first.finish().unwrap();
        drop(first);
        let client = client(&jev, Some(dir.path()));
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
        let (jev, asked) = echo().await;
        let dir = tempfile::tempdir().unwrap();
        let first = client(&jev, Some(dir.path()));
        names(&first, tasks(&[("a", "one")])).await;
        first.finish().unwrap();
        drop(first);
        let client = client(&jev, Some(dir.path()));
        assert_eq!(names(&client, tasks(&[("z", "one")])).await, ["z"]);
        assert_eq!(asked.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_answer_is_copied_into_the_caches_before_the_one_holding_it() {
        let (jev, asked) = echo().await;
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let open =
            |dir: &Path| Cache::open(&CacheFile::try_new(dir.join("cache.redb")).unwrap()).unwrap();
        let only_second = client_over(&jev, vec![open(second.path())]);
        names(&only_second, tasks(&[("a", "one")])).await;
        only_second.finish().unwrap();
        drop(only_second);
        let both = client_over(&jev, vec![open(first.path()), open(second.path())]);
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
        let (jev, _) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let client = client(&jev, Some(dir.path()));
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
        let (jev, _) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let client = client(&jev, Some(dir.path()));
        let error = client
            .ask(questions_named(&["q1", "q2"]), "state".into())
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("jev did not answer q2"),
            "{error:#}"
        );
        client.finish().unwrap();
        drop(client);
        assert_eq!(
            entries(dir.path()),
            [] as [(std::vec::Vec<u8>, std::vec::Vec<u8>); 0]
        );
    }

    #[tokio::test]
    async fn a_response_answering_no_question_is_an_error_and_not_cached() {
        let (jev, _) = serve().await;
        let dir = tempfile::tempdir().unwrap();
        let client = client(&jev, Some(dir.path()));
        let error = client
            .ask(questions_named(&["q2"]), "state".into())
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("jev answered q1, which was not asked"),
            "{error:#}"
        );
        client.finish().unwrap();
        drop(client);
        assert_eq!(
            entries(dir.path()),
            [] as [(std::vec::Vec<u8>, std::vec::Vec<u8>); 0]
        );
    }

    #[tokio::test]
    async fn a_request_too_long_for_jev_is_not_sent_again() {
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&requests);
        let jev = stand_in(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"detail":{"error_type":"max_tokens_exceeded"}}"#;
            (400, body.to_string())
        })
        .await;
        let client = client(&jev, None);
        let error = client.ask(questions(), "state".into()).await.unwrap_err();
        assert!(
            format!("{error:#}").contains("max_tokens_exceeded"),
            "{error:#}"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }
}
