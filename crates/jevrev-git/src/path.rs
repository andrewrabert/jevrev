use std::cmp::Ordering;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoPath(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidRepoPath {
    #[error("empty path")]
    Empty,
    #[error("invalid path segment {0:?}")]
    Segment(String),
    #[error("not UTF-8: {0:?}")]
    NotUtf8(String),
}

impl RepoPath {
    pub fn new(text: &str) -> Result<RepoPath, InvalidRepoPath> {
        for segment in text.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return Err(InvalidRepoPath::Segment(segment.to_string()));
            }
        }
        Ok(RepoPath(text.to_string()))
    }

    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<RepoPath, InvalidRepoPath> {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| InvalidRepoPath::NotUtf8(String::from_utf8_lossy(bytes).into_owned()))?;
        RepoPath::new(text)
    }

    pub(crate) fn from_path(path: &Path) -> Result<RepoPath, InvalidRepoPath> {
        let mut names = Vec::new();
        for component in path.components() {
            let Component::Normal(name) = component else {
                return Err(InvalidRepoPath::Segment(
                    component.as_os_str().to_string_lossy().into_owned(),
                ));
            };
            names
                .push(name.to_str().ok_or_else(|| {
                    InvalidRepoPath::NotUtf8(name.to_string_lossy().into_owned())
                })?);
        }
        if names.is_empty() {
            return Err(InvalidRepoPath::Empty);
        }
        Ok(RepoPath(names.join("/")))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn on_disk(&self, root: &Path) -> PathBuf {
        root.join(&self.0)
    }
}

impl Ord for RepoPath {
    fn cmp(&self, other: &RepoPath) -> Ordering {
        self.0.split('/').cmp(other.0.split('/'))
    }
}

impl PartialOrd for RepoPath {
    fn partial_cmp(&self, other: &RepoPath) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for RepoPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
