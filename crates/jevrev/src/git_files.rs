use std::sync::Arc;

use anyhow::Context;
use jevrev_git::{GitObjectId, PackedCommits, RepoPath};

use crate::Error;
use crate::diff::Diff;
use crate::files::{ReadTextError, Source};
use crate::scan::Changes;
use crate::source_path::SourcePath;

#[derive(Debug, Clone)]
pub struct GitFiles {
    pub commits: Arc<PackedCommits>,
    pub id: GitObjectId,
}

impl Source for GitFiles {
    fn paths(&self) -> Box<dyn Iterator<Item = Result<SourcePath, Error>> + '_> {
        match self.commits.files(&self.id) {
            Ok(paths) => Box::new(paths.into_iter().map(|path| source_path(&path))),
            Err(e) => Box::new(std::iter::once(Err(e.into()))),
        }
    }

    async fn read_text(&self, path: &SourcePath) -> Result<String, ReadTextError> {
        let bytes = self
            .commits
            .read_file(&self.id, &RepoPath::from(path))
            .map_err(Error::from)?;
        Ok(String::from_utf8(bytes)?)
    }
}

pub fn source_path(path: &RepoPath) -> Result<SourcePath, Error> {
    SourcePath::try_from(path).with_context(|| path.to_string())
}

pub fn changes(diff: jevrev_git::Diff, untracked: &[RepoPath]) -> Result<Changes, Error> {
    Ok(Changes {
        diff: Diff::try_from(diff)?,
        untracked: untracked
            .iter()
            .map(source_path)
            .collect::<Result<_, _>>()?,
    })
}
