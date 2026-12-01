use std::path::PathBuf;

use crate::id::GitObjectId;
use crate::memgit::{PackError, ReadError};
use crate::path::{InvalidRepoPath, RepoPath};
use crate::revision::GitRevision;

pub(crate) type Cause = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{} is not in a git repository", .0.display())]
    NotARepository(PathBuf),
    #[error("{} is in a bare repository", .0.display())]
    Bare(PathBuf),
    #[error("{} is not in the subpath of {}", path.display(), top.display())]
    Outside { path: PathBuf, top: PathBuf },
    #[error("{}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{revision:?} is not a commit")]
    NotACommit {
        revision: GitRevision,
        #[source]
        source: Cause,
    },
    #[error("{base} and {head} have no merge base")]
    NoMergeBase {
        base: GitRevision,
        head: GitRevision,
    },
    #[error("{id} is not in the pack")]
    NotInPack { id: GitObjectId },
    #[error("{id} is a {kind}, not a commit or a tree")]
    NotCommitOrTree { id: GitObjectId, kind: String },
    #[error("commit {id}")]
    Commit {
        id: GitObjectId,
        #[source]
        source: Cause,
    },
    #[error("{path} is a {kind} in {id}, not a directory")]
    NotADirectory {
        path: String,
        kind: String,
        id: GitObjectId,
    },
    #[error("no such file in {commit}")]
    NoSuchFile { commit: GitObjectId },
    #[error("a {kind} in {commit}, not a file")]
    NotAFile { kind: String, commit: GitObjectId },
    #[error("{path}")]
    Path {
        path: String,
        #[source]
        source: InvalidRepoPath,
    },
    #[error("{path}")]
    InFile {
        path: RepoPath,
        #[source]
        source: Box<Error>,
    },
    #[error("{path}")]
    Diff {
        path: RepoPath,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Pack(#[from] PackError),
    #[error(transparent)]
    ReadPack(#[from] ReadError),
    #[error(transparent)]
    Git(Cause),
}

impl Error {
    pub(crate) fn git(cause: impl Into<Cause>) -> Error {
        Error::Git(cause.into())
    }

    pub(crate) fn io(path: impl Into<PathBuf>) -> impl FnOnce(std::io::Error) -> Error {
        let path = path.into();
        move |source| Error::Io { path, source }
    }
}
