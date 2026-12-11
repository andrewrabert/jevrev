use anyhow::{Context, anyhow, bail};
use std::ffi::OsString;
use std::io::Write;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::builder::{OsStringValueParser, TypedValueParser};
use clap::{Parser, ValueEnum};
use jevrev_github::api;
use jevrev_github::credentials::Token;
use jevrev_github::pull_request::GithubPullRequest;
use jevrev_github::repo::{GithubHost, GithubRepo, GithubRepoName};
use strum::VariantArray;

use crate::agent::{self, Agent};
use crate::decision::{
    self,
    api::{ApiKey, BaseUrl, Model, Probability, Timeout},
    cache::{Cache, CacheFile},
};
use crate::disk::{Disk, IgnoreFiles};
use crate::files::{self, ReadTextError};
use crate::git_files::{self, GitFiles};
use crate::github_fetch as fetch;
use crate::gitignore::Spec;
use crate::languages::{self, TestMarker};
use crate::lines::LineRange;
use crate::rules::{Language, Rule, RuleSet, When};
use crate::scan::{self, Concurrency, Coverage, FindingFile, RuleId, ScanError, ScanScope};
use crate::session::{
    AgentModel, Finding, GitRequest, GitSource, GithubRequest, GithubSelection, Header, Judgment,
    LocalSelection, Request, Resolved, Review, SavedSource, Session, SessionId, Sessions, Source,
    Stage, Verdict,
};
use crate::source_path::SourcePath;
use crate::state::StateKind;
use crate::templates::Templates;
use crate::{APP_NAME, Error, output};
use jevrev_git::{
    DiffBase, DiffRange, GitDiff, GitDiffSpec, GitDiffToDisk, GitObjectId, GitRepo, GitRev,
    GitRevision, Pack, PackedCommits, RepoPath, ResolvedDiff, WorkingTreePack,
};

const EXIT_CLEAN: u8 = 0;
const EXIT_FINDINGS: u8 = 1;
const EXIT_ERROR: u8 = 2;

const ENV_FILE: &str = "JEVREV_ENV_FILE";
const RULES: &str = "JEVREV_RULES";
const API_KEY: &str = "TYPESAFE_API_KEY";
const BASE_URL: &str = "TYPESAFE_BASE_URL";
const DECISION_MODEL: &str = "TYPESAFE_DEFAULT_MODEL";
const TIMEOUT: &str = "TYPESAFE_TIMEOUT";
const CONCURRENCY: &str = "JEVREV_CONCURRENCY";
const CACHE: &str = "JEVREV_CACHE";
const GITHUB_HOST: &str = "GITHUB_HOST";
const GITHUB_TOKEN: &str = "GITHUB_TOKEN";
const AGENT_MODEL: &str = "JEVREV_AGENT_MODEL";

const SCAN: &str = "scan";
const SCAN_GIT: &str = "scan-git";
const SCAN_GITHUB: &str = "scan-github";
const RESUME: &str = "resume";
const SESSIONS: &str = "sessions";
const SHOW: &str = "show";
const AUTH: &str = "auth";
const DOCS: &str = "docs";

/// A command's name, which reads as the command that prints its contract, such as
/// `jevrev scan-git --help`.
struct Help(&'static str);

impl std::fmt::Display for Help {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {} --help", crate::APP_NAME, self.0)
    }
}

fn after_help() -> String {
    let name = crate::APP_NAME;
    let commands = [
        SCAN,
        SCAN_GIT,
        SCAN_GITHUB,
        RESUME,
        SESSIONS,
        SHOW,
        AUTH,
        DOCS,
    ]
    .map(|command| format!("  {}\n", Help(command)))
    .concat();
    let topics = Topic::listing();
    let (environment, sessions) = (Topic::Environment, Topic::Sessions);
    format!(
        "\
EACH COMMAND IN FULL:
  `{name} COMMAND --help` is that command's whole contract: its options with their
  environment variables and fallbacks, what it reads, what it writes to stdout and
  stderr, and its exit statuses.
{commands}
REFERENCE:
  `{name} {DOCS}` lists the reference topics, and `{name} {DOCS} TOPIC` prints one. They
  hold the concepts no single command owns:
{topics}
SESSIONS:
  Every scan starts a session and prints its id on stderr, so a scan that fails or is
  stopped goes on where it stopped with `{name} {RESUME} --session ID`. See
  `{sessions}`.

ENVIRONMENT:
  Every [env: NAME] a flag shows is read when the flag is not given. --env-file or
  {ENV_FILE} names a dotenv file of those variables. See `{environment}`.

EXIT STATUS:
  {EXIT_CLEAN}  No confirmed findings, or --exit-zero; or the command does not scan
  {EXIT_FINDINGS}  Confirmed findings
  {EXIT_ERROR}  Any error, a usage error included"
    )
}

/// The contract every command that runs a session shares, after `reads`, what the command
/// alone reads.
fn run_contract(reads: &str) -> String {
    let name = crate::APP_NAME;
    let (rule_sets, selection, states, findings, sessions, environment, agent) = (
        Topic::RuleSets,
        Topic::Selection,
        Topic::States,
        Topic::Findings,
        Topic::Sessions,
        Topic::Environment,
        Topic::Agent,
    );
    format!(
        "\
READS:
{reads}
  The rule sets; see `{rule_sets}`. Which files they review is in `{selection}`,
  and what of each file is asked about in `{states}`.
  The environment and the env file, for every flag not given; see `{environment}`.
  The TypeSafe API, with --api-key, and the agent model's vendor; see `{agent}`.
  Never stdin.

WRITES:
  The session, and nothing in the code it reads; see `{sessions}`.
  The --cache file, when given.

STDOUT:
  The review in --format: the confirmed findings, or with --skip-agent every finding
  without a rejection. The formats are in `{findings}`.

STDERR:
  `session ID`, first. The log, at --log-level and above. On failure, a line
  `error: ...` that names the session and the command that resumes it.

EXIT STATUS:
  {EXIT_CLEAN}  No finding is printed, or --exit-zero
  {EXIT_FINDINGS}  A finding is printed
  {EXIT_ERROR}  Any error, a usage error included; `{name} {RESUME} --session ID` goes on where a
     started session stopped"
    )
}

/// The contract of a command that starts a session: a scan.
fn scan_contract(reads: &str) -> String {
    format!(
        "{}

WITH --show-selection:
  Stdout is instead one line per file the scan would review, as the file, two spaces,
  and the file names of the rule sets that select it; then the files left out as not
  UTF-8 text. No session is started, no key is read, and the exit status is {EXIT_CLEAN}.",
        run_contract(reads)
    )
}

fn scan_help() -> String {
    scan_contract(
        "  PATH: a file, or a directory's regular files; symlinks are not followed.
  The ignore files, unless --no-ignore.",
    )
}

fn scan_git_help() -> String {
    scan_contract(
        "  The git repository's objects, read in memory; nothing is checked out and git is
  not run. With --diff REV, also the files on disk as git sees them: every tracked file,
  and the untracked files that .gitignore files, .git/info/exclude and core.excludesFile
  leave in. Every other selection reads committed files only.
  --checkout OUT is also written: the whole scanned tree, whatever --include, --exclude
  and the rule sets select.",
    )
}

fn scan_github_help() -> String {
    scan_contract(&format!(
        "  The GitHub API of --github-host, with --github-token: the commits the selection
  names, fetched at depth 1 and held in memory; no clone is made and git is not run.
  --pr N scans from the merge base of the pull request's target and head to its head.
  --checkout OUT is also written: the whole scanned tree, whatever --include, --exclude
  and the rule sets select.
  {GITHUB_TOKEN} and {GITHUB_HOST}, for their flags."
    ))
}

fn resume_help() -> String {
    let scans = [SCAN, SCAN_GIT, SCAN_GITHUB]
        .map(|command| format!("`{}`", Help(command)))
        .join(", ");
    run_contract(&format!(
        "  The session ID names: its rule sets, source, decision model and --include and
  --exclude patterns, as the scan that started it gave them; see {scans}.
  The files on disk again, as they are now, for a session of files on disk.
  GitHub, with --github-token, only while a {SCAN_GITHUB} session has not fetched its commits."
    ))
}

fn sessions_help() -> String {
    let name = crate::APP_NAME;
    let sessions = Topic::Sessions;
    format!(
        "\
READS:
  Every session; see `{sessions}` for where they are kept and what a stage is.

STDOUT:
  One line per session, oldest first, fields separated by two spaces:
    ID  START  STAGE  COMMAND  (AGENT MODEL)
  A session that cannot be read is its id and the error. ID is what
  `{name} {RESUME} --session ID` and `{name} {SHOW} --session ID` take.

STDERR:
  The log, and `error: ...` on failure.

EXIT STATUS:
  {EXIT_CLEAN}  Listed, even when there is no session
  {EXIT_ERROR}  Any error"
    )
}

fn show_help() -> String {
    let name = crate::APP_NAME;
    let (sessions, findings) = (Topic::Sessions, Topic::Findings);
    format!(
        "\
READS:
  The session ID names, even while it runs; `{name} {SESSIONS}` lists the ids. See
  `{sessions}`. Neither the decision model nor the agent is asked.

STDOUT:
  The session's review in --format, as its scan prints it; see `{findings}`. While
  findings wait for a verdict, the verdicts given so far; for a session last run with
  --skip-agent, also the findings without a verdict.

STDERR:
  The log, and `error: ...` on failure. A session whose scan has not finished is an
  error that names `{name} {RESUME} --session ID`.

EXIT STATUS:
  {EXIT_CLEAN}  Printed, with or without confirmed findings
  {EXIT_ERROR}  Any error"
    )
}

