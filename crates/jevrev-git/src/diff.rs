use std::num::{NonZeroU32, NonZeroUsize};

use gix::diff::blob::unified_diff::{ConsumeHunk, DiffLineKind, HunkHeader};

use crate::error::Error;
use crate::path::RepoPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LineRange {
    start: NonZeroUsize,
    end: NonZeroUsize,
}

impl LineRange {
    fn of_len(start: NonZeroUsize, len: NonZeroUsize) -> LineRange {
        LineRange {
            start,
            end: start
                .checked_add(len.get() - 1)
                .expect("a hunk ends at a line usize can hold"),
        }
    }

    #[must_use]
    pub fn start(&self) -> NonZeroUsize {
        self.start
    }

    #[must_use]
    pub fn end(&self) -> NonZeroUsize {
        self.end
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonEmpty<T> {
    first: T,
    rest: Vec<T>,
}

impl<T> NonEmpty<T> {
    fn from_vec(mut items: Vec<T>) -> Option<NonEmpty<T>> {
        if items.is_empty() {
            return None;
        }
        let first = items.remove(0);
        Some(NonEmpty { first, rest: items })
    }

    pub fn first(&self) -> &T {
        &self.first
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        std::iter::once(&self.first).chain(&self.rest)
    }

    pub fn into_parts(self) -> (T, Vec<T>) {
        (self.first, self.rest)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Unchanged(Vec<u8>),
    Added(Vec<u8>),
    Removed(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old: Option<LineRange>,
    pub new: Option<LineRange>,
    pub section: String,
    pub lines: NonEmpty<Line>,
}

impl Hunk {
    fn new(header: Header, section: String, lines: NonEmpty<Line>) -> Hunk {
        let [old, new] = [header.old, header.new].map(|span| {
            Some(LineRange::of_len(
                NonZeroUsize::try_from(span.start.get()).expect("a u32 fits in a usize"),
                NonZeroUsize::new(span.len as usize)?,
            ))
        });
        Hunk {
            old,
            new,
            section,
            lines,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: RepoPath,
    pub hunks: NonEmpty<Hunk>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diff {
    pub files: Vec<FileDiff>,
}

fn is_git_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

fn function_line(line: &[u8]) -> Option<&[u8]> {
    let end = line.iter().rposition(|&byte| !is_git_space(byte))? + 1;
    let first = line[0];
    if first.is_ascii_alphabetic() || first == b'_' || first == b'$' {
        Some(&line[..end.min(80)])
    } else {
        None
    }
}

/// A 1-based line number of a hunk header; [`LineNumber::index`] is its 0-based index, so the
/// number itself cannot be used as one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LineNumber(NonZeroU32);

impl LineNumber {
    fn get(self) -> NonZeroU32 {
        self.0
    }

    /// The 0-based index of this line.
    fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

/// One side of a hunk: the line it starts at and how many lines it spans.
#[derive(Debug, Clone, Copy)]
struct Span {
    start: LineNumber,
    len: u32,
}

impl Span {
    /// The number of lines between the end of `self` and the start of `next`.
    fn gap_to(self, next: Span) -> u32 {
        next.start.get().get() - (self.start.get().get() + self.len)
    }
}

/// A hunk header, its line numbers converted from gix's as it is received.
#[derive(Debug, Clone, Copy)]
struct Header {
    old: Span,
    new: Span,
}

impl From<HunkHeader> for Header {
    fn from(header: HunkHeader) -> Header {
        let span = |start: u32, len| Span {
            start: LineNumber(
                NonZeroU32::new(start).expect("gix gives a hunk's start as an index plus one"),
            ),
            len,
        };
        Header {
            old: span(header.before_hunk_start, header.before_hunk_len),
            new: span(header.after_hunk_start, header.after_hunk_len),
        }
    }
}

struct Collect(Vec<(Header, Vec<DiffLineKind>)>);

impl ConsumeHunk for Collect {
    type Out = Vec<(Header, Vec<DiffLineKind>)>;

    fn consume_hunk(
        &mut self,
        header: HunkHeader,
        lines: &[(DiffLineKind, &[u8])],
    ) -> std::io::Result<()> {
        self.0.push((
            Header::from(header),
            lines.iter().map(|(kind, _)| *kind).collect(),
        ));
        Ok(())
    }

    fn finish(self) -> Self::Out {
        self.0
    }
}

pub(crate) fn changed_file(
    path: &RepoPath,
    old: &[u8],
    new: &[u8],
    context: u32,
    inter_hunk_context: u32,
) -> Result<Option<FileDiff>, Error> {
    use gix::diff::blob::{Algorithm, InternedInput, UnifiedDiff, unified_diff::ContextSize};

    let input = InternedInput::new(old, new);
    let mut diff = gix::diff::blob::Diff::compute(Algorithm::Myers, &input);
    diff.postprocess_lines(&input);
    let emitted = UnifiedDiff::new(
        &diff,
        &input,
        Collect(Vec::new()),
        ContextSize::symmetrical(context),
    )
    .consume()
    .map_err(|source| Error::Diff {
        path: path.clone(),
        source,
    })?;

    let mut joined: Vec<(Header, Vec<DiffLineKind>)> = Vec::new();
    for (header, kinds) in emitted {
        if let Some((last, last_kinds)) = joined.last_mut() {
            let gap = last.old.gap_to(header.old);
            if gap <= inter_hunk_context {
                last_kinds.extend(std::iter::repeat_n(DiffLineKind::Context, gap as usize));
                last_kinds.extend(kinds);
                last.old.len += gap + header.old.len;
                last.new.len += gap + header.new.len;
                continue;
            }
        }
        joined.push((header, kinds));
    }

    let text = |token| input.interner[token];
    let mut hunks = Vec::new();
    let mut function: &[u8] = &[];
    // The index of the first old line not yet searched for a function line.
    let mut unsearched_from: usize = 0;
    for (header, kinds) in joined {
        let old_start = header.old.start.index();
        let new_start = header.new.start.index();
        for l in (unsearched_from..old_start).rev() {
            if let Some(found) = function_line(text(input.before[l])) {
                function = found;
                break;
            }
        }
        unsearched_from = old_start;
        let section = String::from_utf8_lossy(function).trim().to_string();
        let line_text = |token| {
            let line = text(token);
            line.strip_suffix(b"\n").unwrap_or(line).to_vec()
        };
        let mut before_index = old_start;
        let mut after_index = new_start;
        let mut lines = Vec::new();
        for kind in kinds {
            lines.push(match kind {
                DiffLineKind::Context => {
                    let line = Line::Unchanged(line_text(input.after[after_index]));
                    before_index += 1;
                    after_index += 1;
                    line
                }
                DiffLineKind::Add => {
                    let line = Line::Added(line_text(input.after[after_index]));
                    after_index += 1;
                    line
                }
                DiffLineKind::Remove => {
                    let line = Line::Removed(line_text(input.before[before_index]));
                    before_index += 1;
                    line
                }
            });
        }
        let Some(lines) = NonEmpty::from_vec(lines) else {
            continue;
        };
        hunks.push(Hunk::new(header, section, lines));
    }
    Ok(NonEmpty::from_vec(hunks).map(|hunks| FileDiff {
        path: path.clone(),
        hunks,
    }))
}
