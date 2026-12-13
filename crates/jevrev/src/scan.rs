pub const DIFF_CONTEXT: u32 = 20;

/// The file a finding is in, by its path from the scanned source's top.
#[nutype::nutype(
    validate(not_empty),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        Deref,
        Serialize,
        Deserialize
    )
)]
pub struct FindingFile(String);

/// A rule's id: its rule set's file name and its number in the set, from 1, as `python.yaml#2`.
#[nutype::nutype(
    validate(regex = r"^[^#]+#[1-9][0-9]*$"),
    derive(Debug, Clone, PartialEq, Eq, Display, Deref, Serialize, Deserialize)
)]
pub struct RuleId(String);

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Finding {
    pub file: FindingFile,
    pub line_range: LineRange,
    pub rule: RuleId,
    pub probability: Probability,
    pub flags: String,
    pub violation: String,
    pub accepted: String,
    pub state: StateKind,
}

use anyhow::Context;
use futures::StreamExt;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use crate::Error;
use crate::decision::api::{Client, NoulAnswers, Probability};
use crate::decision::ask;
use crate::diff::{Diff, FileDiff, Line};
use crate::files::{ReadTextError, Source};
use crate::gitignore::{Check, Pattern, Spec};
use crate::languages::{self, Syntax, TestMarker};
use crate::lines::LineRange;
use crate::non_empty::NonEmpty;
use crate::rules::{Conditions, Language, RuleFile, RuleSet};
use crate::source_path::SourcePath;
use crate::state::{Body, DiffHunk, Extent, State, StateKind};

pub struct ScanScope {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

/// What of a source a scan covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
    /// Every file of the source.
    Everything,
    /// The files a diff changes, and the untracked files.
    Changes(Changes),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changes {
    pub diff: Diff,
    pub untracked: Vec<SourcePath>,
}

#[derive(Debug, Clone)]
pub struct Scanned {
    pub states: Vec<State>,
    pub rule_sets: BTreeMap<PathBuf, RuleSet>,
    /// The files the scope admits that are not UTF-8 text, so no rule set reviewed.
    pub not_text: Vec<SourcePath>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reviewed {
    pub findings: Vec<Finding>,
    pub failures: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("{0}")]
    Jev(String),
    #[error(transparent)]
    Source(#[from] Error),
}

enum PathFilter {
    Any,
    Only(Spec),
}

impl PathFilter {
    fn new(patterns: &[Pattern]) -> Result<PathFilter, Error> {
        if patterns.is_empty() {
            Ok(PathFilter::Any)
        } else {
            Ok(PathFilter::Only(Spec::from_lines(
                patterns.iter().map(Pattern::as_str),
            )?))
        }
    }

