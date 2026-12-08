use anyhow::{Context, anyhow, bail};
use std::ffi::OsString;
use std::io::Write;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use clap::builder::{OsStringValueParser, TypedValueParser};
use jevrev_github::api;
use jevrev_github::credentials::Token;
use jevrev_github::pull_request::GithubPullRequest;
use jevrev_github::repo::{GithubHost, GithubRepo, GithubRepoName};

use crate::agent::{self, Agent};
use crate::decision::{
    self,
    api::{ApiKey, BaseUrl, Model, Timeout},
    cache::{Cache, CacheFile},
};
use crate::disk::{Disk, IgnoreFiles};
use crate::files::{self, ReadTextError};
use crate::git_files::{self, GitFiles};
use crate::github_fetch as fetch;
use crate::gitignore::Spec;
use crate::scan::{self, Concurrency, Coverage, ScanError, ScanScope};
use crate::session::{
    AgentModel, GitRequest, GitSource, GithubRequest, GithubSelection, Header, LocalSelection,
    Request, Resolved, Review, SavedSource, Session, SessionId, Sessions, Source, Verdict,
};
use crate::source_path::SourcePath;
use crate::templates::Templates;
use crate::{Error, output};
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

fn after_help() -> String {
    format!(
        "\
SESSIONS:
  Every scan starts a session, and prints its id on stderr, before it does anything else.
  The session, a file in jevrev's data directory such as ~/.local/share/jevrev/sessions,
  keeps the rule sets, the scanned commits, each jev answer and each verdict as it arrives,
  so a scan that fails or is stopped goes on where it stopped with
    jevrev resume --session ID
  jevrev sessions lists the sessions, and jevrev show --session ID prints one's findings.

Run `jevrev COMMAND --help` for each command's options.

ENVIRONMENT:
  Every [env: NAME] a flag shows is read when the flag is not given. --env-file or
  {ENV_FILE} names a dotenv file of those variables; a variable the environment sets
  wins over the file. A missing, unreadable or malformed file is an error.

EXIT STATUS:
  0  No confirmed findings, or --exit-zero
  1  Confirmed findings
  2  Any error"
    )
}

