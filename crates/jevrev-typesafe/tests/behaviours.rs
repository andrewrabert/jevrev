mod support;

use std::time::Duration;

use jevrev_typesafe::{JevError, Request, UserAgent};
use support::{Reply, Server, ask, client, request};

fn small() -> Request {
    request("A short message.", &["Is this short?"])
}

#[tokio::test]
async fn a_call_beyond_concurrency_sends_its_request_once_an_in_flight_request_finishes() {
    let server = Server::start(|_| Reply::answer().after(Duration::from_millis(100))).await;
    let client = client(&server, 2);
    let calls = [
        ask(&client, small()),
        ask(&client, small()),
        ask(&client, small()),
    ];
    for call in calls {
        call.await.expect("task").expect("answer");
    }
    let times = server.arrival_times();
    assert_eq!(times.len(), 3);
    assert!(times[2] >= Duration::from_millis(100), "{times:?}");
}

#[tokio::test]
async fn a_rate_limited_answer_with_a_retry_after_delays_the_next_request_by_it() {
    let server = Server::start(|index| {
        if index == 0 {
            Reply::status(429).header("retry-after-ms", "50")
        } else {
            Reply::answer()
        }
    })
    .await;
    let client = client(&server, 1);
    ask(&client, small()).await.expect("task").expect("answer");
    let times = server.arrival_times();
    assert_eq!(times.len(), 2);
    assert!(
        times[1] >= times[0] + Duration::from_millis(50),
        "{times:?}"
    );
}

#[tokio::test]
async fn an_overloaded_answer_without_a_retry_after_delays_the_next_request_by_the_default() {
    let server = Server::start(|index| {
        if index == 0 {
            Reply::status(529)
        } else {
            Reply::answer()
        }
    })
    .await;
    let client = client(&server, 1);
    ask(&client, small()).await.expect("task").expect("answer");
    let times = server.arrival_times();
    assert_eq!(times.len(), 2);
    assert!(times[1] >= times[0] + Duration::from_secs(2), "{times:?}");
}

#[tokio::test]
async fn a_rate_limited_request_is_sent_again_while_retries_remain() {
    let server = Server::start(|index| {
        if index < 4 {
            Reply::status(429).header("retry-after-ms", "10")
        } else {
            Reply::answer()
        }
    })
    .await;
    let client = client(&server, 1);
    ask(&client, small()).await.expect("task").expect("answer");
    let bodies = server.arrival_bodies();
    assert_eq!(bodies.len(), 5);
    assert!(bodies.iter().all(|body| *body == bodies[0]));
}

#[tokio::test]
async fn rate_limited_answers_beyond_the_maximum_retries_return_rate_limited() {
    let server = Server::start(|_| Reply::status(429).header("retry-after-ms", "10")).await;
    let client = client(&server, 1);
    let error = ask(&client, small())
        .await
        .expect("task")
        .expect_err("rate-limit error");
    assert_eq!(error, JevError::RateLimited);
    assert_eq!(server.arrival_times().len(), 5);
}

#[tokio::test]
async fn a_too_long_answer_is_sent_once_and_returns_a_too_long_error() {
    let server = Server::start(|_| {
        Reply::status(400).body(r#"{"detail":{"error_type":"max_tokens_exceeded"}}"#)
    })
    .await;
    let client = client(&server, 1);
    let error = ask(&client, small())
        .await
        .expect("task")
        .expect_err("too-long error");
    assert!(
        matches!(error, JevError::TooLongAnswered { .. }),
        "{error:?}"
    );
    assert_eq!(server.arrival_times().len(), 1);
}

#[tokio::test]
async fn a_request_names_the_callers_user_agent_and_accepts_json() {
    let server = Server::start(|_| Reply::answer()).await;
    let client = client(&server, 1);
    ask(&client, small()).await.unwrap().unwrap();
    let [head] = server.arrival_heads().try_into().unwrap();
    let head = head.to_ascii_lowercase();
    let agent = format!(
        "user-agent: {}\r\n",
        support::USER_AGENT.to_ascii_lowercase()
    );
    assert!(head.contains(&agent), "{head}");
    assert!(head.contains("accept: application/json\r\n"), "{head}");
}

#[test]
fn a_user_agent_is_visible_ascii_and_spaces_and_not_blank() {
    for agent in ["app/1.0", "app/1.0-dev+abc1234-dirty lib/2"] {
        assert_eq!(UserAgent::new(agent).unwrap().as_str(), agent);
    }
    for agent in ["", "   ", "app\n/1", "äpp/1"] {
        assert_eq!(
            UserAgent::new(agent),
            Err(JevError::InvalidUserAgent),
            "{agent:?}"
        );
    }
}