    fn admits(&self, path: &SourcePath) -> bool {
        match self {
            PathFilter::Any => true,
            PathFilter::Only(spec) => spec.check(path) == Check::Included,
        }
    }
}

struct Condition {
    languages: Vec<Language>,
    patterns: PathFilter,
    exists: Vec<Spec>,
}

impl Condition {
    fn matches(&self, file: &File) -> bool {
        let language =
            self.languages.is_empty() || file.languages.iter().any(|l| self.languages.contains(l));
        language && self.patterns.admits(&file.path)
    }
}

struct SetConditions {
    path: PathBuf,
    conditions: Vec<Condition>,
}

fn yaml_files(directory: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut found = Vec::new();
    for entry in ignore::WalkBuilder::new(directory)
        .standard_filters(false)
        .build()
    {
        let entry = entry?;
        let is_yaml = entry
            .path()
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml"));
        if entry.depth() > 0 && is_yaml {
            found.push(entry.into_path());
        }
    }
    found.sort_by(|a, b| a.components().cmp(b.components()));
    Ok(found)
}

/// Every rule set file in `directories`, in order, each once.
pub fn read_rule_files(directories: &[PathBuf]) -> Result<Vec<RuleFile>, ScanError> {
    let mut files = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for directory in directories {
        let directory = std::fs::canonicalize(directory).map_err(|e| {
            ScanError::Jev(format!("rule sets directory {}: {e}", directory.display()))
        })?;
        if !directory.is_dir() {
            return Err(ScanError::Jev(format!(
                "rule sets directory {} is not a directory",
                directory.display()
            )));
        }
        for path in yaml_files(&directory)? {
            if seen.insert(path.clone()) {
                files.push(RuleFile::read(&path).map_err(|e| ScanError::Jev(format!("{e:#}")))?);
            }
        }
    }
    Ok(files)
}

/// The rule sets of `files`, in their order.
pub fn parse_rule_files(files: &[RuleFile]) -> Result<Vec<(PathBuf, RuleSet)>, ScanError> {
    files
        .iter()
        .map(|file| {
            let set = file.parse().map_err(|e| ScanError::Jev(format!("{e:#}")))?;
            Ok((file.path.clone(), set))
        })
        .collect()
}

fn set_conditions(rule_sets: &[(PathBuf, RuleSet)]) -> Result<Vec<SetConditions>, ScanError> {
    let mut sets: Vec<SetConditions> = Vec::new();
    for (path, set) in rule_sets {
        let Conditions::Given(when) = &set.when else {
            continue;
        };
        {
            let conditions = when
                .iter()
                .map(|w| {
                    Ok(Condition {
                        languages: w.language.clone(),
                        patterns: PathFilter::new(&w.matches)?,
                        exists: w
                            .exists
                            .iter()
                            .map(|pattern| Spec::from_lines([pattern.as_str()]))
                            .collect::<Result<_, Error>>()?,
                    })
                })
                .collect::<Result<_, Error>>()
                .with_context(|| path.display().to_string())?;
            sets.push(SetConditions {
                path: path.clone(),
                conditions,
            });
        }
    }
    Ok(sets)
}

fn sets_in(sets: Vec<SetConditions>, source: &impl Source) -> Result<Vec<SetConditions>, Error> {
    let mut found = Vec::new();
    for set in sets {
        let mut conditions = Vec::new();
        for condition in set.conditions {
            if source.exists(&condition.exists)? {
                conditions.push(condition);
            }
        }
        if !conditions.is_empty() {
            found.push(SetConditions {
                path: set.path,
                conditions,
            });
        }
    }
    Ok(found)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct File {
    path: SourcePath,
    languages: BTreeSet<Language>,
}

fn touched_ranges(language: Language, text: &str, file_diff: &FileDiff) -> Syntax<Vec<LineRange>> {
    let after = match languages::ranges(language, text.as_bytes()) {
        Syntax::Valid(ranges) => ranges,
        Syntax::Invalid => return Syntax::Invalid,
    };
    let text_lines = text.lines().collect::<Vec<_>>();
    let mut old_text: Vec<u8> = Vec::new();
    let mut old_lines: usize = 0;
    let mut new_line_of_old: HashMap<NonZeroUsize, NonZeroUsize> = HashMap::new();
    let mut push_old = |old_text: &mut Vec<u8>, line: &[u8]| -> NonZeroUsize {
        old_text.extend_from_slice(line);
        old_text.push(b'\n');
        let number = NonZeroUsize::MIN.saturating_add(old_lines);
        old_lines += 1;
        number
    };
    let mut touched: HashSet<NonZeroUsize> = HashSet::new();
    let mut next_new = NonZeroUsize::MIN;
    for hunk in file_diff.hunks.iter() {
        if let Some(new) = hunk.new {
            while next_new < new.start() {
                let old = push_old(&mut old_text, text_lines[next_new.get() - 1].as_bytes());
                new_line_of_old.insert(old, next_new);
                next_new = next_new
                    .checked_add(1)
                    .expect("a line number fits in usize");
            }
        }
        for line in hunk.lines.iter() {
            match line {
                Line::Unchanged(text) => {
                    let old = push_old(&mut old_text, text);
                    new_line_of_old.insert(old, next_new);
                    next_new = next_new
                        .checked_add(1)
                        .expect("a line number fits in usize");
                }
                Line::Added(_) => {
                    touched.insert(next_new);
                    next_new = next_new
                        .checked_add(1)
                        .expect("a line number fits in usize");
                }
                Line::Removed(text) => {
                    push_old(&mut old_text, text);
                }
            }
        }
    }
    while next_new.get() <= text_lines.len() {
        let old = push_old(&mut old_text, text_lines[next_new.get() - 1].as_bytes());
        new_line_of_old.insert(old, next_new);
        next_new = next_new
            .checked_add(1)
            .expect("a line number fits in usize");
    }

    let old_ranges = match languages::ranges(language, &old_text) {
        Syntax::Valid(ranges) => ranges,
        Syntax::Invalid => {
            tracing::info!(
                "{}: the old side does not parse as {language:?}, so every range counts as touched",
                file_diff.path
            );
            return Syntax::Valid(after);
        }
    };
    for range in old_ranges {
        if range
            .line_numbers()
            .any(|n| !new_line_of_old.contains_key(&n))
        {
            touched.extend(
                range
                    .line_numbers()
                    .filter_map(|n| new_line_of_old.get(&n).copied()),
            );
        }
    }
    Syntax::Valid(
        after
            .into_iter()
            .filter(|range| range.line_numbers().any(|n| touched.contains(&n)))
            .collect(),
    )
}

fn test_start(lines: &[&str], marker: TestMarker) -> Option<NonZeroUsize> {
    let TestMarker::Line(marker) = marker else {
        return None;
    };
    let row = lines.iter().position(|line| *line == marker)?;
    Some(NonZeroUsize::MIN.saturating_add(row))
}

fn language_states(
    file: &File,
    sets: &NonEmpty<PathBuf>,
    language: Language,
    text: &str,
    file_diff: Option<&FileDiff>,
) -> Vec<State> {
    let ranges = match file_diff {
        None => languages::ranges(language, text.as_bytes()),
        Some(file_diff) => touched_ranges(language, text, file_diff),
    };
    let ranges = match ranges {
        Syntax::Valid(ranges) => ranges,
        Syntax::Invalid => {
            tracing::info!(
                "{}: does not parse as {language:?}, so it has no {language:?} states",
                file.path
            );
            return Vec::new();
        }
    };
    let lines = text.lines().collect::<Vec<_>>();
    let tests = test_start(&lines, languages::test_marker(language));
    let mut states = Vec::new();
    for range in ranges {
        let range = match tests {
            Some(tests) => match range.before(tests) {
                Some(range) => range,
                None => continue,
            },
            None => range,
        };
        let part = &lines[range.start().get() - 1..range.end().get()];
        if part.iter().all(|line| line.trim().is_empty()) {
            continue;
        }
        states.push(State {
            file: file.path.to_string(),
            line_range: range,
            sets: sets.clone(),
            body: Body::Language {
                language,
                text: part.join("\n"),
            },
        });
    }
    states
}

fn header_side(range: Option<LineRange>, lines: usize) -> String {
    match range {
        Some(range) => format!("{},{lines}", range.start()),
        None => "0,0".to_string(),
    }
}

fn hunk_states(sets: &NonEmpty<PathBuf>, file_diff: &FileDiff) -> Vec<State> {
    let hunks = file_diff.hunks.iter().filter_map(|hunk| {
        let new = hunk.new?;
        let count = |side: fn(&Line) -> bool| hunk.lines.iter().filter(|line| side(line)).count();
        let old_lines = count(|line| matches!(line, Line::Unchanged(_) | Line::Removed(_)));
        let new_lines = count(|line| matches!(line, Line::Unchanged(_) | Line::Added(_)));
        let header = format!(
            "@@ -{} +{} @@ {}",
            header_side(hunk.old, old_lines),
            header_side(Some(new), new_lines),
            hunk.section
        );
        Some((
            new,
            DiffHunk {
                header: header.trim_end().to_string(),
                lines: hunk.lines.iter().map(Line::render).collect(),
            },
        ))
    });
    let Some(hunks) = NonEmpty::from_vec(hunks.collect()) else {
        return Vec::new();
    };
    let mut states: Vec<State> = hunks
        .iter()
        .map(|(line_range, hunk)| State {
            file: file_diff.path.to_string(),
            line_range: *line_range,
            sets: sets.clone(),
            body: Body::Hunk(hunk.clone()),
        })
        .collect();
    states.push(State {
        file: file_diff.path.to_string(),
        line_range: hunks.first().0.through(&hunks.last().0),
        sets: sets.clone(),
        body: Body::Hunks(hunks.map(|(_, hunk)| hunk.clone())),
    });
    states
}

fn states_of(
    file: &File,
    sets: &NonEmpty<PathBuf>,
    text: &str,
    file_diff: Option<&FileDiff>,
) -> Vec<State> {
    let mut states = vec![State {
        file: file.path.to_string(),
        line_range: LineRange::new(
            NonZeroUsize::MIN,
            NonZeroUsize::new(text.lines().count()).unwrap_or(NonZeroUsize::MIN),
        )
        .expect("a file ends at or after line 1"),
        sets: sets.clone(),
        body: Body::File {
            text: text.to_string(),
        },
    }];
    if let Some(file_diff) = file_diff {
        states.extend(hunk_states(sets, file_diff));
    }
    for language in &file.languages {
        states.extend(language_states(file, sets, *language, text, file_diff));
    }
    states
}

/// The files a scan reviews, each with the rule sets that select it.
pub struct Selection<'s, S: Source> {
    source: &'s S,
    rule_sets: BTreeMap<PathBuf, RuleSet>,
    files: BTreeMap<File, NonEmpty<PathBuf>>,
    not_text: Vec<SourcePath>,
}

impl<'s, S: Source> Selection<'s, S> {
    async fn new(
        rule_sets: &[(PathBuf, RuleSet)],
        source: &'s S,
        scope: &ScanScope,
        candidates: impl Iterator<Item = Result<SourcePath, Error>>,
    ) -> Result<Selection<'s, S>, ScanError> {
        let included = if scope.include.is_empty() {
            PathFilter::Any
        } else {
            PathFilter::Only(
                Spec::from_lines(scope.include.iter().map(String::as_str)).context("--include")?,
            )
        };
        let excluded =
            Spec::from_lines(scope.exclude.iter().map(String::as_str)).context("--exclude")?;
        let sets = sets_in(set_conditions(rule_sets)?, source)?;
        let rule_sets = rule_sets.iter().cloned().collect();
        let mut files = BTreeMap::new();
        let mut not_text = Vec::new();
        let detector = languages::Detector::default();
        for path in candidates {
            let path = path?;
            if !included.admits(&path) || excluded.check(&path) == Check::Included {
                continue;
            }
            let text = match source.read_text(&path).await {
                Ok(text) => text,
                Err(ReadTextError::NotUtf8(_)) => {
                    not_text.push(path);
                    continue;
                }
                Err(ReadTextError::Read(e)) => return Err(e.context(path.to_string()).into()),
            };
            let file = File {
                languages: detector.detect(&path, &text),
                path,
            };
            let selecting = sets
                .iter()
                .filter(|set| set.conditions.iter().any(|c| c.matches(&file)))
                .map(|set| set.path.clone())
                .collect();
            if let Some(selecting) = NonEmpty::from_vec(selecting) {
                files.insert(file, selecting);
            }
        }
        Ok(Selection {
            source,
            rule_sets,
            files,
            not_text,
        })
    }