fn auth_help() -> String {
    let agent = Topic::Agent;
    format!(
        "\
The sign-in is used only by agent models of the chatgpt vendor; see `{agent}`.

READS AND WRITES:
  The sign-in file, readable by its owner alone; list prints its path. login and
  logout reach ChatGPT; login may open a browser.

STDOUT:
  login   `Signed in to ChatGPT.`
  logout  `Signed out of ChatGPT.` or `Not signed in to ChatGPT.`
  list    `Signed in to ChatGPT: FILE` or `Not signed in to ChatGPT.`, then a line for
          each access token variable that is set and used instead of the sign-in

STDERR:
  login's URL and device code. The log, and `error: ...` on failure.

EXIT STATUS:
  {EXIT_CLEAN}  Done, signed in or not
  {EXIT_ERROR}  Any error"
    )
}

fn docs_help() -> String {
    let name = crate::APP_NAME;
    let topics = Topic::listing();
    format!(
        "\
TOPICS:
{topics}
READS:
  Nothing but the user's data and configuration directories, to print their paths.

STDOUT:
  Without TOPIC, the topics above. With TOPIC, the topic's text. Each topic names the
  exact `{name} {DOCS} TOPIC` or `{name} COMMAND --help` that explains what it uses.

EXIT STATUS:
  {EXIT_CLEAN}  Printed
  {EXIT_ERROR}  Any error, an unknown TOPIC included"
    )
}

// The reference topics of `jevrev docs`: the concepts no single command's --help owns.
//
// Every name, default, path and example a topic prints is read from the code that
// implements it, and every pointer to another topic or command is a [`Topic`] or a
// [`Help`], so a topic cannot name what does not exist.

/// A reference topic; its doc comment is its line in the listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Topic {
    /// The rule set file format: where rule sets are read from, their keys, and rule ids
    RuleSets,
    /// Which files a scan reviews: selectors, languages, ignore files, --include and --exclude
    Selection,
    /// What of each reviewed file jev is asked about: file, hunk, hunks and language states
    States,
    /// What a finding is, how it gets a verdict, and the text, json and md output
    Findings,
    /// What a session keeps, where, its stages, and how a scan is resumed
    Sessions,
    /// Every environment variable, the env file, and which of flag, variable and file wins
    Environment,
    /// The agent that gives each finding a verdict: agent models, their keys, and ChatGPT sign-in
    Agent,
}

/// A topic reads as the command that prints it, such as `jevrev docs rule-sets`.
impl std::fmt::Display for Topic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = self
            .to_possible_value()
            .expect("no topic is skipped as a value");
        write!(f, "{APP_NAME} {} {}", DOCS, value.get_name())
    }
}

impl Topic {
    /// Every topic, one per line: the command that prints it, and what it holds.
    fn listing() -> String {
        let mut out = String::new();
        for topic in Topic::value_variants() {
            let value = topic
                .to_possible_value()
                .expect("no topic is skipped as a value");
            let about = value
                .get_help()
                .map(ToString::to_string)
                .unwrap_or_default();
            out.push_str(&format!("  {:<26}  {about}\n", topic.to_string()));
        }
        out
    }

    /// The topic's text.
    fn text(self) -> Result<String, Error> {
        match self {
            Topic::RuleSets => Ok(rule_sets()),
            Topic::Selection => Ok(selection()),
            Topic::States => Ok(states()),
            Topic::Findings => findings(),
            Topic::Sessions => sessions(),
            Topic::Environment => Ok(environment()),
            Topic::Agent => agent(),
        }
    }
}

/// The keys of the mapping `schema` describes, one per line: its name, whether it is required,
/// and its description.
fn keys(schema: &schemars::Schema) -> String {
    let object = schema.as_value();
    let required: Vec<&str> = object["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect();
    let mut out = String::new();
    for (key, property) in object["properties"].as_object().into_iter().flatten() {
        let need = if required.contains(&key.as_str()) {
            "required"
        } else {
            "optional"
        };
        let description = property["description"].as_str().unwrap_or_default();
        out.push_str(&format!("  {key:<16} {need}  {description}\n"));
    }
    out
}

fn language_names() -> String {
    let names: Vec<&str> = Language::VARIANTS.iter().map(AsRef::as_ref).collect();
    names.join(", ")
}

fn rule_sets() -> String {
    let rule_set_keys = keys(&RuleSet::schema());
    let selector_keys = keys(&When::schema());
    let rule_keys = keys(&Rule::schema());
    let languages = language_names();
    let (selection, states, findings, environment) = (
        Topic::Selection,
        Topic::States,
        Topic::Findings,
        Topic::Environment,
    );
    let scan = Help(SCAN);
    format!(
        "\
RULE SETS

A rule set is a YAML file of rules, each describing a defect. A scan asks the decision
model whether each state of each file a rule set reviews breaks each of its rules.

LOCATION
  A scan reads its rule sets from the directories --rules or {RULES} names; see
  `{scan}` and `{environment}`. Every file whose name ends in .yaml, in such a
  directory or any directory below it, is a rule set. A file ending in .yml is not. A
  directory that does not exist fails the scan, as does a rule set that cannot be read
  or parsed, or that has a key not listed here.

A RULE SET'S KEYS
{rule_set_keys}
A SELECTOR'S KEYS, each entry of `when`
{selector_keys}  The languages are: {languages}.
  A selector matches a file when all the keys it gives match; a rule set reviews a file
  when any of its selectors matches. See `{selection}`.

A RULE'S KEYS, each entry of `rules`
{rule_keys}
RULE IDS
  A rule's id is its rule set's file name, #, and the rule's position in `rules` from 1,
  such as text.yaml#1. The id names the file, not its directory.

EXAMPLE
  description: Python error handling
  when:
    - language: [python]
      matches: ['/src/', '!/src/generated/']
  error_threshold: 0.8
  rules:
    - flags: An except clause that catches an exception and discards it
      bad:
        - 'except Exception: pass'
      good:
        - 'except KeyError as e: raise ConfigError(name) from e'

SEE ALSO
  `{selection}`  which files a rule set reviews
  `{states}`  what of a file a rule set is asked about
  `{findings}`  how error_threshold makes an answer a finding
"
    )
}

fn selection() -> String {
    let mut detection = String::new();
    for language in Language::VARIANTS {
        let marks = languages::detection(*language);
        let mut by = Vec::new();
        if !marks.file_names.is_empty() {
            by.push(format!("a file named {}", marks.file_names.join(" or ")));
        }
        if !marks.extensions.is_empty() {
            let suffixes: Vec<String> = marks.extensions.iter().map(|e| format!(".{e}")).collect();
            by.push(format!("a name ending in {}", suffixes.join(" or ")));
        }
        if !marks.first_lines.is_empty() {
            by.push(format!(
                "a first line matching the regex {}",
                marks.first_lines.join(" or ")
            ));
        }
        detection.push_str(&format!("  {:<10} {}\n", language.as_ref(), by.join("; ")));
    }
    let (rule_sets, states) = (Topic::RuleSets, Topic::States);
    let (scan, scan_git, scan_github) = (Help(SCAN), Help(SCAN_GIT), Help(SCAN_GITHUB));
    format!(
        "\
SELECTION

A scan reviews a file when both hold:
  1. The file is in scope: no ignore file, --include or --exclude leaves it out.
  2. At least one rule set's `when` has a selector that matches it; see `{rule_sets}`.
Nothing else decides it. A reviewed file that is not UTF-8 text is left out, and the
scan's summary names it.

SCAN TARGETS
  Without a diff, every file of the source. With a diff, every file the diff adds or
  modifies, and every untracked file; a file the diff deletes or marks binary is not
  reviewed. Each command's source is in `{scan}`, `{scan_git}` and
  `{scan_github}`.

SCOPE
  --include PATTERN and --exclude PATTERN are gitignore patterns relative to the top of
  the source. With any --include, only files one of them matches are in scope; --exclude
  wins over --include. Ignore files apply to files on disk only; see `{scan}` for
  --ignore and --no-ignore.

SELECTORS
  A selector matches a file when all of its keys match:
    language  one of the file's detected languages is listed
    matches   the patterns, read together as one gitignore file relative to the top of
              the source, match the file's path; a later ! pattern re-includes
    exists    each pattern matches at least one path of the source, whatever --include
              and --exclude say
  An absent or empty key matches every file. An empty `when` list, or none, matches no
  file. Selectors only select: they never change which states a file has; see
  `{states}`.

DETECTED LANGUAGES
  A file is in every language that marks it, so in none, one or several:
{detection}
  A file matches a `language` selector whether or not it is valid in the language.

CHECKING A SELECTION
  --show-selection on any scan prints each file the scan would review and the rule sets
  that select it, then exits without asking jev or the agent; it needs no keys.
"
    )
}

/// What a state of `kind` holds.
fn holds(kind: StateKind) -> &'static str {
    match kind {
        StateKind::File => "the whole file; every reviewed file has exactly one",
        StateKind::Hunk => "one hunk of the file's change: its added, removed and context lines",
        StateKind::Hunks => "every hunk of the file's change together; one per changed file",
        StateKind::Language => "one range a language yields, such as a function",
    }
}

/// When a file is valid in `language`, and the ranges the language then yields.
fn ranges(language: Language) -> &'static str {
    match language {
        Language::Rust => {
            "valid without a syntax error; each top-level item, each item of an inline module, and each method of an impl or trait in place of the impl or trait"
        }
        Language::Python => {
            "valid without a syntax error; each top-level statement, and for a class with methods its head up to the first method, then each method"
        }
        Language::Sh => {
            "valid without a syntax error; each function, and each run of top-level commands between functions"
        }
        Language::Just | Language::Markdown => "always valid; the whole file as one range",
    }
}

