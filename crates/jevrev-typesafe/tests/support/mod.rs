//! Test support: a scripted jev stand-in on a local socket that records when each request
//! arrives and what it carries, and helpers to build clients and requests.
#![allow(dead_code)]

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jevrev_typesafe::{
    ApiKey, Assets, Client, Concurrency, ContextLength, Endpoint, Entry, JevError, Model,
    NoulQuestion, Question, QuestionName, Questions, Request, RequestTimeout, Response, State,
    Text, UserAgent,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// Longer than any test runs, so no request times out.
const LONG_TIMEOUT: Duration = Duration::from_secs(36_000);

/// The user agent every test client sends.
pub const USER_AGENT: &str = "tests/1.2.3-dev+abc1234";

/// How the stand-in answers one request.
#[derive(Clone)]
pub struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Option<String>,
    delay: Duration,
}

impl Reply {
    /// 200 with a Noul answer for every question asked.
    pub fn answer() -> Reply {
        Reply {
            status: 200,
            headers: Vec::new(),
            body: None,
            delay: Duration::ZERO,
        }
    }

    /// This status with a short JSON detail.
    pub fn status(status: u16) -> Reply {
        Reply {
            status,
            body: Some(r#"{"detail":"refused"}"#.to_owned()),
            ..Reply::answer()
        }
    }

    /// Adds a response header.
    pub fn header(mut self, name: &str, value: &str) -> Reply {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    /// Replaces the body.
    pub fn body(mut self, body: &str) -> Reply {
        self.body = Some(body.to_owned());
        self
    }

    /// Answers only after this delay.
    pub fn after(mut self, delay: Duration) -> Reply {
        self.delay = delay;
        self
    }

    fn render(&self, request: &[u8]) -> Vec<u8> {
        let body = match &self.body {
            Some(body) => body.clone(),
            None => answers_for(request),
        };
        let mut head = format!(
            "HTTP/1.1 {} Reply\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
            self.status,
            body.len()
        );
        for (name, value) in &self.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(body.as_bytes());
        bytes
    }
}

fn answers_for(request: &[u8]) -> String {
    let parsed: serde_json::Value =
        serde_json::from_slice(request).expect("the request body is JSON");
    let mut answers = serde_json::Map::new();
    if let Some(questions) = parsed
        .get("questions")
        .and_then(|questions| questions.as_object())
    {
        for name in questions.keys() {
            answers.insert(
                name.clone(),
                serde_json::json!({"type": "noul", "noul": 0.5}),
            );
        }
    }
    serde_json::json!({
        "model": "jev-1.14.0",
        "answers": answers,
        "usage": {"input_tokens": request.len() as u64 / 4, "output_tokens": 1}
    })
    .to_string()
}

/// One request as the stand-in received it.
struct Arrival {
    at: Duration,
    head: String,
    body: Vec<u8>,
}

pub struct Server {
    endpoint: Endpoint,
    arrivals: Arc<Mutex<Vec<Arrival>>>,
}

impl Server {
    /// Starts the stand-in; script maps the arrival number (from zero) to the reply.
    pub async fn start<F>(script: F) -> Server
    where
        F: Fn(usize) -> Reply + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let arrivals = Arc::new(Mutex::new(Vec::new()));
        let started = Instant::now();
        let script = Arc::new(script);
        let recorded = Arc::clone(&arrivals);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let script = Arc::clone(&script);
                let recorded = Arc::clone(&recorded);
                tokio::spawn(async move {
                    serve(stream, started, recorded, script).await;
                });
            }
        });
        let endpoint =
            Endpoint::parse(&format!("http://{address}/v1/systemone")).expect("endpoint");
        Server { endpoint, arrivals }
    }

    pub fn endpoint(&self) -> Endpoint {
        self.endpoint.clone()
    }

    /// When each request arrived, from the stand-in's start, in arrival order.
    pub fn arrival_times(&self) -> Vec<Duration> {
        self.arrivals
            .lock()
            .unwrap()
            .iter()
            .map(|arrival| arrival.at)
            .collect()
    }

    /// Each request's request line and headers, in arrival order.
    pub fn arrival_heads(&self) -> Vec<String> {
        self.arrivals
            .lock()
            .unwrap()
            .iter()
            .map(|arrival| arrival.head.clone())
            .collect()
    }

    /// Each request's body, in arrival order.
    pub fn arrival_bodies(&self) -> Vec<Vec<u8>> {
        self.arrivals
            .lock()
            .unwrap()
            .iter()
            .map(|arrival| arrival.body.clone())
            .collect()
    }
}

async fn serve<F>(
    mut stream: TcpStream,
    started: Instant,
    recorded: Arc<Mutex<Vec<Arrival>>>,
    script: Arc<F>,
) where
    F: Fn(usize) -> Reply + Send + Sync + 'static,
{
    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let head_end = loop {
        if let Some(position) = find(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let length = content_length(&head);
    while buffer.len() < head_end + length {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    }
    let body = buffer[head_end..head_end + length].to_vec();
    let index = {
        let mut arrivals = recorded.lock().unwrap();
        arrivals.push(Arrival {
            at: started.elapsed(),
            head: head.clone(),
            body: body.clone(),
        });
        arrivals.len() - 1
    };
    let reply = (*script)(index);
    if !reply.delay.is_zero() {
        tokio::time::sleep(reply.delay).await;
    }
    let _ = stream.write_all(&reply.render(&body)).await;
    let _ = stream.shutdown().await;
}

fn content_length(head: &str) -> usize {
    head.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse().ok()
            } else {
                None
            }
        })
        .unwrap_or(0)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// A client of the stand-in with this concurrency.
pub fn client(server: &Server, concurrency: usize) -> Arc<Client> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    Arc::new(
        Client::new(
            ApiKey::new("test-key").expect("key"),
            &UserAgent::new(USER_AGENT).expect("user agent"),
            server.endpoint(),
            Concurrency::new(NonZeroUsize::new(concurrency).expect("concurrency")),
            RequestTimeout::new(LONG_TIMEOUT).expect("timeout"),
        )
        .expect("client"),
    )
}

/// A request with a text state and one Noul per instruction, named q0, q1, ...
pub fn request(state: &str, instructions: &[&str]) -> Request {
    let questions = instructions
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let noul = NoulQuestion::new(Entry::Text(Text::new(text)), None).expect("noul");
            (
                QuestionName::new(&format!("q{index}")),
                Question::Noul(noul),
            )
        })
        .collect();
    Request::new(
        Model::new("jev-latest").expect("model"),
        State::new(Entry::Text(Text::new(state))),
        Questions::new(questions).expect("questions"),
        Assets::new(Vec::new()).expect("assets"),
        ContextLength::Default,
    )
    .expect("request")
}

/// Asks in a task of its own.
pub fn ask(client: &Arc<Client>, request: Request) -> JoinHandle<Result<Response, JevError>> {
    let client = Arc::clone(client);
    tokio::spawn(async move { client.ask(&request).await })
}
