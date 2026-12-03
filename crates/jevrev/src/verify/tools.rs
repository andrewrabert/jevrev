//! The verifying model's tools: reading the scanned source, and judging the review's findings.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use grep_printer::{StandardBuilder, SummaryBuilder, SummaryKind};
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder};
use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError};
use schemars::JsonSchema;

use crate::Error;
use crate::files::{ReadTextError, Source};
use crate::session::{JudgeError, Judgment, Session, Verdict};

/// The byte limit on a whole-file read_source and on grep_source's total output.
pub(crate) const MAX_BYTES: usize = 256 * 1024;

const COMPLETE: &str = "The review is complete. End your turn and reply with only \"Done\".";

/// The scanned source: each file's text, or none for a file that is not UTF-8 text, by its
/// path from the source's top.
pub struct Tree {
    files: BTreeMap<String, Option<String>>,
}

impl Tree {
    pub async fn read(source: &impl Source) -> Result<Tree, Error> {
        let mut files = BTreeMap::new();
        for path in source.paths() {
            let path = path?;
            let text = match source.read_text(&path).await {
                Ok(text) => Some(text),
                Err(ReadTextError::NotUtf8(_)) => None,
                Err(ReadTextError::Read(e)) => return Err(e.context(path.to_string())),
            };
            files.insert(path.to_str().to_string(), text);
        }
        Ok(Tree { files })
    }

    #[cfg(test)]
    pub fn from_files<'a>(files: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> Tree {
        Tree {
            files: files
                .into_iter()
                .map(|(path, text)| (path.to_string(), text.map(String::from)))
                .collect(),
        }
    }

    /// The files under `dir`, a file or directory; all of them for the top itself.
    fn under<'t>(
        &'t self,
        dir: &'t TreePath,
    ) -> impl Iterator<Item = (&'t str, Option<&'t str>)> + 't {
        self.files
            .iter()
            .filter(move |(path, _)| Path::new(path.as_str()).starts_with(dir.as_path()))
            .map(|(path, text)| (path.as_str(), text.as_deref()))
    }
}

/// A path the model gave, parsed as a path from the source's top: "/", "." and empty
/// components, which name the top, are dropped; ".." is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TreePath(String);

impl TreePath {
    /// `path`, or the top when there is none.
    fn parse(path: Option<&str>) -> Result<TreePath, ToolExecutionError> {
        let given = path.unwrap_or("").trim();
        let mut parts = Vec::new();
        for component in Path::new(given).components() {
            match component {
                Component::Normal(part) => parts.push(part.to_str().ok_or_else(|| {
                    ToolExecutionError::invalid_args(format!("{given}: not UTF-8"))
                })?),
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir | Component::Prefix(_) => {
                    return Err(ToolExecutionError::invalid_args(format!(
                        "{given}: not a path in the scanned source"
                    )));
                }
            }
        }
        Ok(TreePath(parts.join("/")))
    }

    fn as_str(&self) -> &str {
        &self.0
    }

    fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }
}

fn parameters<T: JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T)).expect("a schema serializes")
}

fn read_only() -> ToolAnnotations {
    ToolAnnotations::default().with_read_only(true)
}

pub struct ReadSource {
    tree: Arc<Tree>,
}

impl ReadSource {
    pub fn new(tree: Arc<Tree>) -> ReadSource {
        ReadSource { tree }
    }
}

#[derive(serde::Deserialize, JsonSchema)]
pub struct ReadArgs {
    /// The file's path from the scanned source's top, such as src/main.rs
    file_path: String,
    /// The first line to read, from 1
    offset: Option<usize>,
    /// The most lines to read
    limit: Option<usize>,
}

impl Tool for ReadSource {
    const NAME: &'static str = "read_source";
    type Args = ReadArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Read a text file of the scanned source with numbered lines. Use offset and limit to \
         select a range of lines."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        parameters::<ReadArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        read_only()
    }

    async fn call(
        &self,
        _: &mut ToolContext,
        args: ReadArgs,
    ) -> Result<String, ToolExecutionError> {
        read(&self.tree, &args)
    }
}

