//! The verifying model's loop, against a scripted model: no request leaves the process.

mod common;

use std::path::Path;

use jevrev::disk::{Disk, IgnoreFiles};
use jevrev::session::{Review, Session, Sessions, Verdict};
use jevrev::verify::Verifier;
use rig_core::test_utils::{MockCompletionModel, MockTurn};
use serde_json::json;

/// A session of the pending fixture, whose findings 2 and 4 have no verdict.
fn pending_review(directory: &Path) -> Session {
    let review = common::fixture(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/review/pending.json"),
    );
    common::saved(&Sessions::new(directory.join("sessions")), &review)
}

fn source(directory: &Path) -> Disk {
    let root = directory.join("source");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/app.py"),
        "import os\n\ntry:\n    run()\nexcept Exception:\n    pass\n",
    )
    .unwrap();
    Disk::Directory {
        root,
        ignore: IgnoreFiles::Off,
    }
}

fn stored(session: &Session) -> Review {
    session.review().unwrap().expect("the review is lost").1
}

#[tokio::test]
async fn the_model_judges_every_pending_finding_and_is_told_of_any_it_left() {
    let directory = tempfile::tempdir().unwrap();
    let review = pending_review(directory.path());
    let model = MockCompletionModel::from_turns([
        MockTurn::tool_call(
            "c1",
            "read_source",
            json!({"file_path": "src/app.py", "offset": 5, "limit": 2}),
        ),
        MockTurn::tool_call(
            "c2",
            "grep_source",
            json!({"pattern": "except", "output_mode": "content"}),
        ),
        MockTurn::tool_call(
            "c3",
            "confirm_finding",
            json!({"index": 2, "reason": "The except clause passes."}),
        ),
        MockTurn::text("Done."),
        MockTurn::tool_call(
            "c5",
            "reject_finding",
            json!({"index": 4, "reason": "The file does not exist."}),
        ),
        MockTurn::text("Every finding has a verdict."),
    ]);
    let verified = Verifier::from_model(model.clone())
        .verify(&review, &source(directory.path()))
        .await
        .unwrap();
    assert_eq!(verified.count(Verdict::Confirmed), 2);
    assert_eq!(verified.count(Verdict::Rejected), 2);
    assert_eq!(verified, stored(&review));
    let judged = stored(&review);
    let two = judged.findings[1].judgment.as_ref().unwrap();
    assert_eq!(two.verdict, Verdict::Confirmed);
    assert_eq!(two.reason, "The except clause passes.");
    let four = judged.findings[3].judgment.as_ref().unwrap();
    assert_eq!(four.verdict, Verdict::Rejected);

    let requests: Vec<String> = model
        .requests()
        .iter()
        .map(|request| format!("{request:?}"))
        .collect();
    assert_eq!(requests.len(), 6);
    // The brief holds the findings without a verdict only.
    assert!(requests[0].contains(r#"\"index\":2"#), "{}", requests[0]);
    assert!(requests[0].contains(r#"\"index\":4"#), "{}", requests[0]);
    assert!(!requests[0].contains(r#"\"index\":1,"#), "{}", requests[0]);
    assert!(
        requests[1].contains(r"     5\texcept Exception:\n     6\t    pass"),
        "{}",
        requests[1]
    );
    assert!(
        requests[2].contains("src/app.py:5:except Exception:"),
        "{}",
        requests[2]
    );
    assert!(
        requests[4].contains("Findings without a verdict: 4"),
        "{}",
        requests[4]
    );
}

#[tokio::test(start_paused = true)]
async fn a_rate_limited_call_is_sent_again_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let review = pending_review(directory.path());
    let model = MockCompletionModel::from_turns([
        MockTurn::tool_call(
            "c1",
            "confirm_finding",
            json!({"index": 2, "reason": "It passes."}),
        ),
        MockTurn::provider_response_error(
            http::StatusCode::TOO_MANY_REQUESTS,
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#,
            "req_1",
        ),
        MockTurn::tool_call(
            "c2",
            "reject_finding",
            json!({"index": 4, "reason": "It does not exist."}),
        ),
        MockTurn::text("Done."),
    ]);
    let verified = Verifier::from_model(model.clone())
        .verify(&review, &source(directory.path()))
        .await
        .unwrap();
    assert_eq!(verified.pending(), 0);
    let requests = model.requests();
    assert_eq!(requests.len(), 4);
    // The retry carries the history the failed call did: nothing is thrown away.
    assert_eq!(format!("{:?}", requests[1]), format!("{:?}", requests[2]));
}

#[tokio::test]
async fn a_failed_verification_carries_on_where_it_stopped() {
    let directory = tempfile::tempdir().unwrap();
    let review = pending_review(directory.path());
    let failing = MockCompletionModel::from_turns([
        MockTurn::tool_call(
            "c1",
            "confirm_finding",
            json!({"index": 2, "reason": "It passes."}),
        ),
        MockTurn::provider_response_error(http::StatusCode::UNAUTHORIZED, "bad key", "req_1"),
    ]);
    Verifier::from_model(failing)
        .verify(&review, &source(directory.path()))
        .await
        .unwrap_err();
    let judged = stored(&review);
    assert_eq!(judged.findings[1].verdict(), Some(Verdict::Confirmed));
    assert_eq!(judged.findings[3].judgment, None);

    let model = MockCompletionModel::from_turns([
        MockTurn::tool_call(
            "c2",
            "reject_finding",
            json!({"index": 4, "reason": "It does not exist."}),
        ),
        MockTurn::text("Done."),
    ]);
    let verified = Verifier::from_model(model.clone())
        .verify(&review, &source(directory.path()))
        .await
        .unwrap();
    assert_eq!(verified.pending(), 0);
    let first = format!("{:?}", model.requests()[0]);
    assert!(first.contains("c1"), "{first}");
    assert!(first.contains("It passes."), "{first}");
}

#[tokio::test]
async fn a_review_with_nothing_pending_asks_the_model_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let review = pending_review(directory.path());
    for index in [2, 4] {
        let judgment = jevrev::session::Judgment {
            verdict: Verdict::Rejected,
            reason: "r".to_string(),
        };
        review.judge(index, &judgment).unwrap();
    }
    let model = MockCompletionModel::from_turns([]);
    let verified = Verifier::from_model(model.clone())
        .verify(&review, &source(directory.path()))
        .await
        .unwrap();
    assert_eq!(verified.count(Verdict::Confirmed), 1);
    assert_eq!(verified.count(Verdict::Rejected), 3);
    assert_eq!(verified, stored(&review));
    assert_eq!(model.request_count(), 0);
}
