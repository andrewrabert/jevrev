mod common;

use std::path::{Path, PathBuf};

use jevrev::output::review_json;
use jevrev::rules::RuleFile;
use jevrev::session::{
    GitSource, JudgeError, Judgment, LocalSelection, Resolved, SavedSource, SessionId, Sessions,
    Stage, Verdict, Verification,
};
use jevrev_git::{GitObjectId, GitRev};

use common::{fixture, header, saved};

fn fixture_reviews() -> Vec<PathBuf> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/review");
    let mut found: Vec<PathBuf> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .collect();
    found.sort();
    found
}

fn pending() -> jevrev::session::Review {
    fixture(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/review/pending.json"))
}

#[test]
fn reviews_save_and_load() {
    let directory = tempfile::tempdir().unwrap();
    let sessions = Sessions::new(directory.path().to_path_buf());
    let files = fixture_reviews();
    assert_eq!(files.len(), 8);
    for file in files {
        let review = fixture(&file);
        assert_eq!(
            review_json(&review),
            std::fs::read_to_string(&file).unwrap(),
            "{}",
            file.display()
        );
        let session = saved(&sessions, &review);
        let id = session.id();
        drop(session);
        let again = sessions.open(id).unwrap().review().unwrap().unwrap();
        assert_eq!(again, ("summary".to_string(), review), "{}", file.display());
    }
}

#[test]
fn a_judgment_adds_only_its_verdict() {
    let directory = tempfile::tempdir().unwrap();
    let sessions = Sessions::new(directory.path().to_path_buf());
    let mut review = pending();
    let session = saved(&sessions, &review);
    let judgment = Judgment {
        verdict: Verdict::Rejected,
        reason: "Not a constant.".to_string(),
    };
    session.judge(2, &judgment).unwrap();
    review.findings[1].judgment = Some(judgment);
    assert_eq!(session.review().unwrap().unwrap().1, review);
}

#[test]
fn a_judgment_needs_an_existing_finding_and_no_verdict() {
    let directory = tempfile::tempdir().unwrap();
    let sessions = Sessions::new(directory.path().to_path_buf());
    let session = saved(&sessions, &pending());
    let judgment = Judgment {
        verdict: Verdict::Confirmed,
        reason: "r".to_string(),
    };
    assert!(matches!(
        session.judge(5, &judgment),
        Err(JudgeError::NoFinding { index: 5, count: 4 })
    ));
    assert!(matches!(
        session.judge(1, &judgment),
        Err(JudgeError::Judged {
            index: 1,
            verdict: Verdict::Confirmed
        })
    ));
}

#[test]
fn a_session_keeps_each_step_as_it_is_taken() {
    let directory = tempfile::tempdir().unwrap();
    let sessions = Sessions::new(directory.path().join("sessions"));
    let review = pending();
    let session = sessions.create(&header(&review)).unwrap();
    assert_eq!(session.stage().unwrap(), Stage::Rules);
    assert_eq!(session.rules().unwrap(), None);
    assert_eq!(session.review().unwrap(), None);

    let rules = vec![RuleFile {
        path: PathBuf::from("/srv/rules/python.yaml"),
        text: "error_threshold: 0.5\nrules: []\n".to_string(),
    }];
    session.save_rules(&rules).unwrap();
    assert_eq!(session.rules().unwrap(), Some(rules));
    assert_eq!(session.stage().unwrap(), Stage::Source);

    let resolved = Resolved::Git {
        source: Box::new(GitSource::LocalGitDir {
            path: "/srv/source".to_string(),
            git: LocalSelection::Rev(GitRev {
                commit: GitObjectId::parse("0123456789abcdef0123456789abcdef01234567").unwrap(),
            }),
        }),
        untracked: vec!["new.py".to_string()],
    };
    session.save_resolved(&resolved, Some(b"pack")).unwrap();
    assert_eq!(
        session.resolved().unwrap(),
        Some(SavedSource {
            resolved,
            pack: Some(b"pack".to_vec())
        })
    );
    assert_eq!(session.stage().unwrap(), Stage::Jev);

    let findings: Vec<_> = review.findings.iter().map(|f| f.finding.clone()).collect();
    session.save_findings(&findings, "summary").unwrap();
    assert_eq!(
        session.stage().unwrap(),
        Stage::Judging {
            confirmed: 0,
            rejected: 0,
            pending: 4
        }
    );
    for index in 1..=4 {
        let judgment = Judgment {
            verdict: if index == 1 {
                Verdict::Confirmed
            } else {
                Verdict::Rejected
            },
            reason: "r".to_string(),
        };
        session.judge(index, &judgment).unwrap();
    }
    assert_eq!(
        session.stage().unwrap(),
        Stage::Done {
            confirmed: 1,
            rejected: 3
        }
    );
}

#[test]
fn sessions_are_opened_by_id_and_listed_oldest_first() {
    let directory = tempfile::tempdir().unwrap();
    let sessions = Sessions::new(directory.path().to_path_buf());
    assert!(
        Sessions::new(directory.path().join("none"))
            .list()
            .unwrap()
            .is_empty()
    );
    let review = pending();
    let mut newer = header(&review);
    newer.created += jiff::SignedDuration::from_secs(1);
    let second = sessions.create(&newer).unwrap().id();
    let first = sessions.create(&header(&review)).unwrap().id();
    assert_ne!(first, second);
    assert!(directory.path().join(format!("{first}.redb")).is_file());

    // A session a run holds open can still be read, as `sessions` and `show` do.
    let open = sessions.open(first).unwrap();
    assert_eq!(
        sessions.open(first).unwrap().stage().unwrap(),
        open.stage().unwrap()
    );
    let listed = sessions.list().unwrap();
    assert!(listed.iter().all(|listed| listed.state.is_ok()));
    let ids: Vec<SessionId> = listed.iter().map(|l| l.id).collect();
    assert_eq!(ids, [first, second]);

    let unknown = SessionId::try_new("00000000-0000-4000-8000-000000000000").unwrap();
    let error = sessions.open(unknown).err().unwrap();
    assert!(error.to_string().contains("no session"), "{error:#}");
    assert!(SessionId::try_new("not-an-id").is_err());
    assert_eq!(SessionId::try_new(first.to_string()).unwrap(), first);
}

#[test]
fn a_session_value_that_does_not_decode_is_an_error() {
    let directory = tempfile::tempdir().unwrap();
    let sessions = Sessions::new(directory.path().to_path_buf());
    let id = sessions.create(&header(&pending())).unwrap().id();
    {
        let db = redb::Database::create(directory.path().join(format!("{id}.redb"))).unwrap();
        let write = db.begin_write().unwrap();
        let header: redb::TableDefinition<(), &[u8]> = redb::TableDefinition::new("header");
        write
            .open_table(header)
            .unwrap()
            .insert((), [0xff_u8; 3].as_slice())
            .unwrap();
        write.commit().unwrap();
    }
    let error = sessions.open(id).err().unwrap();
    assert!(
        format!("{error:#}").contains("does not decode"),
        "{error:#}"
    );
}

#[test]
fn a_resumed_session_records_the_model_it_is_judged_by() {
    let directory = tempfile::tempdir().unwrap();
    let sessions = Sessions::new(directory.path().to_path_buf());
    let session = sessions.create(&header(&pending())).unwrap();
    let verification = Verification {
        model: "anthropic/claude-opus-5-5".to_string(),
    };
    session.set_verification(Some(&verification)).unwrap();
    assert_eq!(session.header().unwrap().verification, Some(verification));
    session.set_verification(None).unwrap();
    assert_eq!(session.header().unwrap().verification, None);
}

#[test]
fn the_unrejected_findings_are_the_confirmed_and_those_without_a_verdict() {
    let review = pending();
    let unrejected = review.unrejected();
    assert_eq!(
        unrejected.len(),
        review.count(Verdict::Confirmed) + review.pending()
    );
    assert!(review.pending() > 0);
    assert!(
        unrejected
            .iter()
            .all(|f| f.verdict() != Some(Verdict::Rejected))
    );
}