fn read(tree: &Tree, args: &ReadArgs) -> Result<String, ToolExecutionError> {
    if args.offset == Some(0) {
        return Err(ToolExecutionError::invalid_args(
            "offset: line numbers start at 1",
        ));
    }
    let path = TreePath::parse(Some(&args.file_path))?;
    let text = match tree.files.get(path.as_str()) {
        Some(Some(text)) => text,
        Some(None) => {
            return Err(ToolExecutionError::invalid_args(
                "The file is not UTF-8 text.",
            ));
        }
        None if tree.under(&path).next().is_some() => {
            return Err(ToolExecutionError::invalid_args(
                "Illegal operation on a directory.",
            ));
        }
        None => return Err(ToolExecutionError::not_found("File does not exist.")),
    };
    if text.is_empty() {
        return Ok("File exists but has empty contents.".to_string());
    }
    if matches!(args.offset, None | Some(1)) && args.limit.is_none() && text.len() > MAX_BYTES {
        return Err(ToolExecutionError::invalid_args(format!(
            "File content ({:.1}KB) exceeds maximum allowed size ({}KB). Use offset and limit to \
             read specific portions of the file.",
            text.len() as f64 / 1024.0,
            MAX_BYTES / 1024
        )));
    }
    let start = args.offset.unwrap_or(1) - 1;
    let lines = text
        .lines()
        .enumerate()
        .skip(start)
        .take(args.limit.unwrap_or(usize::MAX))
        .map(|(n, line)| format!("{:>6}\t{line}", n + 1))
        .collect::<Vec<_>>();
    Ok(lines.join("\n"))
}

pub struct GrepSource {
    tree: Arc<Tree>,
}

impl GrepSource {
    pub fn new(tree: Arc<Tree>) -> GrepSource {
        GrepSource { tree }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    /// Matching lines
    Content,
    /// The paths of files with a match
    #[default]
    FilesWithMatches,
    /// Each file's count of matching lines
    Count,
}

#[derive(serde::Deserialize, JsonSchema)]
pub struct GrepArgs {
    /// A regular expression, in ripgrep's syntax
    pattern: String,
    /// A file or directory to search, from the scanned source's top [default: all of it]
    path: Option<String>,
    /// Search only files whose paths match this glob, such as "*.rs"
    glob: Option<String>,
    /// What to return [default: files_with_matches]
    output_mode: Option<OutputMode>,
    /// Match case-insensitively
    #[serde(rename = "-i", default)]
    case_insensitive: bool,
    /// With content: number lines [default: true]
    #[serde(rename = "-n")]
    line_number: Option<bool>,
    /// With content: lines to show after each match
    #[serde(rename = "-A")]
    after: Option<usize>,
    /// With content: lines to show before each match
    #[serde(rename = "-B")]
    before: Option<usize>,
    /// With content: lines to show before and after each match
    #[serde(rename = "-C")]
    context: Option<usize>,
    /// Return only the first N lines
    head_limit: Option<usize>,
}

impl Tool for GrepSource {
    const NAME: &'static str = "grep_source";
    type Args = GrepArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Search the files of the scanned source with ripgrep's regular expressions. Output is \
         the paths of the files that match (default), the matching lines, or each file's count \
         of them."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        parameters::<GrepArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        read_only()
    }

    async fn call(
        &self,
        _: &mut ToolContext,
        args: GrepArgs,
    ) -> Result<String, ToolExecutionError> {
        grep(&self.tree, &args)
    }
}

/// A glob filter on paths: on the whole path when the pattern has a "/", else on the file name,
/// as ripgrep's --glob matches.
struct PathGlob {
    matcher: globset::GlobMatcher,
    whole_path: bool,
}

impl PathGlob {
    fn new(pattern: &str) -> Result<PathGlob, ToolExecutionError> {
        let glob = globset::GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            .map_err(|e| ToolExecutionError::invalid_args(format!("glob: {e}")))?;
        Ok(PathGlob {
            matcher: glob.compile_matcher(),
            whole_path: pattern.contains('/'),
        })
    }