fn states() -> String {
    let mut kinds = String::new();
    for kind in StateKind::VARIANTS {
        kinds.push_str(&format!("  {:<10} {}\n", kind.as_ref(), holds(*kind)));
    }
    let mut language_ranges = String::new();
    let mut markers = String::new();
    for language in Language::VARIANTS {
        language_ranges.push_str(&format!(
            "  {:<10} {}\n",
            language.as_ref(),
            ranges(*language)
        ));
        if let TestMarker::Line(line) = languages::test_marker(*language) {
            markers.push_str(&format!("  {:<10} {line}\n", language.as_ref()));
        }
    }
    let context = scan::DIFF_CONTEXT;
    let (selection, findings, rule_sets) = (Topic::Selection, Topic::Findings, Topic::RuleSets);
    format!(
        "\
STATES

A state is what one question to the decision model is about: some or all of one
reviewed file. Every rule set that reviews a file is asked about every state of the
file, once per state for all its rules together. Which files are reviewed is in
`{selection}`.

KINDS, by the name a finding gives its state
{kinds}
  A scan without a diff builds no hunk or hunks state. A diff scan builds one hunk state
  per hunk, each with up to {context} unchanged lines of context on each side; hunks
  whose context would overlap are one hunk. An untracked file is a change that adds the
  whole file.

LANGUAGE STATES
  A file has language states of each of its detected languages that it is valid in. A
  file not valid in a language loses only that language's states. Detection is in
  `{selection}`.
{language_ranges}
  The comments directly above an item, statement or function belong to its range. Lines
  that belong to none, such as imports, form ranges of their own. A range whose lines
  are all blank is not asked about.

  Without a diff, every range becomes a state. With a diff, only the ranges the change
  touches: those holding a line the change adds, or a line kept from a range that lost a
  line. A change that makes an invalid file valid touches every range.

TEST CODE
  The first line of a file that equals a language's test marker, and every line after
  it, get no language state:
{markers}
LINES
  A state's lines are those of the file after any change; a finding reports them. See
  `{findings}`, and `{rule_sets}` for the rules a state is judged against.
"
    )
}

/// A review with one confirmed finding, which the output examples print.
fn example_review() -> Result<Review, Error> {
    Ok(Review {
        source: Source::LocalDir {
            path: "/home/me/project".to_string(),
        },
        include: Vec::new(),
        exclude: Vec::new(),
        findings: vec![Finding {
            finding: scan::Finding {
                file: FindingFile::try_new("src/config.py")?,
                line_range: LineRange::rows(11, 13).context("the example's lines")?,
                rule: RuleId::try_new("python.yaml#1")?,
                probability: Probability::try_new(0.93)?,
                flags: "An except clause that catches an exception and discards it".to_string(),
                violation: "except Exception: pass".to_string(),
                accepted: "except KeyError as e: raise ConfigError(name) from e".to_string(),
                state: StateKind::Language,
            },
            index: NonZeroU64::MIN,
            judgment: Some(Judgment {
                verdict: Verdict::Confirmed,
                reason: "load() swallows every error from open(), so a missing file reads as an empty configuration.".to_string(),
            }),
        }],
    })
}

fn findings() -> Result<String, Error> {
    let review = example_review()?;
    let reported = review.confirmed();
    let text = output::findings_listing(reported.iter().copied());
    let json = output::review_json(&review);
    let markdown = output::review_markdown(&Templates::new()?, &review, &reported)?;
    let (confirmed, rejected) = (Verdict::Confirmed, Verdict::Rejected);
    let kinds: Vec<&str> = StateKind::VARIANTS.iter().map(AsRef::as_ref).collect();
    let kinds = kinds.join(", ");
    let (rule_sets, states, agent, sessions) = (
        Topic::RuleSets,
        Topic::States,
        Topic::Agent,
        Topic::Sessions,
    );
    let (scan, show) = (Help(SCAN), Help(SHOW));
    Ok(format!(
        "\
FINDINGS

A finding is one rule a state breaks: the decision model's probability that the state
breaks the rule is at least the rule set's error_threshold; see `{rule_sets}`.
A finding names its file, the state's first and last lines, the rule's id, the
probability rounded to 2 places, and the state's kind, one of {kinds}; see
`{states}`.

The same defect is reported once: when a file or hunks state and a hunk or language
state of one file break rules with the same `flags`, only the hunk or language state's
finding is kept, as it names the lines.

VERDICTS
  The agent reads the source and gives each finding a verdict, {confirmed} or
  {rejected}, with one sentence why; see `{agent}`. A scan reports the {confirmed}
  findings. With --skip-agent no verdict is given, and every finding without a
  {rejected} verdict is reported. Verdicts are kept in the session as they are given;
  see `{sessions}`.

OUTPUT, on stdout, chosen by --format of a scan (`{scan}`) or of `{show}`

  text, the default: each reported finding as FILE:LINES RULE PROBABILITY STATE, then
  the rule's `flags` indented on the next line, sorted by file and line. Unless --quiet, a
  blank line, the scan's summary and a count of the verdicts follow. In color when
  stdout is a terminal.

{text}
  json: the whole review on one line, every finding with its judgment, or null for a
  finding without a verdict.

{json}

  md: the reported findings as markdown under YAML front matter, grouped by rule, each
  with the reason of its verdict.

{markdown}

EXIT STATUS
  {EXIT_CLEAN} when no finding is reported, or with --exit-zero; {EXIT_FINDINGS} when a finding is reported; {EXIT_ERROR} on any
  error.
"
    ))
}

fn sessions() -> Result<String, Error> {
    let directory = Sessions::in_data_dir()?.dir().display().to_string();
    let stages = [
        Stage::Rules,
        Stage::Source,
        Stage::Decision,
        Stage::Agent {
            confirmed: 2,
            rejected: 1,
            pending: 4,
        },
        Stage::Done {
            confirmed: 3,
            rejected: 4,
        },
    ];
    let mut stage_lines = String::new();
    for stage in stages {
        stage_lines.push_str(&format!("  {stage}\n"));
    }
    let (resume, list, show) = (Help(RESUME), Help(SESSIONS), Help(SHOW));
    let (environment, agent, findings) = (Topic::Environment, Topic::Agent, Topic::Findings);
    Ok(format!(
        "\
SESSIONS

Every scan starts a session and prints `session ID` on stderr before it does anything
else. A session is one file, ID.redb, in
  {directory}
and keeps each step of the scan as it is taken:
  1. The command and its flags, the decision model, and the agent model. No key is kept.
  2. The full text of every rule set.
  3. The source as resolved: the commit ids a revision, a diff or a pull request named,
     and the commits themselves.
  4. Each answer of the decision model, as it arrives.
  5. The findings, once every question is answered.
  6. Each verdict and its reason, as the agent gives it.

STAGES, as `{APP_NAME} {SESSIONS}` shows them
{stage_lines}
RESUMING
  A scan that fails or is stopped goes on where it stopped with
    {APP_NAME} {RESUME} --session ID
  A failed scan's error names this command with its id. A resume uses the session's
  rule sets, source, decision model and --include and --exclude patterns, and asks only
  the questions the session has no answer to. It chooses the agent model afresh, as a
  scan does; see `{agent}`. It needs the keys again; see `{environment}`. A
  session of files on disk reads them again, as they are then. See `{resume}`.

READING
  `{list}` lists the sessions; `{show}` prints one's findings, in the formats of
  `{findings}`. A session can be listed and shown while it runs.

REMOVING
  {APP_NAME} never deletes a session. To remove one, delete its file.
"
    ))
}

fn environment() -> String {
    let base_url = BaseUrl::default();
    let model = Model::default();
    let model = model.as_str();
    let timeout = Timeout::default();
    let concurrency = Concurrency::default();
    let (scan, scan_github, resume) = (Help(SCAN), Help(SCAN_GITHUB), Help(RESUME));
    let (agent, rule_sets) = (Topic::Agent, Topic::RuleSets);
    format!(
        "\
ENVIRONMENT

Each variable is read when its flag is not given. A flag wins over the environment, and
the environment wins over the env file.

  VARIABLE                 FLAG              UNSET AND NO FLAG
  {RULES:<24} --rules           an error; a list of directories in the system's
                                             path-list syntax, such as a:b; see
                                             `{rule_sets}`
  {API_KEY:<24} --api-key         an error, when the decision model is asked
  {BASE_URL:<24} --base-url        {base_url}
  {DECISION_MODEL:<24} --decision-model  {model}
  {TIMEOUT:<24} --timeout         {timeout} seconds
  {CONCURRENCY:<24} --concurrency     {concurrency}
  {CACHE:<24} --cache           no shared cache
  {AGENT_MODEL:<24} --agent-model     an error, without --skip-agent; see
                                             `{agent}`
  {GITHUB_TOKEN:<24} --github-token    an error, when GitHub is asked
  {GITHUB_HOST:<24} --github-host     github.com
  {ENV_FILE:<24} --env-file        no env file

  The agent model's vendor reads its own variables, such as ANTHROPIC_API_KEY; see
  `{agent}`.

ENV FILE
  --env-file or {ENV_FILE} names a dotenv file of any of the variables above, and of the
  agent model's vendor. A missing, unreadable or malformed file is an error.

WHICH COMMAND READS WHICH
  `{scan}`, `{scan_github}` and `{resume}` list the flags each takes; a
  command reads only the variables of its own flags.
"
    )
}