#[derive(Debug, clap::Parser)]
#[command(
    name = crate::APP_NAME,
    version = crate::APP_VERSION,
    about = "Run jev over a directory, a git repository or a GitHub pull request, have a model confirm or reject each of its findings, and print the confirmed ones. Exits 0 with no confirmed findings, 1 with confirmed findings, and 2 on any error.",
    after_help = after_help()
)]
struct Cli {
    #[arg(long, value_name = "PATH", global = true, help = format!("Dotenv file of the variables the flags read [env: {ENV_FILE}]"))]
    env_file: Option<PathBuf>,
    /// Least severe level of the log written to stderr
    #[arg(long, value_name = "LEVEL", global = true, default_value = "warn")]
    log_level: LogLevel,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Scan a file or directory on disk, in a git repository or not, and print the confirmed findings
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
        group(clap::ArgGroup::new("selection").multiple(false).args(["rev", "diff", "pr"]))
    )]
    ScanGithub {
        /// GitHub repo to scan; findings are relative to its top
        #[arg(value_name = "ORG/NAME", value_parser = OsStringValueParser::new().try_map(GithubRepoName::parse))]
        github: GithubRepoName,
        #[arg(long, value_parser = OsStringValueParser::new().try_map(GithubHost::try_new), help = format!("GitHub host [default: github.com] [env: {GITHUB_HOST}]"))]
        github_host: Option<GithubHost>,
        #[arg(long, value_parser = OsStringValueParser::new().try_map(Token::try_new), help = format!("GitHub token [env: {GITHUB_TOKEN}]"))]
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
    /// Continue a session where it stopped, with its saved rule sets, source, decision model and patterns, and print the confirmed findings. The judging model is chosen afresh, as for a scan
    Resume {
        #[arg(long, value_name = "ID", value_parser = OsStringValueParser::new().try_map(SessionId::try_new), help = "The session's id")]
        session: SessionId,
        #[arg(long, value_parser = OsStringValueParser::new().try_map(Token::try_new), help = format!("GitHub token, needed only while a scan-github session has not fetched its commits [env: {GITHUB_TOKEN}]"))]
        github_token: Option<Token>,
        #[command(flatten)]
        run: RunArgs,
    },
    /// List the sessions, oldest first: each one's id, start, stage and command
    Sessions,
    /// Print a session's findings, as a scan does; a session still being judged shows the verdicts given so far
    Show {
        #[arg(long, value_name = "ID", value_parser = OsStringValueParser::new().try_map(SessionId::try_new), help = "The session's id")]
        session: SessionId,
        /// Print the confirmed findings as a listing, the whole review as JSON, or the confirmed findings as markdown [default: text]
        #[arg(long, value_enum, default_value_t = Format::Text, hide_default_value = true)]
        format: Format,
    },
    /// Manage the ChatGPT sign-in, kept in jevrev's directory of the user's configuration directory, such as ~/.config/jevrev/auth
    Auth {
        #[command(subcommand)]
        action: AuthAction,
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
        help = format!("Directory of rule sets jev-scan reviews against; repeat for more directories; replaces {RULES}, a list of directories in the system's path-list syntax [env: {RULES}]")
    )]
    rules: Vec<PathBuf>,
    #[arg(long, help_heading = "Decision", value_parser = OsStringValueParser::new().try_map(Model::try_new), help = format!("Decision model to ask [default: jev-latest] [env: {DECISION_MODEL}]"))]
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
    #[arg(long, help_heading = "Decision", value_parser = OsStringValueParser::new().try_map(ApiKey::try_new), help = format!("TypeSafe API key [env: {API_KEY}]"))]
    api_key: Option<ApiKey>,
    #[arg(long, help_heading = "Decision", value_parser = OsStringValueParser::new().try_map(BaseUrl::try_new), help = format!("TypeSafe API base URL, an absolute URL [default: https://api.typesafe.ai] [env: {BASE_URL}]"))]
    base_url: Option<BaseUrl>,
    #[arg(long, help_heading = "Decision", value_parser = OsStringValueParser::new().try_map(Timeout::try_new), help = format!("Seconds each request to the TypeSafe API may take; inf for no limit [default: 90] [env: {TIMEOUT}]"))]
    timeout: Option<Timeout>,
    #[arg(short, long, help_heading = "Decision", value_name = "N", value_parser = OsStringValueParser::new().try_map(Concurrency::try_new), help = format!("Most jev requests in flight at once [default: {}] [env: {CONCURRENCY}]", Concurrency::default()))]
    concurrency: Option<Concurrency>,
    #[arg(long, help_heading = "Decision", value_name = "FILE", value_parser = OsStringValueParser::new().try_map(CacheFile::try_new), help = format!("Database file of a jev response cache shared by every session, created as needed; each session keeps its own answers regardless [env: {CACHE}]"))]
    cache: Option<CacheFile>,
    /// Exit 0 even when findings are confirmed
    #[arg(long)]
    exit_zero: bool,
    /// Print the findings and nothing else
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
    #[arg(long, value_name = "VENDOR/MODEL", value_parser = OsStringValueParser::new().try_map(agent::ModelReference::try_new), help = format!("Model that judges the findings, as rig names it, such as anthropic/claude-opus-5-5, openai/gpt-5, llamacpp/qwen3 or chatgpt/gpt-6.2-sol; its key and base URL are read from its vendor's own variables, such as ANTHROPIC_API_KEY and OPENAI_BASE_URL, and chatgpt's from the sign-in of auth login when CHATGPT_ACCESS_TOKEN is unset [env: {AGENT_MODEL}]"))]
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