    /// Whether `path`, a path from the source's top, matches.
    fn matches(&self, path: &Path) -> bool {
        if self.whole_path {
            self.matcher.is_match(path)
        } else {
            path.file_name()
                .is_some_and(|name| self.matcher.is_match(name))
        }
    }
}

fn grep(tree: &Tree, args: &GrepArgs) -> Result<String, ToolExecutionError> {
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(args.case_insensitive)
        .build(&args.pattern)
        .map_err(|e| ToolExecutionError::invalid_args(format!("pattern: {e}")))?;
    let glob = args.glob.as_deref().map(PathGlob::new).transpose()?;
    let dir = TreePath::parse(args.path.as_deref())?;
    let selected = tree.under(&dir).filter(|(path, _)| {
        glob.as_ref()
            .is_none_or(|glob| glob.matches(Path::new(path)))
    });
    let (texts, not_text): (Vec<_>, Vec<_>) = selected.partition(|(_, text)| text.is_some());
    let not_text: Vec<&str> = not_text.into_iter().map(|(path, _)| path).collect();
    let files = texts
        .into_iter()
        .filter_map(|(path, text)| Some((path, text?)));
    let failed = |e: std::io::Error| ToolExecutionError::other(e.to_string());
    let mode = args.output_mode.unwrap_or_default();
    let mut searcher = SearcherBuilder::new();
    searcher.binary_detection(BinaryDetection::quit(b'\x00'));
    let output = match mode {
        OutputMode::Content => {
            let line_number = args.line_number.unwrap_or(true);
            searcher
                .line_number(line_number)
                .before_context(args.before.or(args.context).unwrap_or(0))
                .after_context(args.after.or(args.context).unwrap_or(0));
            let mut searcher: Searcher = searcher.build();
            let mut printer = StandardBuilder::new().build_no_color(Vec::new());
            for (path, text) in files {
                searcher
                    .search_slice(
                        &matcher,
                        text.as_bytes(),
                        printer.sink_with_path(&matcher, path),
                    )
                    .map_err(failed)?;
            }
            printer.into_inner().into_inner()
        }
        OutputMode::FilesWithMatches | OutputMode::Count => {
            let kind = if mode == OutputMode::Count {
                SummaryKind::Count
            } else {
                SummaryKind::PathWithMatch
            };
            let mut searcher: Searcher = searcher.build();
            let mut printer = SummaryBuilder::new().kind(kind).build_no_color(Vec::new());
            for (path, text) in files {
                searcher
                    .search_slice(
                        &matcher,
                        text.as_bytes(),
                        printer.sink_with_path(&matcher, path),
                    )
                    .map_err(failed)?;
            }
            printer.into_inner().into_inner()
        }
    };
    let output = String::from_utf8_lossy(&output);
    let mut lines: Vec<&str> = output.lines().collect();
    if let Some(limit) = args.head_limit.filter(|limit| *limit > 0) {
        lines.truncate(limit);
    }
    let found = if lines.is_empty() {
        "No matches found".to_string()
    } else {
        capped(lines.join("\n"))
    };
    Ok(match not_text.as_slice() {
        [] => found,
        paths => format!(
            "{found}\n(not searched, not UTF-8 text: {})",
            paths.join(", ")
        ),
    })
}

/// `text`, cut to MAX_BYTES at a line's end, with a note when it is cut.
fn capped(text: String) -> String {
    if text.len() <= MAX_BYTES {
        return text;
    }
    let end = text[..MAX_BYTES].rfind('\n').unwrap_or(0);
    format!(
        "{}\n(output cut at {}KB; narrow the search)",
        &text[..end],
        MAX_BYTES / 1024
    )
}

pub struct GlobSource {
    tree: Arc<Tree>,
}

impl GlobSource {
    pub fn new(tree: Arc<Tree>) -> GlobSource {
        GlobSource { tree }
    }
}