fn agent() -> Result<String, Error> {
    let credentials = agent::Credentials::in_config_dir()?;
    let sign_in = credentials.chatgpt_file().display().to_string();
    let token_variables = agent::chatgpt_token_variables().join(" or ");
    let (confirmed, rejected) = (Verdict::Confirmed, Verdict::Rejected);
    let (findings, environment, sessions) = (Topic::Findings, Topic::Environment, Topic::Sessions);
    let (auth, scan) = (Help(AUTH), Help(SCAN));
    Ok(format!(
        "\
AGENT

The agent is the model that verifies a review's findings: it reads the scanned source
as it needs and gives each finding a verdict, {confirmed} or {rejected}, with one
sentence why. It can change nothing but the verdicts. See `{findings}`.

AGENT MODEL
  --agent-model or {AGENT_MODEL} names it as VENDOR/MODEL, such as
  anthropic/claude-opus-5-5, openai/gpt-5, ollama/qwen3:4b, llamacpp/qwen3 or
  chatgpt/gpt-6.2-sol. Every scan and resume needs one, or --skip-agent; see
  `{scan}`. A session records the agent model each run used, and a resume never
  reuses it; see `{sessions}`.

KEYS
  The vendor's key and base URL are read from the vendor's own variables, such as
  ANTHROPIC_API_KEY, OPENAI_API_KEY and OPENAI_BASE_URL, or LLAMACPP_API_BASE_URL; a
  missing key's error names the variables tried. A local server's model needs no key.
  The env file may hold them; see `{environment}`.

NO AGENT
  --skip-agent asks no agent: the scan stops once the decision model has answered, and
  reports every finding without a {rejected} verdict. It conflicts with --agent-model
  and wins over {AGENT_MODEL}.

CHATGPT
  The chatgpt vendor reaches the models of a ChatGPT subscription with
  {token_variables} when set, else with the sign-in of `{APP_NAME} {AUTH} login`, kept in
    {sign_in}
  See `{auth}`. This uses ChatGPT's private Codex backend, which may change.
"
    ))
}

#[derive(Debug, clap::Parser)]
#[command(
    name = crate::APP_NAME,
    version = crate::APP_VERSION,
    about = format!("Review code against rule sets: ask the decision model where a directory, a git repository or a GitHub pull request breaks a rule, have an agent confirm or reject each finding, and print the confirmed ones. Everything needed to use {0} is reachable from here: `{0} COMMAND --help` for each command, and `{0} {DOCS}` for the concepts.", crate::APP_NAME),
    after_help = after_help()
)]
struct Cli {
    #[arg(long, value_name = "PATH", global = true, help = format!("Dotenv file of the variables the flags read [env: {ENV_FILE}]"))]
    env_file: Option<PathBuf>,
    /// Least severe level of the log written to stderr; the log is diagnostics only, never findings
    #[arg(long, value_name = "LEVEL", global = true, default_value = "warn")]
    log_level: LogLevel,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Scan a file or directory on disk, in a git repository or not, and print the confirmed findings
    #[command(name = SCAN, after_help = scan_help())]
    Scan {
        /// File or directory to scan. A directory's regular files are scanned, and symlinks are not followed. Findings are relative to the directory, or to a file's parent directory. A file given here is scanned even when an ignore file matches it
        #[arg(value_name = "PATH")]
        path: PathBuf,
        /// Leave out what .ignore files match. Inside a git repository, also leave out what .gitignore files, .git/info/exclude and the global excludes file match. This is the default; the last of --ignore and --no-ignore wins
        #[arg(long, overrides_with = "no_ignore")]
        ignore: bool,
        /// Leave nothing out for an ignore file
        #[arg(long, overrides_with = "ignore")]
        no_ignore: bool,
        #[command(flatten)]
        scan: ScanArgs,
    },
    /// Scan a git repository at a revision, or a diff, and print the confirmed findings
    #[command(
        name = SCAN_GIT,
        after_help = scan_git_help(),
        group(clap::ArgGroup::new("selection").required(true).multiple(false).args(["rev", "diff"]))
    )]
    ScanGit {
        /// Find the git repository from DIR instead of the current directory, as git does. The whole repository is scanned, and findings are relative to its top; narrow the scan with --include and --exclude
        #[arg(long, value_name = "DIR")]
        repository: Option<PathBuf>,
        /// Scan the files at REV; conflicts with --diff; one of the two is required
        #[arg(long, value_name = "REV", value_parser = GitRevision::parse)]
        rev: Option<GitRevision>,
        /// Scan a diff, in git diff's syntax: REV, the changes from REV to the files on disk; A..B, from A to B; A...B, from merge-base(A, B) to B; an empty side of A..B or A...B is HEAD
        #[arg(long, value_name = "DIFF", value_parser = GitDiffSpec::parse)]
        diff: Option<GitDiffSpec>,
        /// Also write the scanned tree into OUT before jev is asked anything: every file, symlink and directory, as a checkout without .git. OUT must be empty or not exist
        #[arg(long, value_name = "OUT", conflicts_with = "show_selection")]
        checkout: Option<PathBuf>,
        #[command(flatten)]
        scan: ScanArgs,
    },
    /// Scan a GitHub repository at a revision, a diff or a pull request, and print the confirmed findings
    #[command(
        name = SCAN_GITHUB,
        after_help = scan_github_help(),
        group(clap::ArgGroup::new("selection").multiple(false).args(["rev", "diff", "pr"]))
    )]
    ScanGithub {
        /// GitHub repo to scan; findings are relative to its top
        #[arg(value_name = "ORG/NAME", value_parser = OsStringValueParser::new().try_map(GithubRepoName::parse))]
        github: GithubRepoName,
        #[arg(long, value_parser = OsStringValueParser::new().try_map(GithubHost::try_new), help = format!("GitHub host [default: github.com] [env: {GITHUB_HOST}]"))]
        github_host: Option<GithubHost>,
        #[arg(long, value_parser = OsStringValueParser::new().try_map(Token::try_new), help = format!("GitHub token; required, here or in the variable [env: {GITHUB_TOKEN}]"))]
        github_token: Option<Token>,
        /// Scan the files at REV [default: the head of the default branch]; conflicts with --diff and --pr
        #[arg(long, value_name = "REV", value_parser = GitRevision::parse)]
        rev: Option<GitRevision>,
        /// Scan a diff, in git diff's syntax: A..B, the changes from A to B; A...B, from merge-base(A, B) to B; an empty side is HEAD; REV alone is rejected before any request; conflicts with --rev and --pr
        #[arg(long, value_name = "A..B", value_parser = DiffRange::parse)]
        diff: Option<DiffRange>,
        /// Scan pull request N's changes; conflicts with --rev and --diff
        #[arg(long, value_name = "N", value_parser = parse_positive)]
        pr: Option<NonZeroU64>,
        /// Also write the scanned tree into OUT before jev is asked anything: every file, symlink and directory, as a checkout without .git. OUT must be empty or not exist
        #[arg(long, value_name = "OUT", conflicts_with = "show_selection")]
        checkout: Option<PathBuf>,
        #[command(flatten)]
        scan: ScanArgs,
    },
    /// Continue a session where it stopped, with its saved rule sets, source, decision model and patterns, and print the confirmed findings. The agent model is chosen afresh, as for a scan
    #[command(name = RESUME, after_help = resume_help())]
    Resume {
        #[arg(long, value_name = "ID", value_parser = OsStringValueParser::new().try_map(SessionId::try_new), help = "The session's id")]
        session: SessionId,
        #[arg(long, value_parser = OsStringValueParser::new().try_map(Token::try_new), help = format!("GitHub token, needed only while a scan-github session has not fetched its commits [env: {GITHUB_TOKEN}]"))]
        github_token: Option<Token>,
        #[command(flatten)]
        run: RunArgs,
    },
    /// List the sessions, oldest first: each one's id, start, stage and command
    #[command(name = SESSIONS, after_help = sessions_help())]
    Sessions,
    /// Print a session's findings, as a scan does; a session still being judged shows the verdicts given so far
    #[command(name = SHOW, after_help = show_help())]
    Show {
        #[arg(long, value_name = "ID", value_parser = OsStringValueParser::new().try_map(SessionId::try_new), help = "The session's id")]
        session: SessionId,
        /// Print the confirmed findings as a listing, the whole review as JSON, or the confirmed findings as markdown [default: text]
        #[arg(long, value_enum, default_value_t = Format::Text, hide_default_value = true)]
        format: Format,
    },
    /// Manage the ChatGPT sign-in, kept in jevrev's directory of the user's configuration directory, such as ~/.config/jevrev/auth
    #[command(name = AUTH, after_help = auth_help())]
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// List the reference topics, or print one: the concepts no single command's --help owns
    #[command(name = DOCS, after_help = docs_help())]
    Docs {
        /// Topic to print [default: list the topics]
        #[arg(value_enum, value_name = "TOPIC")]
        topic: Option<Topic>,
    },
}

#[derive(Debug, clap::Subcommand)]
enum AuthAction {
    /// Sign in to ChatGPT, in the browser when one can be opened here, else with a device code; the sign-in is refreshed as it is used
    Login {
        /// Sign in with a device code, entered at a URL on any device, even when a browser could be opened here
        #[arg(long)]
        device_code: bool,
    },
    /// Sign out of ChatGPT, revoking the sign-in and deleting it
    Logout,
    /// Show whether ChatGPT is signed in, and whether an access token in the environment is used instead
    List,
}

/// What a session is started with.
#[derive(Debug, clap::Args)]
struct ScanArgs {
    #[arg(
        long,
        value_name = "DIR",
        action = clap::ArgAction::Append,
        help = format!("Directory of rule sets to review against, read with every directory below it; repeat for more directories; replaces {RULES}, a list of directories in the system's path-list syntax; required, here or in the variable; see `{}` [env: {RULES}]", Topic::RuleSets)
    )]
    rules: Vec<PathBuf>,
    #[arg(long, help_heading = "Decision", value_parser = OsStringValueParser::new().try_map(Model::try_new), help = format!("Decision model to ask [default: {}] [env: {DECISION_MODEL}]", Model::default().as_str()))]
    decision_model: Option<Model>,
    /// Scan only files PATTERN matches, in gitignore syntax relative to the source; repeat for more patterns, any of which may match
    #[arg(short = 'i', long, value_name = "PATTERN", action = clap::ArgAction::Append)]
    include: Vec<String>,
    /// Leave out files PATTERN matches, in gitignore syntax relative to the source; repeat for more patterns; wins over --include
    #[arg(short = 'e', long, value_name = "PATTERN", action = clap::ArgAction::Append)]
    exclude: Vec<String>,
    /// Print each file the scan would review and the rule sets that select it, and exit; no session is started, and neither jev nor the model is asked
    #[arg(long)]
    show_selection: bool,
    #[command(flatten)]
    run: RunArgs,
}

