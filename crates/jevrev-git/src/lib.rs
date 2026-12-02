mod diff;
mod error;
mod id;
mod memgit;
mod packed;
mod path;
mod repo;
mod revision;

pub use diff::{Diff, FileDiff, Hunk, Line, LineRange, NonEmpty};
pub use error::Error;
pub use id::{GitObjectId, InvalidObjectId};
pub use memgit::{FetchError, Pack, PackError, Remote};
pub use packed::PackedCommits;
pub use path::{InvalidRepoPath, RepoPath};
pub use repo::{GitRepo, WorkingTree, WorkingTreePack};
pub use revision::{
    DiffBase, DiffRange, GitDiff, GitDiffSpec, GitDiffToDisk, GitRev, GitRevision,
    InvalidDiffRange, InvalidDiffSpec, InvalidRevision, ResolvedDiff,
};