#[derive(serde::Deserialize, JsonSchema)]
pub struct GlobArgs {
    /// A glob pattern, such as "**/*.rs"
    pattern: String,
    /// The directory to match from, from the scanned source's top [default: its top]
    path: Option<String>,
}

impl Tool for GlobSource {
    const NAME: &'static str = "glob_source";
    type Args = GlobArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "List the files of the scanned source whose paths, from path, match a glob pattern, \
         such as \"**/*.rs\"."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        parameters::<GlobArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        read_only()
    }

    async fn call(
        &self,
        _: &mut ToolContext,
        args: GlobArgs,
    ) -> Result<String, ToolExecutionError> {
        glob(&self.tree, &args)
    }
}

fn glob(tree: &Tree, args: &GlobArgs) -> Result<String, ToolExecutionError> {
    let matcher = globset::GlobBuilder::new(&args.pattern)
        .literal_separator(true)
        .build()
        .map_err(|e| ToolExecutionError::invalid_args(format!("pattern: {e}")))?
        .compile_matcher();
    let dir = TreePath::parse(args.path.as_deref())?;
    let found: Vec<&str> = tree
        .under(&dir)
        .map(|(path, _)| path)
        .filter(|path| {
            Path::new(path)
                .strip_prefix(dir.as_path())
                .is_ok_and(|relative| matcher.is_match(relative))
        })
        .collect();
    if found.is_empty() {
        return Ok("No files found".to_string());
    }
    Ok(capped(found.join("\n")))
}

/// The review the model judges: its session, and whether the model finished it.
pub struct Judging {
    session: Session,
    finished: AtomicBool,
}

impl Judging {
    pub fn new(session: Session) -> Judging {
        Judging {
            session,
            finished: AtomicBool::new(false),
        }
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    fn ensure_open(&self) -> Result<(), ToolExecutionError> {
        if self.is_finished() {
            return Err(ToolExecutionError::refused(COMPLETE));
        }
        Ok(())
    }

    fn judge(&self, verdict: Verdict, args: VerdictArgs) -> Result<String, ToolExecutionError> {
        self.ensure_open()?;
        if args.reason.trim().is_empty() {
            return Err(ToolExecutionError::invalid_args(
                "reason must be a non-empty string.",
            ));
        }
        let index = args.index.get();
        let judgment = Judgment {
            verdict,
            reason: args.reason,
        };
        self.session.judge(index, &judgment).map_err(|e| match e {
            JudgeError::Store(e) => ToolExecutionError::other(format!("{e:#}")),
            e => ToolExecutionError::invalid_args(e.to_string()),
        })?;
        Ok(format!("Finding {index} {verdict}"))
    }

    fn finish(&self) -> Result<String, ToolExecutionError> {
        self.ensure_open()?;
        let Some((_, review)) = self
            .session
            .review()
            .map_err(|e| ToolExecutionError::other(format!("{e:#}")))?
        else {
            return Err(ToolExecutionError::other("The session holds no findings."));
        };
        let pending: Vec<String> = review
            .findings
            .iter()
            .filter(|f| f.judgment.is_none())
            .map(|f| f.index.to_string())
            .collect();
        if !pending.is_empty() {
            return Err(ToolExecutionError::invalid_args(format!(
                "Findings without a verdict: {}",
                pending.join(", ")
            )));
        }
        self.finished.store(true, Ordering::SeqCst);
        Ok(COMPLETE.to_string())
    }
}

#[derive(serde::Deserialize, JsonSchema)]
pub struct VerdictArgs {
    /// The finding's index
    index: NonZeroU64,
    /// One sentence on why
    reason: String,
}

#[derive(serde::Deserialize, JsonSchema)]
pub struct FinishArgs {}

macro_rules! judging_tool {
    ($tool:ident, $name:literal, $description:literal, $args:ty, |$judging:ident, $call_args:ident| $call:expr) => {
        pub struct $tool {
            judging: Arc<Judging>,
        }

        impl $tool {
            pub fn new(judging: Arc<Judging>) -> $tool {
                $tool { judging }
            }
        }

        impl Tool for $tool {
            const NAME: &'static str = $name;
            type Args = $args;
            type Output = String;
            type Error = ToolExecutionError;

            fn description(&self) -> String {
                $description.to_string()
            }

            fn parameters(&self) -> serde_json::Value {
                parameters::<$args>()
            }

            async fn call(
                &self,
                _: &mut ToolContext,
                $call_args: $args,
            ) -> Result<String, ToolExecutionError> {
                let $judging = &self.judging;
                $call
            }
        }
    };
}

judging_tool!(
    ConfirmFinding,
    "confirm_finding",
    "Confirm a finding: its lines break the rule. The reason is one sentence on how the lines \
     match the violation.",
    VerdictArgs,
    |judging, args| judging.judge(Verdict::Confirmed, args)
);

judging_tool!(
    RejectFinding,
    "reject_finding",
    "Reject a finding: its lines do not break the rule. The reason is one sentence on why.",
    VerdictArgs,
    |judging, args| judging.judge(Verdict::Rejected, args)
);

judging_tool!(
    FinishReview,
    "finish",
    "Finish the review, once every finding is confirmed or rejected.",
    FinishArgs,
    |judging, _args| judging.finish()
);

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Tree {
        Tree::from_files([
            ("README.md", Some("# Example\nSee src.\n")),
            (
                "src/main.rs",
                Some("fn main() {\n    run();\n}\n\nfn run() {}\n"),
            ),
            ("src/lib/util.rs", Some("pub fn Run() {}\n")),
            ("image.png", None),
        ])
    }

