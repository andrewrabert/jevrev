use std::num::NonZeroU64;

use crate::commit::CommitSha;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GithubPullRequest {
    pub base: CommitSha,
    pub head: CommitSha,
    pub number: NonZeroU64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub login: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub author: User,
    pub head: CommitSha,
    pub target: CommitSha,
}
