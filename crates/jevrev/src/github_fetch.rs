use anyhow::Context;

use crate::Error;
use jevrev_git::{GitObjectId, GitRevision, Pack, Remote};
use jevrev_github::commit::{CommitSha, Ref};
use jevrev_github::credentials::Token;
use jevrev_github::repo::GithubRepo;

pub async fn fetch(
    repo: &GithubRepo,
    token: Option<&Token>,
    commits: &[&GitObjectId],
) -> Result<Pack, Error> {
    let url = format!(
        "https://{}/{}/{}.git",
        repo.host(),
        repo.name().org(),
        repo.name().name()
    );
    let token = token.map(|token| token.as_str().to_string());
    let commits: Vec<GitObjectId> = commits.iter().map(|&c| c.clone()).collect();
    let name = format!("{}/{}", repo.host(), repo.name());
    tokio::task::spawn_blocking(move || {
        let remote = Remote::at(&url)?;
        let remote = match &token {
            Some(token) => remote.with_password("x-access-token", token),
            None => remote,
        };
        remote.fetch(&commits)
    })
    .await?
    .with_context(|| format!("fetching {name}"))
}

#[must_use]
pub fn object_id(sha: &CommitSha) -> GitObjectId {
    GitObjectId::parse(sha).expect("a CommitSha is 40 lowercase hex digits")
}

#[must_use]
pub fn git_ref(rev: &GitRevision) -> Ref {
    Ref::try_new(rev.to_string()).expect("a GitRevision is a valid Ref")
}