    fn grep_args(pattern: &str) -> GrepArgs {
        GrepArgs {
            pattern: pattern.to_string(),
            path: None,
            glob: None,
            output_mode: None,
            case_insensitive: false,
            line_number: None,
            after: None,
            before: None,
            context: None,
            head_limit: None,
        }
    }

    fn read_args(path: &str, offset: Option<usize>, limit: Option<usize>) -> ReadArgs {
        ReadArgs {
            file_path: path.to_string(),
            offset,
            limit,
        }
    }

    #[test]
    fn read_numbers_the_lines_it_selects() {
        let tree = tree();
        assert_eq!(
            read(&tree, &read_args("/src/main.rs", Some(2), Some(2))).unwrap(),
            "     2\t    run();\n     3\t}"
        );
        assert_eq!(
            read(&tree, &read_args("./README.md", None, None)).unwrap(),
            "     1\t# Example\n     2\tSee src."
        );
    }

    #[test]
    fn read_refuses_directories_missing_files_binary_files_and_offset_0() {
        let tree = tree();
        let message = |args| read(&tree, &args).unwrap_err().message().to_string();
        assert_eq!(
            message(read_args("src", None, None)),
            "Illegal operation on a directory."
        );
        assert_eq!(
            message(read_args("nope.rs", None, None)),
            "File does not exist."
        );
        assert_eq!(
            message(read_args("image.png", None, None)),
            "The file is not UTF-8 text."
        );
        assert_eq!(
            message(read_args("README.md", Some(0), None)),
            "offset: line numbers start at 1"
        );
    }

    #[test]
    fn grep_lists_files_counts_and_prints_matching_lines() {
        let tree = tree();
        let mut args = grep_args("run");
        args.path = Some("src".to_string());
        assert_eq!(grep(&tree, &args).unwrap(), "src/main.rs");
        args.case_insensitive = true;
        assert_eq!(grep(&tree, &args).unwrap(), "src/lib/util.rs\nsrc/main.rs");
        args.output_mode = Some(OutputMode::Count);
        assert_eq!(
            grep(&tree, &args).unwrap(),
            "src/lib/util.rs:1\nsrc/main.rs:2"
        );
        let mut args = grep_args("run\\(\\);");
        args.path = Some("src".to_string());
        args.output_mode = Some(OutputMode::Content);
        args.context = Some(1);
        assert_eq!(
            grep(&tree, &args).unwrap(),
            "src/main.rs-1-fn main() {\nsrc/main.rs:2:    run();\nsrc/main.rs-3-}"
        );
    }

