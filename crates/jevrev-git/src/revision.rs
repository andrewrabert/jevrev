use crate::id::GitObjectId;

#[nutype::nutype(
    validate(predicate = |s: &str| !s.is_empty()
        && !s.starts_with('-')
        && !s.chars().any(|c| c.is_whitespace() || c.is_ascii_control())),
    derive(Debug, Clone, PartialEq, Eq, Display, Deref, Serialize, Deserialize)
)]
pub struct GitRevision(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{text:?} is not a revision")]
pub struct InvalidRevision {
    pub text: String,
}

impl GitRevision {
    pub fn parse(text: &str) -> Result<GitRevision, InvalidRevision> {
        GitRevision::try_new(text.to_string()).map_err(|_| InvalidRevision {
            text: text.to_string(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GitRev {
    pub commit: GitObjectId,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GitDiff {
    pub base: GitObjectId,
    pub head: GitObjectId,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GitDiffToDisk {
    pub base: GitObjectId,
    pub tree: GitObjectId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedDiff {
    Commits(GitDiff),
    ToDisk { base: GitObjectId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffBase {
    Base,
    MergeBase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRange {
    pub base: GitRevision,
    pub head: GitRevision,
    pub from: DiffBase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitDiffSpec {
    ToDisk { base: GitRevision },
    Range(DiffRange),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{text:?} is not a diff")]
pub struct InvalidDiffSpec {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{text:?} is not A..B or A...B")]
pub struct InvalidDiffRange {
    pub text: String,
}

impl std::fmt::Display for DiffRange {
    /// The range in git diff's syntax: A..B, or A...B from merge-base(A, B).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let separator = match self.from {
            DiffBase::Base => "..",
            DiffBase::MergeBase => "...",
        };
        write!(f, "{}{separator}{}", self.base, self.head)
    }
}

impl std::fmt::Display for GitDiffSpec {
    /// The diff in git diff's syntax: REV alone for the changes from REV to the files on disk.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitDiffSpec::ToDisk { base } => base.fmt(f),
            GitDiffSpec::Range(range) => range.fmt(f),
        }
    }
}

impl serde::Serialize for DiffRange {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for DiffRange {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<DiffRange, D::Error> {
        DiffRange::parse(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl serde::Serialize for GitDiffSpec {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for GitDiffSpec {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<GitDiffSpec, D::Error> {
        GitDiffSpec::parse(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl DiffRange {
    /// Parses A..B or A...B, as [`GitDiffSpec::parse`] does, refusing a diff to the files on disk.
    pub fn parse(diff: &str) -> Result<DiffRange, InvalidDiffRange> {
        match GitDiffSpec::parse(diff) {
            Ok(GitDiffSpec::Range(range)) => Ok(range),
            Ok(GitDiffSpec::ToDisk { .. }) | Err(_) => Err(InvalidDiffRange {
                text: diff.to_string(),
            }),
        }
    }
}

impl GitDiffSpec {
    pub fn parse(diff: &str) -> Result<GitDiffSpec, InvalidDiffSpec> {
        let not_a_diff = || InvalidDiffSpec {
            text: diff.to_string(),
        };
        let revision = |side: &str| {
            GitRevision::parse(if side.is_empty() { "HEAD" } else { side })
                .map_err(|_| not_a_diff())
        };
        for (separator, from) in [("...", DiffBase::MergeBase), ("..", DiffBase::Base)] {
            if let Some((base, head)) = diff.split_once(separator) {
                if head.contains(separator) || (base.is_empty() && head.is_empty()) {
                    return Err(not_a_diff());
                }
                return Ok(GitDiffSpec::Range(DiffRange {
                    base: revision(base)?,
                    head: revision(head)?,
                    from,
                }));
            }
        }
        Ok(GitDiffSpec::ToDisk {
            base: GitRevision::parse(diff).map_err(|_| not_a_diff())?,
        })
    }
}
