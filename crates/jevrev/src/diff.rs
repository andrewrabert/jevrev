use std::num::NonZeroUsize;

use anyhow::Context;

use crate::Error;
use crate::lines::LineRange;
use crate::non_empty::NonEmpty;
use crate::source_path::SourcePath;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Unchanged(Vec<u8>),
    Added(Vec<u8>),
    Removed(Vec<u8>),
}

impl Line {
    #[must_use]
    pub fn prefix(&self) -> char {
        match self {
            Line::Unchanged(_) => ' ',
            Line::Added(_) => '+',
            Line::Removed(_) => '-',
        }
    }

    #[must_use]
    pub fn render(&self) -> String {
        let (Line::Unchanged(text) | Line::Added(text) | Line::Removed(text)) = self;
        format!("{}{}", self.prefix(), String::from_utf8_lossy(text))
    }
}

impl From<jevrev_git::Line> for Line {
    fn from(line: jevrev_git::Line) -> Line {
        match line {
            jevrev_git::Line::Unchanged(text) => Line::Unchanged(text),
            jevrev_git::Line::Added(text) => Line::Added(text),
            jevrev_git::Line::Removed(text) => Line::Removed(text),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub path: SourcePath,
    pub old: Option<LineRange>,
    pub new: Option<LineRange>,
    pub section: String,
    pub lines: NonEmpty<Line>,
}

impl Hunk {
    fn from_git(path: &SourcePath, hunk: jevrev_git::Hunk) -> Hunk {
        let (first, rest) = hunk.lines.into_parts();
        Hunk {
            path: path.clone(),
            old: hunk.old.map(LineRange::from),
            new: hunk.new.map(LineRange::from),
            section: hunk.section,
            lines: NonEmpty::new(first.into(), rest.into_iter().map(Line::from).collect()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: SourcePath,
    pub hunks: NonEmpty<Hunk>,
}

impl FileDiff {
    #[must_use]
    pub fn added(path: &SourcePath, text: &str) -> Option<FileDiff> {
        let lines = text
            .lines()
            .map(|line| Line::Added(line.as_bytes().to_vec()))
            .collect();
        NonEmpty::from_vec(lines).map(|lines: NonEmpty<Line>| FileDiff {
            path: path.clone(),
            hunks: NonEmpty::new(
                Hunk {
                    path: path.clone(),
                    old: None,
                    new: Some(
                        LineRange::new(NonZeroUsize::MIN, lines.len())
                            .expect("a file of lines ends at or after line 1"),
                    ),
                    section: String::new(),
                    lines,
                },
                Vec::new(),
            ),
        })
    }
}

impl TryFrom<jevrev_git::FileDiff> for FileDiff {
    type Error = Error;

    fn try_from(file: jevrev_git::FileDiff) -> Result<FileDiff, Error> {
        let path = SourcePath::try_from(&file.path).with_context(|| file.path.to_string())?;
        let (first, rest) = file.hunks.into_parts();
        let hunks = NonEmpty::new(
            Hunk::from_git(&path, first),
            rest.into_iter()
                .map(|hunk| Hunk::from_git(&path, hunk))
                .collect(),
        );
        Ok(FileDiff { path, hunks })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diff {
    pub files: Vec<FileDiff>,
}

impl TryFrom<jevrev_git::Diff> for Diff {
    type Error = Error;

    fn try_from(diff: jevrev_git::Diff) -> Result<Diff, Error> {
        Ok(Diff {
            files: diff
                .files
                .into_iter()
                .map(FileDiff::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}