    /// The source the files are selected from.
    #[must_use]
    pub fn source(&self) -> &'s S {
        self.source
    }

    /// Each selected file and the rule sets that select it.
    pub fn files(&self) -> impl Iterator<Item = (&SourcePath, &NonEmpty<PathBuf>)> {
        self.files.iter().map(|(file, sets)| (&file.path, sets))
    }

    /// The files the scope admits that are not UTF-8 text.
    #[must_use]
    pub fn not_text(&self) -> &[SourcePath] {
        &self.not_text
    }

    fn scanned(self, states: Vec<State>) -> Scanned {
        let named: HashSet<&PathBuf> = states.iter().flat_map(|s| s.sets.iter()).collect();
        let rule_sets = self
            .rule_sets
            .into_iter()
            .filter(|(path, _)| named.contains(path))
            .collect();
        Scanned {
            states,
            rule_sets,
            not_text: self.not_text,
        }
    }
}

/// The files of `source` that `coverage` covers.
fn candidates<'a, S: Source>(
    source: &'a S,
    coverage: &'a Coverage,
) -> Box<dyn Iterator<Item = Result<SourcePath, Error>> + 'a> {
    match coverage {
        Coverage::Everything => source.paths(),
        Coverage::Changes(changes) => Box::new(
            changes
                .diff
                .files
                .iter()
                .map(|file_diff| &file_diff.path)
                .chain(&changes.untracked)
                .cloned()
                .map(Ok),
        ),
    }
}

