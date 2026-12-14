mod support;

use std::sync::Mutex;

use jevrev_typesafe::{Context, JevError, Tokens};
use support::{Reply, Server, ask, client, request};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;

impl std::io::Write for Capture {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        LINES
            .lock()
            .unwrap()
            .push(String::from_utf8_lossy(line).into_owned());
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_logs() {
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(|| Capture)
        .finish();
    let _ = tracing::subscriber::set_global_default(subscriber);
}

fn warned(fragments: &[&str]) -> bool {
    LINES.lock().unwrap().iter().any(|line| {
        line.contains("WARN") && fragments.iter().all(|fragment| line.contains(fragment))
    })
}

#[tokio::test]
async fn a_longest_question_at_the_warning_share_of_the_per_question_limit_logs_a_warning_and_sends()
 {
    capture_logs();
    let server = Server::start(|_| Reply::answer()).await;
    let client = client(&server, 1);
    let state = "word ".repeat(29_711);
    ask(&client, request(&state, &["x"]))
        .await
        .expect("task")
        .expect("answer");
    assert!(
        warned(&["30000", "32000", "per-question"]),
        "{:?}",
        LINES.lock().unwrap()
    );
    assert_eq!(server.arrival_times().len(), 1);
}

#[tokio::test]
async fn all_questions_at_the_warning_share_of_the_per_request_limit_log_a_warning_and_send() {
    capture_logs();
    let server = Server::start(|_| {
        Reply::answer().body(
            r#"{"model":"jev-1.14.0","answers":{"q0":{"type":"noul","noul":0.5},"q1":{"type":"noul","noul":0.5},"q2":{"type":"noul","noul":0.5}},"usage":{"input_tokens":1,"output_tokens":1}}"#,
        )
    })
    .await;
    let client = client(&server, 1);
    let instructions = "word ".repeat(19_900);
    let asked = [
        instructions.as_str(),
        instructions.as_str(),
        instructions.as_str(),
    ];
    ask(&client, request("s", &asked))
        .await
        .expect("task")
        .expect("answer");
    assert!(
        warned(&["60025", "64000", "per-request"]),
        "{:?}",
        LINES.lock().unwrap()
    );
    assert_eq!(server.arrival_times().len(), 1);
}

#[tokio::test]
async fn a_longest_question_at_the_too_long_share_of_the_per_question_limit_returns_too_long_without_sending()
 {
    let server = Server::start(|_| Reply::answer()).await;
    let client = client(&server, 1);
    let state = "word ".repeat(39_711);
    let error = ask(&client, request(&state, &["x"]))
        .await
        .expect("task")
        .expect_err("too long");
    assert_eq!(
        error,
        JevError::TooLongEstimated {
            context: Context::PerQuestion,
            estimate: Tokens::new(40_000),
            limit: Tokens::new(32_000),
        }
    );
    assert_eq!(server.arrival_times(), [] as [std::time::Duration; 0]);
}

#[tokio::test]
async fn all_questions_at_the_too_long_share_of_the_per_request_limit_return_too_long_without_sending()
 {
    let server = Server::start(|_| Reply::answer()).await;
    let client = client(&server, 1);
    let instructions = "word ".repeat(25_500);
    let asked = [
        instructions.as_str(),
        instructions.as_str(),
        instructions.as_str(),
    ];
    let error = ask(&client, request("s", &asked))
        .await
        .expect("task")
        .expect_err("too long");
    assert_eq!(
        error,
        JevError::TooLongEstimated {
            context: Context::PerRequest,
            estimate: Tokens::new(76_825),
            limit: Tokens::new(64_000),
        }
    );
    assert_eq!(server.arrival_times(), [] as [std::time::Duration; 0]);
}