/// How a session is run, whether started or resumed.
#[derive(Debug, clap::Args)]
struct RunArgs {
    #[arg(long, help_heading = "Decision", value_parser = OsStringValueParser::new().try_map(ApiKey::try_new), help = format!("TypeSafe API key; required, here or in the variable, while the decision model has questions left [env: {API_KEY}]"))]
    api_key: Option<ApiKey>,
    #[arg(long, help_heading = "Decision", value_parser = OsStringValueParser::new().try_map(BaseUrl::try_new), help = format!("TypeSafe API base URL, an absolute URL [default: {}] [env: {BASE_URL}]", BaseUrl::default()))]
    base_url: Option<BaseUrl>,
    #[arg(long, help_heading = "Decision", value_parser = OsStringValueParser::new().try_map(Timeout::try_new), help = format!("Seconds each request to the TypeSafe API may take; inf for no limit [default: {}] [env: {TIMEOUT}]", Timeout::default()))]
    timeout: Option<Timeout>,
    #[arg(short, long, help_heading = "Decision", value_name = "N", value_parser = OsStringValueParser::new().try_map(Concurrency::try_new), help = format!("Most jev requests in flight at once [default: {}] [env: {CONCURRENCY}]", Concurrency::default()))]
    concurrency: Option<Concurrency>,
    #[arg(long, help_heading = "Decision", value_name = "FILE", value_parser = OsStringValueParser::new().try_map(CacheFile::try_new), help = format!("Database file of a jev response cache shared by every session, created as needed; each session keeps its own answers regardless [env: {CACHE}]"))]
    cache: Option<CacheFile>,
    /// Exit 0 even when findings are confirmed
    #[arg(long)]
    exit_zero: bool,
    /// Print the findings and nothing else: with --format text, leave out the summary and the count of verdicts
    #[arg(short, long)]
    quiet: bool,
    /// Print the confirmed findings as a listing, the whole review as JSON, or the confirmed findings as markdown [default: text]
    #[arg(long, value_enum, default_value_t = Format::Text, hide_default_value = true)]
    format: Format,
    #[command(flatten, next_help_heading = "Agent")]
    agent: AgentArgs,
}

#[derive(Debug, clap::Args)]
struct AgentArgs {
    #[arg(long, value_name = "VENDOR/MODEL", value_parser = OsStringValueParser::new().try_map(agent::ModelReference::try_new), help = format!("Model that judges the findings, as rig names it, such as anthropic/claude-opus-5-5, openai/gpt-5, llamacpp/qwen3 or chatgpt/gpt-6.2-sol; its key and base URL are read from its vendor's own variables, such as ANTHROPIC_API_KEY and OPENAI_BASE_URL, and chatgpt's from the sign-in of auth login when CHATGPT_ACCESS_TOKEN is unset; required, here or in the variable, without --skip-agent; see `{}` [env: {AGENT_MODEL}]", Topic::Agent))]
    agent_model: Option<agent::ModelReference>,
    /// Ask no model to judge the findings, and report every finding jev gave that has no rejection
    #[arg(long, conflicts_with = "agent_model")]
    skip_agent: bool,
}

/// How a session runs, resolved from its flags and the environment.
struct Run {
    api_key: Option<ApiKey>,
    base_url: BaseUrl,
    timeout: Timeout,
    concurrency: Concurrency,
    cache: Option<CacheFile>,
    exit_zero: bool,
    quiet: bool,
    format: Format,
}

impl RunArgs {
    fn resolve(&self, environment: &Environment) -> Run {
        Run {
            api_key: self.api_key.clone().or_else(|| environment.api_key.clone()),
            base_url: self
                .base_url
                .clone()
                .or_else(|| environment.base_url.clone())
                .unwrap_or_default(),
            timeout: self.timeout.or(environment.timeout).unwrap_or_default(),
            concurrency: self
                .concurrency
                .or(environment.concurrency)
                .unwrap_or_default(),
            cache: self.cache.clone().or_else(|| environment.cache.clone()),
            exit_zero: self.exit_zero,
            quiet: self.quiet,
            format: self.format,
        }
    }
}

impl Run {
    /// The jev client of `session`: its answers are kept in the session, and in the --cache.
    fn decision_client(
        &self,
        session: &Session,
        model: &str,
    ) -> Result<decision::api::Client, Error> {
        let api_key = self
            .api_key
            .clone()
            .ok_or_else(|| anyhow!("Give --api-key or set {API_KEY}."))?;
        let mut caches = vec![session.cache()?];
        if let Some(file) = &self.cache {
            caches.push(Cache::open(file)?);
        }
        decision::api::Client::new(
            api_key,
            &self.base_url,
            Model::try_new(model)?,
            self.timeout,
            self.concurrency,
            caches,
        )
    }
}

