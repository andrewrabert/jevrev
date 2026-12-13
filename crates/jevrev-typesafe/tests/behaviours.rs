mod support;

use std::time::Duration;

use jevrev_typesafe::{Attempts, JevError, Refusal, Request, UserAgent, Wait};
use support::{Reply, Server, ask, client, request};

fn small() -> Request {
    request("A short message.", &["Is this short?"])
}

// Behaviour 1
#[tokio::test(start_paused = true)]
async fn a_call_beyond_concurrency_sends_its_request_once_an_in_flight_request_finishes() {
    let server = Server::start(|_| Reply::answer().after(Duration::from_millis(1_000))).await;
    let client = client(&server, 2);
    let calls = [
        ask(&client, small()),
        ask(&client, small()),
        ask(&client, small()),
    ];
    for call in calls {
        call.await.expect("task").expect("answer");
    }
    assert_eq!(
        server.arrival_times(),
        vec![
            Duration::from_millis(0),
            Duration::from_millis(0),
            Duration::from_millis(1_000)
        ]
    );
}

// Behaviour 2
#[tokio::test(start_paused = true)]
async fn a_refusal_asking_an_honoured_wait_delays_the_next_request_by_that_wait() {
    let server = Server::start(|index| {
        if index == 0 {
            Reply::status(429).header("retry-after-ms", "1500")
        } else {
            Reply::answer()
        }
    })
    .await;
    let client = client(&server, 1);
    ask(&client, small()).await.expect("task").expect("answer");
    assert_eq!(
        server.arrival_times(),
        vec![Duration::from_millis(0), Duration::from_millis(1_500)]
    );
}

// Behaviour 3
#[tokio::test(start_paused = true)]
async fn a_refusal_without_a_wait_delays_the_next_request_by_the_retry_backoff() {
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
    assert!(
        times[1] >= Duration::from_millis(1_500) && times[1] <= Duration::from_millis(2_000),
        "the retry arrived at {:?}, outside 2 s less at most 25%",
        times[1]
    );
}

// Behaviour 4
#[tokio::test(start_paused = true)]
async fn after_a_refusal_requests_resume_one_at_a_time_a_resume_gap_apart() {
    let server = Server::start(|index| {
        if index == 0 {
            Reply::status(429).header("retry-after-ms", "500")
        } else {
            Reply::answer().after(Duration::from_millis(10_000))
        }
    })
    .await;
    let client = client(&server, 4);
    let refused = ask(&client, small());
    tokio::time::sleep(Duration::from_millis(10)).await;
    let others = [
        ask(&client, small()),
        ask(&client, small()),
        ask(&client, small()),
    ];
    refused.await.expect("task").expect("answer");
    for call in others {
        call.await.expect("task").expect("answer");
    }
    assert_eq!(
        server.arrival_times(),
        vec![
            Duration::from_millis(0),
            Duration::from_millis(500),
            Duration::from_millis(600),
            Duration::from_millis(700),
            Duration::from_millis(800)
        ]
    );
}

// Behaviour 5
#[tokio::test(start_paused = true)]
async fn a_refusal_while_spacing_widens_the_gap_up_to_the_widest_resume_gap() {
    let server = Server::start(|index| {
        if index < 8 {
            Reply::status(429).header("retry-after-ms", "1000")
        } else {
            Reply::answer().after(Duration::from_secs(100))
        }
    })
    .await;
    let client = client(&server, 8);
    let calls: Vec<_> = (0..8).map(|_| ask(&client, small())).collect();
    for call in calls {
        call.await.expect("task").expect("answer");
    }
    let times = server.arrival_times();
    assert_eq!(times[..8], [Duration::from_millis(0); 8]);
    assert_eq!(times[8], Duration::from_millis(1_000));
    assert_eq!(
        times[9].checked_sub(times[8]).unwrap(),
        Duration::from_millis(5_000)
    );
    assert_eq!(
        times[10].checked_sub(times[9]).unwrap(),
        Duration::from_millis(5_000)
    );
}

// Behaviour 6
#[tokio::test(start_paused = true)]
async fn successes_while_spacing_narrow_the_gap_until_requests_start_without_one() {
    let server = Server::start(|index| {
        if index == 0 {
            Reply::status(429).header("retry-after-ms", "1000")
        } else {
            Reply::answer()
        }
    })
    .await;
    let client = client(&server, 32);
    let refused = ask(&client, small());
    tokio::time::sleep(Duration::from_millis(10)).await;
    let others: Vec<_> = (0..24).map(|_| ask(&client, small())).collect();
    refused.await.expect("task").expect("answer");
    for call in others {
        call.await.expect("task").expect("answer");
    }
    let times = server.arrival_times();
    let gaps: Vec<Duration> = times[1..]
        .windows(2)
        .map(|pair| pair[1].checked_sub(pair[0]).unwrap())
        .collect();
    assert_eq!(gaps[0], Duration::from_millis(100), "gaps {gaps:?}");
    let spaced: Vec<Duration> = gaps
        .iter()
        .copied()
        .take_while(|gap| !gap.is_zero())
        .collect();
    assert!(
        spaced.windows(2).all(|pair| pair[1] < pair[0]),
        "gaps {gaps:?}"
    );
    assert!(spaced.len() < gaps.len(), "spacing never stopped: {gaps:?}");
    assert!(
        gaps[spaced.len()..]
            .iter()
            .all(std::time::Duration::is_zero),
        "gaps {gaps:?}"
    );
}

// Behaviour 7
#[tokio::test(start_paused = true)]
async fn a_refused_request_is_sent_again_while_retries_remain() {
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

// Behaviour 8
#[tokio::test(start_paused = true)]
async fn a_rate_limited_answer_asking_too_long_a_wait_returns_an_error_stating_that_wait() {
    let server = Server::start(|_| Reply::status(429).header("retry-after", "61")).await;
    let client = client(&server, 1);
    let error = ask(&client, small())
        .await
        .expect("task")
        .expect_err("rate-limit error");
    assert_eq!(
        error,
        JevError::RateLimitedWaitTooLong {
            refusal: Refusal::RateLimited,
            asked: Wait::new(Duration::from_secs(61)),
            longest: Wait::new(Duration::from_secs(60)),
        }
    );
    assert_eq!(server.arrival_times().len(), 1);
}

// Behaviour 9
#[tokio::test(start_paused = true)]
async fn refusals_beyond_the_retry_count_return_an_error_stating_the_attempts() {
    let server = Server::start(|_| Reply::status(429).header("retry-after-ms", "10")).await;
    let client = client(&server, 1);
    let error = ask(&client, small())
        .await
        .expect("task")
        .expect_err("rate-limit error");
    assert_eq!(
        error,
        JevError::RateLimitedAttempts {
            refusal: Refusal::RateLimited,
            attempts: Attempts::new(5),
        }
    );
    assert_eq!(server.arrival_times().len(), 5);
}

// Behaviour 11
#[tokio::test(start_paused = true)]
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

#[tokio::test(start_paused = true)]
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
