#![allow(dead_code)]

use std::path::{Path, PathBuf};

use std::num::NonZeroU64;

use jevrev::scan;
use jevrev::session::{
    Finding, GitSource, Header, Judgment, Request, Resolved, Review, Session, Sessions, Source,
    Verification,
};

/// A finding as a fixture holds it: without its number.
#[derive(serde::Deserialize)]
pub struct FixtureFinding {
    finding: scan::Finding,
    judgment: Option<Judgment>,
}

#[derive(serde::Deserialize)]
struct FixtureReview {
    source: Source,
    include: Vec<String>,
    exclude: Vec<String>,
    findings: Vec<FixtureFinding>,
}

/// `findings`, numbered from 1 as a session numbers them.
pub fn numbered(findings: Vec<FixtureFinding>) -> Vec<Finding> {
    findings
        .into_iter()
        .zip(1..)
        .map(|(f, n)| Finding {
            finding: f.finding,
            index: NonZeroU64::new(n).unwrap(),
            judgment: f.judgment,
        })
        .collect()
}

/// A review fixture, its findings numbered from 1 as a session numbers them.
pub fn fixture(path: &Path) -> Review {
    let review: FixtureReview = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    Review {
        source: review.source,
        include: review.include,
        exclude: review.exclude,
        findings: numbered(review.findings),
    }
}

/// `source`, as a session resolves it.
pub fn resolved(source: &Source) -> Resolved {
    let source = match source.clone() {
        Source::LocalDir { path } => return Resolved::Disk { path },
        Source::LocalGitDir { path, git } => GitSource::LocalGitDir { path, git },
        Source::GithubRepo { repo, git } => GitSource::GithubRepo { repo, git },
    };
    Resolved::Git {
        source: Box::new(source),
        untracked: Vec::new(),
    }
}

pub fn header(review: &Review) -> Header {
    Header {
        created: jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        request: Request::Disk {
            path: PathBuf::from("/srv/source"),
            no_ignore: false,
        },
        rules: vec![PathBuf::from("/srv/rules")],
        include: review.include.clone(),
        exclude: review.exclude.clone(),
        jev_model: "jev-latest".to_string(),
        verification: Some(Verification {
            model: "llamacpp/some-model".to_string(),
        }),
    }
}

/// A session in `sessions` that has scanned `review`'s findings and given its verdicts.
pub fn saved(sessions: &Sessions, review: &Review) -> Session {
    let session = sessions.create(&header(review)).unwrap();
    session.save_rules(&[]).unwrap();
    session
        .save_resolved(&resolved(&review.source), None)
        .unwrap();
    let findings: Vec<_> = review.findings.iter().map(|f| f.finding.clone()).collect();
    session.save_findings(&findings, "summary").unwrap();
    for finding in &review.findings {
        if let Some(judgment) = &finding.judgment {
            session.judge(finding.index.get(), judgment).unwrap();
        }
    }
    session
}