impl AgentArgs {
    /// The model that judges the findings and its connection, or none with --skip-agent.
    fn agent(&self, environment: &Environment) -> Result<Option<(AgentModel, Agent)>, Error> {
        if self.skip_agent {
            return Ok(None);
        }
        let reference = self
            .agent_model
            .as_ref()
            .or(environment.agent_model.as_ref())
            .ok_or_else(|| anyhow!("Give --agent-model or --skip-agent, or set {AGENT_MODEL}."))?;
        let agent = Agent::connect(reference, &agent::Credentials::in_config_dir()?)?;
        let agent_model = AgentModel {
            model: reference.to_string(),
        };
        Ok(Some((agent_model, agent)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Format {
    Text,
    Json,
    Md,
}

fn parse_positive(value: &str) -> Result<NonZeroU64, String> {
    let number: u64 = value
        .parse()
        .map_err(|e: std::num::ParseIntError| e.to_string())?;
    NonZeroU64::new(number).ok_or_else(|| format!("{value} is not positive"))
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

fn absolute(path: &Path) -> Result<PathBuf, Error> {
    std::path::absolute(path).with_context(|| shown(path))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

impl From<LogLevel> for tracing::Level {
    fn from(level: LogLevel) -> tracing::Level {
        match level {
            LogLevel::Error => tracing::Level::ERROR,
            LogLevel::Warn => tracing::Level::WARN,
            LogLevel::Info => tracing::Level::INFO,
            LogLevel::Debug => tracing::Level::DEBUG,
            LogLevel::Trace => tracing::Level::TRACE,
        }
    }
}

/// The variables jevrev reads; one the process environment sets wins over the env file's.
struct Environment {
    rules: Option<Vec<PathBuf>>,
    api_key: Option<ApiKey>,
    base_url: Option<BaseUrl>,
    decision_model: Option<Model>,
    timeout: Option<Timeout>,
    concurrency: Option<Concurrency>,
    cache: Option<CacheFile>,
    github_host: Option<GithubHost>,
    github_token: Option<Token>,
    agent_model: Option<agent::ModelReference>,
}

impl Environment {
    /// Loads the env file into the process environment without overriding variables already
    /// set, so rig reads the model keys and base URLs it holds.
    fn read(env_file: Option<&Path>) -> Result<Environment, Error> {
        let named = std::env::var_os(ENV_FILE).map(PathBuf::from);
        if let Some(path) = env_file.or(named.as_deref()) {
            dotenvy::from_path(path).with_context(|| shown(path))?;
        }
        Ok(Environment {
            rules: std::env::var_os(RULES).map(|value| std::env::split_paths(&value).collect()),
            api_key: variable(API_KEY, ApiKey::try_new)?,
            base_url: variable(BASE_URL, BaseUrl::try_new)?,
            decision_model: variable(DECISION_MODEL, Model::try_new)?,
            timeout: variable(TIMEOUT, Timeout::try_new)?,
            concurrency: variable(CONCURRENCY, Concurrency::try_new)?,
            cache: variable(CACHE, CacheFile::try_new)?,
            github_host: variable(GITHUB_HOST, GithubHost::try_new)?,
            github_token: variable(GITHUB_TOKEN, Token::try_new)?,
            agent_model: variable(AGENT_MODEL, agent::ModelReference::try_new)?,
        })
    }
}

fn variable<T, E: Into<Error>>(
    name: &str,
    parse: impl FnOnce(OsString) -> Result<T, E>,
) -> Result<Option<T>, Error> {
    std::env::var_os(name)
        .map(|value| parse(value).map_err(Into::into))
        .transpose()
        .context(name.to_string())
}

fn utf8_root(path: &Path, root: &Path) -> Result<String, Error> {
    root.to_str()
        .map(String::from)
        .ok_or_else(|| anyhow!("{}: the path is not valid UTF-8", shown(path)))
}

/// The files a session scans: on disk, or in commits held in memory.
enum ScannedFiles {
    Disk(Disk),
    Git(GitFiles),
}

impl files::Source for ScannedFiles {
    fn paths(&self) -> Box<dyn Iterator<Item = Result<SourcePath, Error>> + '_> {
        match self {
            ScannedFiles::Disk(disk) => disk.paths(),
            ScannedFiles::Git(git) => git.paths(),
        }
    }

    fn exists(&self, specs: &[Spec]) -> Result<bool, Error> {
        match self {
            ScannedFiles::Disk(disk) => disk.exists(specs),
            ScannedFiles::Git(git) => git.exists(specs),
        }
    }

    async fn read_text(&self, path: &SourcePath) -> Result<String, ReadTextError> {
        match self {
            ScannedFiles::Disk(disk) => disk.read_text(path).await,
            ScannedFiles::Git(git) => git.read_text(path).await,
        }
    }
}

fn scan_error(error: ScanError) -> Error {
    match error {
        ScanError::Jev(text) => anyhow!("jev-scan: {text}"),
        ScanError::Source(error) => error,
    }
}

/// What a scan command asks for, as its flags gave it.
enum Scanning<'a> {
    /// `scan`.
    Disk { path: PathBuf, no_ignore: bool },
    /// `scan-git`, and the directory its --checkout writes.
    Git {
        repository: PathBuf,
        selection: GitRequest,
        checkout: Option<&'a Path>,
    },
    /// `scan-github`, the token it fetches with, and the directory its --checkout writes.
    Github {
        repo: GithubRepo,
        selection: GithubRequest,
        token: &'a Token,
        checkout: Option<&'a Path>,
    },
}

impl Scanning<'_> {
    /// The request a session saves for this scan.
    fn request(&self) -> Request {
        match self {
            Scanning::Disk { path, no_ignore } => Request::Disk {
                path: path.clone(),
                no_ignore: *no_ignore,
            },
            Scanning::Git {
                repository,
                selection,
                ..
            } => Request::Git {
                repository: repository.clone(),
                selection: selection.clone(),
            },
            Scanning::Github {
                repo, selection, ..
            } => Request::Github {
                repo: repo.clone(),
                selection: selection.clone(),
            },
        }
    }

    /// Resolves the source now. For --checkout, also returns the commit's files and the
    /// directory to write them to.
    async fn resolve(&self) -> Result<(ResolvedSource, Option<(GitFiles, &Path)>), Error> {
        let (resolved, checkout) = match self {
            Scanning::Disk { path, no_ignore } => {
                let (name, disk) = disk_source(path, *no_ignore)?;
                return Ok((ResolvedSource::Disk { name, disk }, None));
            }
            Scanning::Git {
                repository,
                selection,
                checkout,
            } => (resolve_git(repository, selection)?, *checkout),
            Scanning::Github {
                repo,
                selection,
                token,
                checkout,
            } => (resolve_github(repo, selection, token).await?, *checkout),
        };
        let (source, untracked, commits) = resolved;
        let checkout = checkout.map(|out| {
            let files = GitFiles {
                commits: commits.clone(),
                id: scanned_commit(&source),
            };
            (files, out)
        });
        let source = ResolvedSource::Git {
            source,
            untracked,
            commits,
        };
        Ok((source, checkout))
    }
}

/// Starts a session of `scanning` and runs it.
async fn start(
    scan: ScanArgs,
    scanning: Scanning<'_>,
    environment: &Environment,
) -> Result<u8, Error> {
    let rules: Vec<PathBuf> = if scan.rules.is_empty() {
        environment.rules.clone().unwrap_or_default()
    } else {
        scan.rules
    }
    .into_iter()
    .filter(|path| !path.as_os_str().is_empty())
    .map(|path| std::path::absolute(&path).with_context(|| shown(&path)))
    .collect::<Result<_, _>>()?;
    if rules.is_empty() {
        bail!("Give --rules or set {RULES}.");
    }
    let scope = ScanScope {
        include: scan.include,
        exclude: scan.exclude,
    };
    let rule_files = scan::read_rule_files(&rules).map_err(scan_error)?;
    let rule_sets = scan::parse_rule_files(&rule_files).map_err(scan_error)?;
    let (source, checkout) = scanning.resolve().await?;
    let (files, coverage, name) = source.open()?;
    let selection = scan::select(&rule_sets, &files, &scope, &coverage)
        .await
        .map_err(scan_error)?;
    if scan.show_selection {
        write!(std::io::stdout(), "{}", selection_listing(&selection)?)?;
        return Ok(EXIT_CLEAN);
    }
    let run = scan.run.resolve(environment);
    if run.api_key.is_none() {
        bail!("Give --api-key or set {API_KEY}.");
    }
    let (agent_model, agent) = scan.run.agent.agent(environment)?.unzip();
    if let Some((_, out)) = &checkout {
        checkout_dir(out)?;
    }
    let header = Header {
        created: jiff::Timestamp::now(),
        request: scanning.request(),
        rules,
        include: scope.include,
        exclude: scope.exclude,
        decision_model: scan
            .decision_model
            .or_else(|| environment.decision_model.clone())
            .unwrap_or_default()
            .as_str()
            .to_string(),
        agent_model,
    };
    let session = Sessions::in_data_dir()?.create(&header)?;
    eprintln!("session {}", session.id());
    let ran = async {
        session.save_rules(&rule_files)?;
        source.save(&session)?;
        if let Some((git, out)) = &checkout {
            write_checkout(git, out)?;
        }
        proceed(
            &session,
            &header.decision_model,
            &run,
            agent.as_ref(),
            selection,
            &coverage,
            &name,
        )
        .await
    };
    ran.await.with_context(|| resume_hint(session.id()))
}

/// Goes on with session `id` where it stopped.
async fn resume(
    id: SessionId,
    run: &RunArgs,
    github_token: Option<&Token>,
    environment: &Environment,
) -> Result<u8, Error> {
    let session = Sessions::in_data_dir()?.open(id)?;
    let mut header = session.header()?;
    let (agent_model, agent) = run.agent.agent(environment)?.unzip();
    if agent_model != header.agent_model {
        session.set_agent_model(agent_model.as_ref())?;
        header.agent_model = agent_model;
    }
    let ran = async {
        let rule_files = match session.rules()? {
            Some(files) => files,
            None => {
                let files = scan::read_rule_files(&header.rules).map_err(scan_error)?;
                session.save_rules(&files)?;
                files
            }
        };
        let rule_sets = scan::parse_rule_files(&rule_files).map_err(scan_error)?;
        let source = match session.resolved()? {
            Some(saved) => ResolvedSource::saved(saved, &header.request)?,
            None => {
                let source = ResolvedSource::resolve(&header.request, github_token).await?;
                source.save(&session)?;
                source
            }
        };
        let (files, coverage, name) = source.open()?;
        let scope = ScanScope {
            include: header.include.clone(),
            exclude: header.exclude.clone(),
        };
        let selection = scan::select(&rule_sets, &files, &scope, &coverage)
            .await
            .map_err(scan_error)?;
        proceed(
            &session,
            &header.decision_model,
            &run.resolve(environment),
            agent.as_ref(),
            selection,
            &coverage,
            &name,
        )
        .await
    };
    ran.await.with_context(|| resume_hint(id))
}

fn resume_hint(id: SessionId) -> String {
    format!(
        "session {id}; resume it with `{} resume --session {id}`",
        crate::APP_NAME
    )
}

/// Runs the rest of `session` and prints its review. Jev is asked about `selection` only when
/// the session holds no findings yet. Then `agent`, when there is one, judges each finding that
/// has no verdict.
async fn proceed(
    session: &Session,
    decision_model: &str,
    run: &Run,
    agent: Option<&Agent>,
    selection: scan::Selection<'_, ScannedFiles>,
    coverage: &Coverage,
    name: &str,
) -> Result<u8, Error> {
    let files = selection.source();
    let summary = match session.review()? {
        Some((summary, _)) => summary,
        None => {
            let client = run.decision_client(session, decision_model)?;
            let (found, summary) =
                run_decision_scan(selection, &client, run.concurrency, coverage, name).await?;
            session.save_findings(&found, &summary)?;
            summary
        }
    };
    let review = match agent {
        Some(agent) => agent.verify(session, files).await?,
        None => match session.review()? {
            Some((_, review)) => review,
            None => bail!("the session holds no findings"),
        },
    };
    let reported = print_review(&review, agent.is_some(), &summary, run.format, run.quiet)?;
    Ok(exit_status(reported, run.exit_zero))
}

/// The source a scan reads, as resolved: the files on disk, or the commits a revision, a diff or
/// a pull request names.
enum ResolvedSource {
    Disk {
        name: String,
        disk: Disk,
    },
    Git {
        source: GitSource,
        untracked: Vec<String>,
        commits: Arc<PackedCommits>,
    },
}

impl ResolvedSource {
    /// Resolves `request` now.
    async fn resolve(
        request: &Request,
        github_token: Option<&Token>,
    ) -> Result<ResolvedSource, Error> {
        let (source, untracked, commits) = match request {
            Request::Disk { path, no_ignore } => {
                let (name, disk) = disk_source(path, *no_ignore)?;
                return Ok(ResolvedSource::Disk { name, disk });
            }
            Request::Git {
                repository,
                selection,
            } => resolve_git(repository, selection)?,
            Request::Github { repo, selection } => {
                let token = github_token
                    .ok_or_else(|| anyhow!("Give --github-token or set {GITHUB_TOKEN}."))?;
                resolve_github(repo, selection, token).await?
            }
        };
        Ok(ResolvedSource::Git {
            source,
            untracked,
            commits,
        })
    }

    /// The source a session saved for `request`; files on disk are read again, as they are now.
    fn saved(saved: SavedSource, request: &Request) -> Result<ResolvedSource, Error> {
        match (request, saved) {
            (Request::Disk { path, no_ignore }, _) => {
                let (name, disk) = disk_source(path, *no_ignore)?;
                Ok(ResolvedSource::Disk { name, disk })
            }
            (
                _,
                SavedSource {
                    resolved: Resolved::Git { source, untracked },
                    pack: Some(pack),
                },
            ) => Ok(ResolvedSource::Git {
                source: *source,
                untracked,
                commits: Arc::new(PackedCommits::new(Pack::from(pack))?),
            }),
            (
                _,
                SavedSource {
                    resolved: Resolved::Git { .. },
                    pack: None,
                },
            ) => bail!("the source is resolved, but its commits are not saved"),
            (
                _,
                SavedSource {
                    resolved: Resolved::Disk { .. },
                    ..
                },
            ) => bail!("the source is resolved as files on disk, but the session scans commits"),
        }
    }

    /// Saves the source in `session`, with the pack of its commits.
    fn save(&self, session: &Session) -> Result<(), Error> {
        match self {
            ResolvedSource::Disk { name, .. } => {
                session.save_resolved(&Resolved::Disk { path: name.clone() }, None)
            }
            ResolvedSource::Git {
                source,
                untracked,
                commits,
            } => {
                let resolved = Resolved::Git {
                    source: Box::new(source.clone()),
                    untracked: untracked.clone(),
                };
                session.save_resolved(&resolved, Some(commits.pack().as_bytes()))
            }
        }
    }

    /// The files the source holds, what of them the scan covers, and the source's name.
    fn open(&self) -> Result<(ScannedFiles, Coverage, String), Error> {
        match self {
            ResolvedSource::Disk { name, disk } => Ok((
                ScannedFiles::Disk(disk.clone()),
                Coverage::Everything,
                name.clone(),
            )),
            ResolvedSource::Git {
                source,
                untracked,
                commits,
            } => {
                let (files, coverage) = git_source(source, untracked, commits.clone())?;
                Ok((
                    ScannedFiles::Git(files),
                    coverage,
                    Source::from(source.clone()).name(),
                ))
            }
        }
    }
}

/// `selection` as lines of a file and the rule sets that select it.
fn selection_listing(selection: &scan::Selection<'_, impl files::Source>) -> Result<String, Error> {
    let rows: Vec<(String, String)> = selection
        .files()
        .map(|(path, sets)| {
            let sets: Vec<String> = sets
                .iter()
                .map(|set| scan::file_name(set))
                .collect::<Result<_, _>>()?;
            Ok((path.to_string(), sets.join(" ")))
        })
        .collect::<Result<_, Error>>()?;
    let width = rows.iter().map(|(path, _)| path.len()).max().unwrap_or(0);
    let mut out = String::new();
    for (path, sets) in &rows {
        out.push_str(&format!("{path:<width$}  {sets}\n"));
    }
    if !selection.not_text().is_empty() {
        let names: Vec<String> = selection
            .not_text()
            .iter()
            .map(ToString::to_string)
            .collect();
        out.push_str(&format!(
            "\n{} files not reviewed, as they are not UTF-8 text: {}\n",
            names.len(),
            names.join(", ")
        ));
    }
    Ok(out)
}

/// The files at `path` on disk, and their name.
fn disk_source(path: &Path, no_ignore: bool) -> Result<(String, Disk), Error> {
    if path.is_dir() {
        let root = std::fs::canonicalize(path).with_context(|| shown(path))?;
        let ignore = if no_ignore {
            IgnoreFiles::Off
        } else {
            IgnoreFiles::Apply
        };
        Ok((utf8_root(path, &root)?, Disk::Directory { root, ignore }))
    } else if path.is_file() {
        let absolute = std::path::absolute(path)?;
        let (Some(parent), Some(file_name)) = (absolute.parent(), absolute.file_name()) else {
            bail!("{}: not a file path", shown(path));
        };
        let directory = std::fs::canonicalize(parent).with_context(|| shown(path))?;
        let root = directory.join(file_name);
        let name = SourcePath::from_base(&directory, &root).with_context(|| shown(path))?;
        Ok((
            utf8_root(path, &root)?,
            Disk::File {
                path: root.clone(),
                name,
            },
        ))
    } else {
        bail!("{}: no such file or directory", shown(path));
    }
}

fn resolve_git(
    start: &Path,
    selection: &GitRequest,
) -> Result<(GitSource, Vec<String>, Arc<PackedCommits>), Error> {
    if !start.is_dir() {
        bail!("--repository: {} is not a directory", shown(start));
    }
    let repo = GitRepo::open(start)?;
    let name = utf8_root(start, repo.root())?;
    let (selection, commits, untracked) = match selection {
        GitRequest::Rev(rev) => {
            let rev = repo.resolve_rev(rev)?;
            let commits = repo.pack(&[&rev.commit])?;
            (LocalSelection::Rev(rev), commits, Vec::new())
        }
        GitRequest::Diff(spec) => match repo.resolve_diff(spec)? {
            ResolvedDiff::Commits(diff) => {
                let commits = repo.pack(&[&diff.base, &diff.head])?;
                (LocalSelection::Diff(diff), commits, Vec::new())
            }
            ResolvedDiff::ToDisk { base } => {
                let WorkingTreePack {
                    commits,
                    tree,
                    untracked,
                    ..
                } = repo.pack_working_tree(&base, scan::DIFF_CONTEXT)?;
                (
                    LocalSelection::DiffToDisk(GitDiffToDisk { base, tree }),
                    commits,
                    untracked
                        .iter()
                        .map(|path| path.as_str().to_string())
                        .collect(),
                )
            }
        },
    };
    Ok((
        GitSource::LocalGitDir {
            path: name,
            git: selection,
        },
        untracked,
        Arc::new(commits),
    ))
}

/// What the GitHub client names itself.
fn github_user_agent() -> Result<api::UserAgent, Error> {
    Ok(api::UserAgent::try_new(crate::USER_AGENT)?)
}

async fn resolve_github(
    repo: &GithubRepo,
    selection: &GithubRequest,
    token: &Token,
) -> Result<(GitSource, Vec<String>, Arc<PackedCommits>), Error> {
    let client = api::Client::new(Some(repo.host().clone()), token, &github_user_agent()?)?;
    let selection = github_selection(selection, &client, repo).await?;
    let commits = match &selection {
        GithubSelection::Rev(rev) => fetched(repo, token, &[&rev.commit]).await?,
        GithubSelection::Diff(GitDiff { base, head }) => {
            fetched(repo, token, &[base, head]).await?
        }
        GithubSelection::PullRequest(GithubPullRequest { base, head, .. }) => {
            let (base, head) = (fetch::object_id(base), fetch::object_id(head));
            fetched(repo, token, &[&base, &head]).await?
        }
    };
    Ok((
        GitSource::GithubRepo {
            repo: repo.clone(),
            git: selection,
        },
        Vec::new(),
        commits,
    ))
}

/// The commit whose files `source` scans: a revision, or the head of a diff.
fn scanned_commit(source: &GitSource) -> GitObjectId {
    match source {
        GitSource::LocalGitDir {
            git: LocalSelection::Rev(GitRev { commit }),
            ..
        }
        | GitSource::GithubRepo {
            git: GithubSelection::Rev(GitRev { commit }),
            ..
        } => commit.clone(),
        GitSource::LocalGitDir {
            git: LocalSelection::Diff(GitDiff { head, .. }),
            ..
        }
        | GitSource::GithubRepo {
            git: GithubSelection::Diff(GitDiff { head, .. }),
            ..
        } => head.clone(),
        GitSource::LocalGitDir {
            git: LocalSelection::DiffToDisk(GitDiffToDisk { tree, .. }),
            ..
        } => tree.clone(),
        GitSource::GithubRepo {
            git: GithubSelection::PullRequest(GithubPullRequest { head, .. }),
            ..
        } => fetch::object_id(head),
    }
}

/// `untracked` lists the files a diff to disk found untracked; they are left out of the diff
/// and passed to the scan as untracked.
fn git_source(
    source: &GitSource,
    untracked: &[String],
    commits: Arc<PackedCommits>,
) -> Result<(GitFiles, Coverage), Error> {
    let between = |base: &GitObjectId, head: &GitObjectId, untracked: &[RepoPath]| {
        let mut diff = commits.changes_between_commits(base, head, scan::DIFF_CONTEXT, 0)?;
        diff.files.retain(|file| !untracked.contains(&file.path));
        Ok::<_, Error>(Coverage::Changes(git_files::changes(diff, untracked)?))
    };
    let id = scanned_commit(source);
    let coverage = match source {
        GitSource::LocalGitDir {
            git: LocalSelection::Rev(_),
            ..
        }
        | GitSource::GithubRepo {
            git: GithubSelection::Rev(_),
            ..
        } => Coverage::Everything,
        GitSource::LocalGitDir {
            git: LocalSelection::Diff(GitDiff { base, head }),
            ..
        }
        | GitSource::GithubRepo {
            git: GithubSelection::Diff(GitDiff { base, head }),
            ..
        } => between(base, head, &[])?,
        GitSource::LocalGitDir {
            git: LocalSelection::DiffToDisk(GitDiffToDisk { base, tree }),
            ..
        } => {
            let untracked = untracked
                .iter()
                .map(|path| RepoPath::new(path))
                .collect::<Result<Vec<_>, _>>()?;
            between(base, tree, &untracked)?
        }
        GitSource::GithubRepo {
            git: GithubSelection::PullRequest(GithubPullRequest { base, head, .. }),
            ..
        } => between(&fetch::object_id(base), &fetch::object_id(head), &[])?,
    };
    Ok((GitFiles { commits, id }, coverage))
}

/// Asks jev about every state of the files of `selection`; its findings and the scan's summary. Every answer
/// jev gives is kept in the client's caches, even when the scan fails.
async fn run_decision_scan(
    selection: scan::Selection<'_, impl files::Source>,
    client: &decision::api::Client,
    concurrency: Concurrency,
    coverage: &Coverage,
    name: &str,
) -> Result<(Vec<scan::Finding>, String), Error> {
    let run = async {
        let scanned = scan::scan(selection, coverage).await?;
        let reviewed = scan::review(&scanned, client, concurrency).await?;
        Ok::<_, ScanError>((scanned, reviewed))
    };
    let ran = run.await;
    let finished = client.finish();
    let (scanned, reviewed) = ran.map_err(scan_error)?;
    finished?;
    if !reviewed.failures.is_empty() {
        bail!(
            "jev-scan: {} jev requests failed:\n{}",
            reviewed.failures.len(),
            reviewed.failures.join("\n")
        );
    }
    let mut summary = format!(
        "{} states reviewed in {name}, {} findings, {} failures",
        scanned.states.len(),
        reviewed.findings.len(),
        reviewed.failures.len()
    );
    if !scanned.not_text.is_empty() {
        let paths: Vec<String> = scanned.not_text.iter().map(ToString::to_string).collect();
        summary.push_str(&format!(
            "\n{} files not reviewed, as they are not UTF-8 text: {}",
            paths.len(),
            paths.join(", ")
        ));
    }
    Ok((reviewed.findings, summary))
}

/// Prints the findings `review` reports: the confirmed ones when `verified`, else every one
/// not rejected. As text, the summary and verdict counts follow unless `quiet`. Returns how many
/// findings it reports.
fn print_review(
    review: &Review,
    verified: bool,
    summary: &str,
    format: Format,
    quiet: bool,
) -> Result<usize, Error> {
    let reported = if verified {
        review.confirmed()
    } else {
        review.unrejected()
    };
    match format {
        Format::Text => {
            let listing = output::findings_listing(reported.iter().copied());
            anstream::print!("{listing}");
            if !quiet {
                if !listing.is_empty() {
                    anstream::println!();
                }
                anstream::println!("{summary}");
                let mut verdicts = format!(
                    "{} findings confirmed, {} rejected",
                    review.count(Verdict::Confirmed),
                    review.count(Verdict::Rejected)
                );
                if review.pending() > 0 {
                    verdicts.push_str(&format!(", {} without a verdict", review.pending()));
                }
                anstream::println!("{verdicts}");
            }
        }
        Format::Json => writeln!(std::io::stdout(), "{}", output::review_json(review))?,
        Format::Md => {
            let templates = Templates::new().context("the markdown templates")?;
            let markdown = output::review_markdown(&templates, review, &reported)
                .context("the markdown review")?;
            writeln!(std::io::stdout(), "{markdown}")?
        }
    }
    Ok(reported.len())
}

fn exit_status(reported: usize, exit_zero: bool) -> u8 {
    if reported > 0 && !exit_zero {
        EXIT_FINDINGS
    } else {
        EXIT_CLEAN
    }
}

/// Makes `out` an empty directory for --checkout: creates it when it does not exist.
fn checkout_dir(out: &Path) -> Result<(), Error> {
    match std::fs::read_dir(out) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                bail!("--checkout: {} is not empty", shown(out));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(out).with_context(|| format!("--checkout: {}", shown(out)))?;
        }
        Err(e) => return Err(e).with_context(|| format!("--checkout: {}", shown(out))),
    }
    Ok(())
}

/// Writes the tree `files` reads into `out`, for --checkout.
fn write_checkout(files: &GitFiles, out: &Path) -> Result<(), Error> {
    files
        .commits
        .checkout(&files.id, out)
        .with_context(|| format!("--checkout: {}", shown(out)))
}

async fn github_selection(
    selection: &GithubRequest,
    client: &api::Client,
    repo: &GithubRepo,
) -> Result<GithubSelection, Error> {
    let commit = match selection {
        GithubRequest::PullRequest(number) => {
            let pull_request = client.pull_request(repo, *number).await?;
            return Ok(GithubSelection::PullRequest(GithubPullRequest {
                base: client
                    .merge_base(repo, &pull_request.target, &pull_request.head)
                    .await?,
                head: pull_request.head,
                number: *number,
            }));
        }
        GithubRequest::Diff(range) => {
            let mut base = client.commit(repo, &fetch::git_ref(&range.base)).await?;
            let head = client.commit(repo, &fetch::git_ref(&range.head)).await?;
            if range.from == DiffBase::MergeBase {
                base = client.merge_base(repo, &base, &head).await?;
            }
            return Ok(GithubSelection::Diff(GitDiff {
                base: fetch::object_id(&base),
                head: fetch::object_id(&head),
            }));
        }
        GithubRequest::Rev(rev) => client.commit(repo, &fetch::git_ref(rev)).await?,
        GithubRequest::DefaultBranch => client.default_branch_head(repo).await?,
    };
    Ok(GithubSelection::Rev(GitRev {
        commit: fetch::object_id(&commit),
    }))
}

async fn fetched(
    repo: &GithubRepo,
    token: &Token,
    commits: &[&GitObjectId],
) -> Result<Arc<PackedCommits>, Error> {
    let pack = fetch::fetch(repo, Some(token), commits).await?;
    Ok(Arc::new(PackedCommits::new(pack)?))
}

async fn cmd_auth(action: AuthAction, credentials: &agent::Credentials) -> Result<u8, Error> {
    let text = match action {
        AuthAction::Login { device_code } => {
            agent::chatgpt_login(credentials, device_code).await?;
            "Signed in to ChatGPT.".to_string()
        }
        AuthAction::Logout => if agent::chatgpt_logout(credentials).await? {
            "Signed out of ChatGPT."
        } else {
            "Not signed in to ChatGPT."
        }
        .to_string(),
        AuthAction::List => {
            let file = credentials.chatgpt_file();
            let mut lines = vec![if file.is_file() {
                format!("Signed in to ChatGPT: {}", shown(&file))
            } else {
                "Not signed in to ChatGPT.".to_string()
            }];
            for name in agent::chatgpt_token_variables() {
                if std::env::var_os(name).is_some_and(|value| !value.is_empty()) {
                    lines.push(format!(
                        "{name} is set, and is used instead of the sign-in."
                    ));
                }
            }
            lines.join("\n")
        }
    };
    writeln!(std::io::stdout(), "{text}")?;
    Ok(EXIT_CLEAN)
}

fn cmd_sessions() -> Result<u8, Error> {
    let mut out = String::new();
    for listed in Sessions::in_data_dir()?.list()? {
        match listed.state {
            Ok((header, stage)) => {
                let model = header
                    .agent_model
                    .map_or_else(|| "no agent model".to_string(), |v| v.model);
                out.push_str(&format!(
                    "{}  {}  {stage}  {}  ({model})\n",
                    listed.id, header.created, header.request
                ));
            }
            Err(e) => out.push_str(&format!("{}  {e:#}\n", listed.id)),
        }
    }
    write!(std::io::stdout(), "{out}")?;
    Ok(EXIT_CLEAN)
}

fn cmd_show(id: SessionId, format: Format) -> Result<u8, Error> {
    let session = Sessions::in_data_dir()?.open(id)?;
    let Some((summary, review)) = session.review()? else {
        bail!(
            "session {id} has not finished its scan; resume it with `{} resume --session {id}`",
            crate::APP_NAME
        );
    };
    let verified = session.header()?.agent_model.is_some();
    print_review(&review, verified, &summary, format, false)?;
    Ok(EXIT_CLEAN)
}

async fn run(cli: Cli) -> Result<u8, Error> {
    let environment = Environment::read(cli.env_file.as_deref())?;
    let github_token = |token: Option<Token>| token.or_else(|| environment.github_token.clone());
    match cli.command {
        Command::Scan {
            path,
            no_ignore,
            scan,
            ..
        } => {
            if !path.exists() {
                bail!("{}: no such file or directory", shown(&path));
            }
            let scanning = Scanning::Disk {
                path: absolute(&path)?,
                no_ignore,
            };
            start(scan, scanning, &environment).await
        }
        Command::ScanGit {
            repository,
            rev,
            diff,
            checkout,
            scan,
        } => {
            let start_dir = match repository {
                Some(dir) => dir,
                None => std::env::current_dir().context("current directory")?,
            };
            let selection = match (rev, diff) {
                (Some(rev), None) => GitRequest::Rev(rev),
                (None, Some(diff)) => GitRequest::Diff(diff),
                _ => bail!("scan-git: give one of --rev and --diff"),
            };
            let scanning = Scanning::Git {
                repository: absolute(&start_dir)?,
                selection,
                checkout: checkout.as_deref(),
            };
            start(scan, scanning, &environment).await
        }
        Command::ScanGithub {
            github,
            github_host,
            github_token: token,
            rev,
            diff,
            pr,
            checkout,
            scan,
        } => {
            let token = github_token(token)
                .ok_or_else(|| anyhow!("Give --github-token or set {GITHUB_TOKEN}."))?;
            let client = api::Client::new(
                github_host.or_else(|| environment.github_host.clone()),
                &token,
                &github_user_agent()?,
            )?;
            let selection = match (rev, diff, pr) {
                (None, None, None) => GithubRequest::DefaultBranch,
                (Some(rev), None, None) => GithubRequest::Rev(rev),
                (None, Some(diff), None) => GithubRequest::Diff(diff),
                (None, None, Some(pr)) => GithubRequest::PullRequest(pr),
                _ => bail!("scan-github: give at most one of --rev, --diff and --pr"),
            };
            let scanning = Scanning::Github {
                repo: GithubRepo::new(client.host().clone(), github),
                selection,
                token: &token,
                checkout: checkout.as_deref(),
            };
            start(scan, scanning, &environment).await
        }
        Command::Resume {
            session,
            github_token: token,
            run,
        } => resume(session, &run, github_token(token).as_ref(), &environment).await,
        Command::Sessions => cmd_sessions(),
        Command::Show { session, format } => cmd_show(session, format),
        Command::Auth { action } => cmd_auth(action, &agent::Credentials::in_config_dir()?).await,
        Command::Docs { topic } => {
            let text = match topic {
                Some(topic) => topic.text()?,
                None => Topic::listing(),
            };
            anstream::print!("{text}");
            Ok(EXIT_CLEAN)
        }
    }
}

pub async fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::from(cli.log_level))
        .with_writer(std::io::stderr)
        .with_target(false)
        .without_time()
        .init();
    if rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .is_err()
    {
        eprintln!("error: another TLS crypto provider is already installed");
        return ExitCode::from(EXIT_ERROR);
    }
    match run(cli).await {
        Ok(status) => ExitCode::from(status),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(EXIT_ERROR)
        }
    }
}