    #[test]
    fn grep_narrows_by_path_glob_and_head_limit() {
        let tree = tree();
        let mut args = grep_args("(?i)run");
        args.path = Some("src/lib".to_string());
        assert_eq!(grep(&tree, &args).unwrap(), "src/lib/util.rs");
        let mut args = grep_args(".");
        args.glob = Some("*.md".to_string());
        assert_eq!(grep(&tree, &args).unwrap(), "README.md");
        let mut args = grep_args(".");
        args.head_limit = Some(1);
        assert_eq!(
            grep(&tree, &args).unwrap(),
            "README.md\n(not searched, not UTF-8 text: image.png)"
        );
        assert_eq!(
            grep(&tree, &grep_args("absent")).unwrap(),
            "No matches found\n(not searched, not UTF-8 text: image.png)"
        );
        assert!(grep(&tree, &grep_args("(")).is_err());
    }

    #[test]
    fn glob_matches_paths_from_its_directory() {
        let tree = tree();
        let args = |pattern: &str, path: Option<&str>| GlobArgs {
            pattern: pattern.to_string(),
            path: path.map(String::from),
        };
        assert_eq!(
            glob(&tree, &args("**/*.rs", None)).unwrap(),
            "src/lib/util.rs\nsrc/main.rs"
        );
        assert_eq!(glob(&tree, &args("*.rs", None)).unwrap(), "No files found");
        assert_eq!(
            glob(&tree, &args("*.rs", Some("src"))).unwrap(),
            "src/main.rs"
        );
    }

    #[test]
    fn paths_parse_from_the_top_and_refuse_parents() {
        for given in [None, Some(""), Some("."), Some("/"), Some("./"), Some(" ")] {
            assert_eq!(TreePath::parse(given).unwrap().as_str(), "", "{given:?}");
        }
        assert_eq!(
            TreePath::parse(Some("/src//lib/./")).unwrap().as_str(),
            "src/lib"
        );
        assert!(TreePath::parse(Some("../etc")).is_err());
        assert!(TreePath::parse(Some("src/../..")).is_err());
    }

    #[test]
    fn grep_names_the_files_it_could_not_search() {
        let tree = tree();
        let mut args = grep_args("x");
        args.glob = Some("*.png".to_string());
        assert_eq!(
            grep(&tree, &args).unwrap(),
            "No matches found\n(not searched, not UTF-8 text: image.png)"
        );
        args.glob = Some("*.md".to_string());
        assert_eq!(grep(&tree, &args).unwrap(), "README.md");
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_fails_the_tree() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("a.txt"), "a\n").unwrap();
        let disk = crate::disk::Disk::Directory {
            root: directory.path().to_path_buf(),
            ignore: crate::disk::IgnoreFiles::Off,
        };
        assert!(Tree::read(&disk).await.is_ok());
        use std::os::unix::fs::PermissionsExt as _;
        let unreadable = std::fs::Permissions::from_mode(0o000);
        std::fs::set_permissions(directory.path().join("a.txt"), unreadable).unwrap();
        assert!(Tree::read(&disk).await.is_err());
    }

    #[test]
    fn tool_schemas_name_the_plugin_arguments() {
        let schema = parameters::<GrepArgs>();
        let properties = schema["properties"].as_object().unwrap();
        for name in [
            "pattern",
            "path",
            "glob",
            "output_mode",
            "-i",
            "-n",
            "-A",
            "-B",
            "-C",
            "head_limit",
        ] {
            assert!(properties.contains_key(name), "{name}: {schema}");
        }
        assert_eq!(schema["required"], serde_json::json!(["pattern"]));
        let schema = parameters::<VerdictArgs>();
        assert_eq!(schema["properties"]["index"]["minimum"], 1);
    }
}