/// The files of `source` that `coverage` covers, `scope` admits and a rule set selects.
pub async fn select<'s, S: Source>(
    rule_sets: &[(PathBuf, RuleSet)],
    source: &'s S,
    scope: &ScanScope,
    coverage: &Coverage,
) -> Result<Selection<'s, S>, ScanError> {
    Selection::new(rule_sets, source, scope, candidates(source, coverage)).await
}

/// The states of every file of `run`, which `select` chose with `coverage`.
pub async fn scan<S: Source>(
    run: Selection<'_, S>,
    coverage: &Coverage,
) -> Result<Scanned, ScanError> {
    let changed: BTreeMap<&SourcePath, &FileDiff> = match coverage {
        Coverage::Everything => BTreeMap::new(),
        Coverage::Changes(changes) => changes
            .diff
            .files
            .iter()
            .map(|file_diff| (&file_diff.path, file_diff))
            .collect(),
    };
    let mut states = Vec::new();
    for (file, sets) in &run.files {
        let text = run
            .source
            .read_text(&file.path)
            .await
            .map_err(|e| Error::from(e).context(file.path.to_string()))?;
        // A file a diff covers without changing it is untracked, so the whole file is added.
        let added = match coverage {
            Coverage::Changes(_) if !changed.contains_key(&file.path) => {
                FileDiff::added(&file.path, &text)
            }
            _ => None,
        };
        let file_diff = changed.get(&file.path).copied().or(added.as_ref());
        states.extend(states_of(file, sets, &text, file_diff));
    }
    Ok(run.scanned(states))
}

/// The file name of the rule set at `path`.
pub fn file_name(path: &Path) -> Result<String, Error> {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| anyhow::anyhow!("{}: a rule set path has no file name", path.display()))
}

fn ask_failed(state: &State, message: &str) -> String {
    format!(
        "{}:{}-{} {}: {}",
        state.file,
        state.line_range.start(),
        state.line_range.end(),
        state.kind().as_ref(),
        message.trim()
    )
}

async fn ask_one(
    state: &State,
    rule_set: &RuleSet,
    client: &Client,
) -> Result<NoulAnswers, String> {
    let asked = async { client.ask(ask::questions(rule_set)?, state.render()).await };
    asked
        .await
        .map_err(|e| ask_failed(state, &format!("{e:#}")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Concurrency(NonZeroUsize);

impl Default for Concurrency {
    fn default() -> Concurrency {
        Concurrency(NonZeroUsize::new(8).expect("8 is positive"))
    }
}

impl std::fmt::Display for Concurrency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Concurrency {
    pub fn try_new(value: impl AsRef<std::ffi::OsStr>) -> Result<Concurrency, Error> {
        let value = value.as_ref();
        value
            .to_str()
            .and_then(|text| text.parse().ok())
            .map(Concurrency)
            .ok_or_else(|| anyhow::anyhow!("invalid value: {value:?}"))
    }

    #[must_use]
    pub fn get(self) -> usize {
        self.0.get()
    }

    #[must_use]
    pub fn non_zero(self) -> NonZeroUsize {
        self.0
    }
}

pub async fn review(
    scanned: &Scanned,
    client: &Client,
    concurrency: Concurrency,
) -> Result<Reviewed, ScanError> {
    let asked: Vec<(usize, &State, &PathBuf)> = scanned
        .states
        .iter()
        .enumerate()
        .flat_map(|(n, state)| state.sets.iter().map(move |set| (n, state, set)))
        .collect();
    let results: Vec<Result<NoulAnswers, String>> = futures::stream::iter(&asked)
        .map(|(_, state, set)| ask_one(state, &scanned.rule_sets[*set], client))
        .buffered(concurrency.get())
        .collect()
        .await;
    if !results.is_empty() && results.iter().all(Result::is_err) {
        let first = results[0].as_ref().err().cloned().unwrap_or_default();
        return Err(ScanError::Jev(format!(
            "every jev request failed; the first: {first}"
        )));
    }
    let mut found = Vec::new();
    let mut failures = Vec::new();
    let mut reported: HashSet<(usize, String)> = HashSet::new();
    for ((state_index, state, set), result) in asked.iter().zip(results) {
        let answers = match result {
            Err(message) => {
                failures.push(format!("{}: {message}", file_name(set)?));
                continue;
            }
            Ok(answers) => answers,
        };
        let rule_set = &scanned.rule_sets[*set];
        for (n, rule) in rule_set.rules.iter().enumerate() {
            let position = n + 1;
            let name = ask::question_name(position);
            let answer = answers
                .iter()
                .find(|a| a.question == name)
                .expect("the response has an answer for every question asked");
            if answer.probability < rule_set.error_threshold {
                continue;
            }
            if !reported.insert((*state_index, rule.flags.clone())) {
                continue;
            }
            found.push(Finding {
                file: FindingFile::try_new(state.file.clone())
                    .with_context(|| format!("a finding's file: {:?}", state.file))?,
                line_range: state.line_range,
                rule: RuleId::try_new(format!("{}#{position}", file_name(set)?))
                    .with_context(|| format!("a rule id of {}", set.display()))?,
                probability: Probability::try_new(
                    (answer.probability.into_inner() * 100.0).round() / 100.0,
                )
                .expect("a probability rounded to hundredths is from 0 to 1"),
                flags: rule.flags.clone(),
                violation: rule.bad.join(" "),
                accepted: rule.good.join(" "),
                state: state.kind(),
            });
        }
    }
    let on_lines: HashSet<(FindingFile, String)> = found
        .iter()
        .filter(|f| f.state.extent() == Extent::Lines)
        .map(|f| (f.file.clone(), f.flags.clone()))
        .collect();
    found.retain(|f| {
        f.state.extent() == Extent::Lines || !on_lines.contains(&(f.file.clone(), f.flags.clone()))
    });
    Ok(Reviewed {
        findings: found,
        failures,
    })
}
