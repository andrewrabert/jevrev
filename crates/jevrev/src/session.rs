//! Sessions: one redb file per scan that saves each step as it happens, so the scan can resume.

use std::ffi::OsStr;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, anyhow, bail};
use redb::{Database, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition};
use rig_agent::run::AgentRun;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::decision::cache::{self, Cache};
use crate::rules::RuleFile;
use crate::{Error, scan};
use jevrev_git::{DiffRange, GitDiff, GitDiffSpec, GitDiffToDisk, GitRev, GitRevision};
use jevrev_github::pull_request::GithubPullRequest;
use jevrev_github::repo::GithubRepo;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, strum::Display,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Verdict {
    Confirmed,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Judgment {
    pub verdict: Verdict,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Finding {
    pub finding: scan::Finding,
    /// The finding's number in its session, from 1, which the agent model names it by.
    #[serde(skip)]
    pub index: NonZeroU64,
    pub judgment: Option<Judgment>,
}

impl Finding {
    #[must_use]
    pub fn verdict(&self) -> Option<Verdict> {
        self.judgment.as_ref().map(|j| j.verdict)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LocalSelection {
    Diff(GitDiff),
    DiffToDisk(GitDiffToDisk),
    Rev(GitRev),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GithubSelection {
    PullRequest(GithubPullRequest),
    Diff(GitDiff),
    Rev(GitRev),
}

/// The source a review names: a directory on disk, a local git repository, or a GitHub repo,
/// with the commits it resolved to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Source {
    GithubRepo {
        repo: GithubRepo,
        git: GithubSelection,
    },
    LocalGitDir {
        path: String,
        git: LocalSelection,
    },
    LocalDir {
        path: String,
    },
}

impl Source {
    /// The source's name in a scan's summary.
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Source::GithubRepo { repo, .. } => format!("{}/{}", repo.host(), repo.name()),
            Source::LocalGitDir { path, .. } | Source::LocalDir { path } => path.clone(),
        }
    }
}

/// The variants of [`Source`] that scan commits, saved in a session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GitSource {
    GithubRepo {
        repo: GithubRepo,
        git: GithubSelection,
    },
    LocalGitDir {
        path: String,
        git: LocalSelection,
    },
}

impl From<GitSource> for Source {
    fn from(source: GitSource) -> Source {
        match source {
            GitSource::GithubRepo { repo, git } => Source::GithubRepo { repo, git },
            GitSource::LocalGitDir { path, git } => Source::LocalGitDir { path, git },
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Review {
    pub source: Source,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub findings: Vec<Finding>,
}

impl Review {
    #[must_use]
    pub fn confirmed(&self) -> Vec<&Finding> {
        self.findings
            .iter()
            .filter(|f| f.verdict() == Some(Verdict::Confirmed))
            .collect()
    }

    /// The findings no verdict rejects: the confirmed ones and those without a verdict.
    #[must_use]
    pub fn unrejected(&self) -> Vec<&Finding> {
        self.findings
            .iter()
            .filter(|f| f.verdict() != Some(Verdict::Rejected))
            .collect()
    }

    #[must_use]
    pub fn count(&self, verdict: Verdict) -> usize {
        self.findings
            .iter()
            .filter(|f| f.verdict() == Some(verdict))
            .count()
    }

    #[must_use]
    pub fn pending(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.judgment.is_none())
            .count()
    }
}

/// A session's id: a random UUID, which names its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(uuid::Uuid);

impl SessionId {
    #[must_use]
    pub fn random() -> SessionId {
        SessionId(uuid::Uuid::new_v4())
    }

    pub fn try_new(value: impl AsRef<OsStr>) -> Result<SessionId, Error> {
        let value = value.as_ref();
        value
            .to_str()
            .and_then(|text| uuid::Uuid::try_parse(text).ok())
            .map(SessionId)
            .ok_or_else(|| anyhow!("{value:?} is not a session id"))
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

/// What a session scans, as its command was given it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Request {
    /// `scan`: an absolute path.
    Disk { path: PathBuf, no_ignore: bool },
    /// `scan-git`: the absolute directory the repository is found from, and what of it.
    Git {
        repository: PathBuf,
        selection: GitRequest,
    },
    /// `scan-github`: the repo on its host, and what of it.
    Github {
        repo: GithubRepo,
        selection: GithubRequest,
    },
}

/// What of a git repository `scan-git` scans.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GitRequest {
    /// --rev: the files at a revision.
    Rev(GitRevision),
    /// --diff: a diff.
    Diff(GitDiffSpec),
}

/// What of a GitHub repo `scan-github` scans.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum GithubRequest {
    /// The files at the head of the default branch.
    DefaultBranch,
    /// --rev: the files at a revision.
    Rev(GitRevision),
    /// --diff: a diff.
    Diff(DiffRange),
    /// --pr: a pull request's changes.
    PullRequest(NonZeroU64),
}

impl std::fmt::Display for GitRequest {
    /// The flag that asks for it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitRequest::Rev(rev) => write!(f, "--rev {rev}"),
            GitRequest::Diff(diff) => write!(f, "--diff {diff}"),
        }
    }
}

impl std::fmt::Display for GithubRequest {
    /// The flag that asks for it; none for the default branch.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GithubRequest::DefaultBranch => Ok(()),
            GithubRequest::Rev(rev) => write!(f, "--rev {rev}"),
            GithubRequest::Diff(diff) => write!(f, "--diff {diff}"),
            GithubRequest::PullRequest(number) => write!(f, "--pr {number}"),
        }
    }
}

impl std::fmt::Display for Request {
    /// The request as the command that makes it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Request::Disk { path, no_ignore } => {
                write!(f, "scan {}", path.display())?;
                if *no_ignore {
                    f.write_str(" --no-ignore")?;
                }
                Ok(())
            }
            Request::Git {
                repository,
                selection,
            } => write!(
                f,
                "scan-git --repository {} {selection}",
                repository.display()
            ),
            Request::Github { repo, selection } => {
                write!(
                    f,
                    "scan-github {} --github-host {}",
                    repo.name(),
                    repo.host()
                )?;
                match selection {
                    GithubRequest::DefaultBranch => Ok(()),
                    selection => write!(f, " {selection}"),
                }
            }
        }
    }
}

/// The model that judges a session's findings, as rig names it: `vendor/model`. Never a key.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentModel {
    pub model: String,
}

/// What a session was started with.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Header {
    /// When the session started.
    pub created: jiff::Timestamp,
    pub request: Request,
    /// The directories the rule sets are read from.
    pub rules: Vec<PathBuf>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    /// The decision model asked.
    pub decision_model: String,
    /// The model that judges the findings, or none when the run skips the agent.
    pub agent_model: Option<AgentModel>,
}

/// What a session saves once its source is resolved: the path on disk, or the commits and the
/// untracked files a diff to disk found.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Resolved {
    /// Files on disk, at the absolute path.
    Disk { path: String },
    /// Commits, and the files on disk a diff to them found untracked.
    Git {
        source: Box<GitSource>,
        untracked: Vec<String>,
    },
}

impl Resolved {
    #[must_use]
    pub fn source(&self) -> Source {
        match self {
            Resolved::Disk { path } => Source::LocalDir { path: path.clone() },
            Resolved::Git { source, .. } => GitSource::clone(source).into(),
        }
    }
}

/// A resolved source as saved: with the pack of its commits, if it has any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSource {
    pub resolved: Resolved,
    pub pack: Option<Vec<u8>>,
}

/// How far a session has gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// Its rule sets are not saved yet.
    Rules,
    /// Its source is not resolved yet.
    Source,
    /// Jev has not answered every question yet.
    Decision,
    /// The findings, some without a verdict.
    Agent {
        confirmed: usize,
        rejected: usize,
        pending: usize,
    },
    /// Every finding has a verdict.
    Done { confirmed: usize, rejected: usize },
}

impl std::fmt::Display for Stage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stage::Rules => f.write_str("reading the rule sets"),
            Stage::Source => f.write_str("reading the source"),
            Stage::Decision => f.write_str("asking jev"),
            Stage::Agent {
                confirmed,
                rejected,
                pending,
            } => write!(
                f,
                "judging: {confirmed} confirmed, {rejected} rejected, {pending} pending"
            ),
            Stage::Done {
                confirmed,
                rejected,
            } => write!(f, "done: {confirmed} confirmed, {rejected} rejected"),
        }
    }
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, Error> {
    postcard::to_stdvec(value)
        .with_context(|| format!("a {} does not encode", std::any::type_name::<T>()))
}

/// A value a session kept, decoded.
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    postcard::from_bytes(bytes)
        .with_context(|| format!("a stored {} does not decode", std::any::type_name::<T>()))
}

const HEADER: TableDefinition<(), &[u8]> = TableDefinition::new("header");
const RULES: TableDefinition<u64, &[u8]> = TableDefinition::new("rules");
const RESOLVED: TableDefinition<(), &[u8]> = TableDefinition::new("resolved");
const PACK: TableDefinition<(), &[u8]> = TableDefinition::new("pack");
const SUMMARY: TableDefinition<(), &str> = TableDefinition::new("summary");
const FINDINGS: TableDefinition<u64, &[u8]> = TableDefinition::new("findings");
const VERDICTS: TableDefinition<u64, &[u8]> = TableDefinition::new("verdicts");
/// The agent model's run, saved as rig's JSON. The JSON keeps each provider response as the
/// provider sent it.
const AGENT_RUN: TableDefinition<(), &str> = TableDefinition::new("agent_run");

/// The directory of every session.
#[derive(Debug, Clone)]
pub struct Sessions {
    dir: PathBuf,
}

/// A session as `sessions` lists it: its header and stage, or why it could not be read.
pub struct Listed {
    pub id: SessionId,
    pub state: Result<(Header, Stage), Error>,
}

impl Sessions {
    #[must_use]
    pub fn new(dir: PathBuf) -> Sessions {
        Sessions { dir }
    }

    /// The sessions in jevrev's directory of the user's data directory, such as
    /// ~/.local/share/jevrev/sessions.
    pub fn in_data_dir() -> Result<Sessions, Error> {
        use etcetera::BaseStrategy as _;
        let base = etcetera::choose_base_strategy().context("the user's data directory")?;
        Ok(Sessions::new(
            base.data_dir().join(crate::APP_NAME).join("sessions"),
        ))
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, id: SessionId) -> PathBuf {
        self.dir.join(format!("{id}.redb"))
    }

    /// Starts a session of `header`, under a new id.
    pub fn create(&self, header: &Header) -> Result<Session, Error> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("sessions: {}", self.dir.display()))?;
        let id = SessionId::random();
        let path = self.path(id);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("session {id}: {}", path.display()))?;
        let session = Session::open(id, path)?;
        session
            .write(|write| {
                write
                    .open_table(HEADER)?
                    .insert((), encode(header)?.as_slice())?;
                Ok(())
            })
            .with_context(|| format!("session {id}"))?;
        Ok(session)
    }

    pub fn open(&self, id: SessionId) -> Result<Session, Error> {
        let path = self.path(id);
        if !path.is_file() {
            bail!("no session {id} in {}", self.dir.display());
        }
        let session = Session::open(id, path)?;
        session.header()?;
        Ok(session)
    }

    /// Every session, oldest first; those that could not be read last.
    pub fn list(&self) -> Result<Vec<Listed>, Error> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("sessions: {}", self.dir.display())),
        };
        let mut listed = Vec::new();
        for entry in entries {
            let path = entry
                .with_context(|| format!("sessions: {}", self.dir.display()))?
                .path();
            if path.extension() != Some(OsStr::new("redb")) {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|stem| SessionId::try_new(stem).ok())
            else {
                continue;
            };
            let state = Session::open(id, path)
                .and_then(|session| Ok((session.header()?, session.stage()?)));
            listed.push(Listed { id, state });
        }
        listed.sort_by_key(|listed| {
            let created = listed.state.as_ref().ok().map(|(header, _)| header.created);
            (listed.state.is_err(), created, listed.id)
        });
        Ok(listed)
    }
}

/// One session, open. Other processes may open it too, as `sessions` and `show` do to read it
/// while it runs.
#[derive(Clone)]
pub struct Session {
    id: SessionId,
    path: PathBuf,
    db: Arc<Database>,
}

impl Session {
    fn open(id: SessionId, path: PathBuf) -> Result<Session, Error> {
        let db =
            cache::database(&path).map_err(|e| anyhow!("session {id}: {}: {e}", path.display()))?;
        Ok(Session {
            id,
            path,
            db: Arc::new(db),
        })
    }

    #[must_use]
    pub fn id(&self) -> SessionId {
        self.id
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read<T>(
        &self,
        run: impl FnOnce(&redb::ReadTransaction) -> Result<T, Error>,
    ) -> Result<T, Error> {
        run(&self.db.begin_read()?).with_context(|| format!("session {}", self.id))
    }

    fn write(
        &self,
        run: impl FnOnce(&redb::WriteTransaction) -> Result<(), Error>,
    ) -> Result<(), Error> {
        (|| {
            let write = self.db.begin_write()?;
            run(&write)?;
            write.commit()?;
            Ok::<_, Error>(())
        })()
        .with_context(|| format!("session {}", self.id))
    }

    pub fn header(&self) -> Result<Header, Error> {
        self.read(|read| one(read, HEADER, decode)?.ok_or_else(|| anyhow!("no header")))
    }

    /// Records `agent_model` as the model the session's findings are judged by from now on, or
    /// that none judges them.
    pub fn set_agent_model(&self, agent_model: Option<&AgentModel>) -> Result<(), Error> {
        let mut header = self.header()?;
        header.agent_model = agent_model.cloned();
        self.write(|write| {
            write
                .open_table(HEADER)?
                .insert((), encode(&header)?.as_slice())?;
            Ok(())
        })
    }

    /// The rule set files, once saved.
    pub fn rules(&self) -> Result<Option<Vec<RuleFile>>, Error> {
        self.read(|read| {
            let Some(table) = present(read.open_table(RULES))? else {
                return Ok(None);
            };
            let files = table
                .iter()?
                .map(|entry| decode(entry?.1.value()))
                .collect::<Result<_, Error>>()?;
            Ok(Some(files))
        })
    }

    pub fn save_rules(&self, files: &[RuleFile]) -> Result<(), Error> {
        self.write(|write| {
            let mut table = write.open_table(RULES)?;
            for (n, file) in files.iter().enumerate() {
                table.insert(n as u64, encode(file)?.as_slice())?;
            }
            Ok(())
        })
    }

    /// The resolved source and the pack of its commits, if it has one, once saved.
    pub fn resolved(&self) -> Result<Option<SavedSource>, Error> {
        self.read(|read| {
            let Some(resolved) = one(read, RESOLVED, decode)? else {
                return Ok(None);
            };
            let pack = one(read, PACK, |pack| Ok(pack.to_vec()))?;
            Ok(Some(SavedSource { resolved, pack }))
        })
    }

    pub fn save_resolved(&self, resolved: &Resolved, pack: Option<&[u8]>) -> Result<(), Error> {
        self.write(|write| {
            write
                .open_table(RESOLVED)?
                .insert((), encode(resolved)?.as_slice())?;
            if let Some(pack) = pack {
                write.open_table(PACK)?.insert((), pack)?;
            }
            Ok(())
        })
    }

    pub fn cache(&self) -> Result<Cache, Error> {
        Cache::over(Arc::clone(&self.db)).with_context(|| format!("session {}", self.id))
    }

    /// Saves the scan's findings, numbered from 1 in their order, and its summary.
    pub fn save_findings(&self, findings: &[scan::Finding], summary: &str) -> Result<(), Error> {
        self.write(|write| {
            let mut table = write.open_table(FINDINGS)?;
            for (n, finding) in findings.iter().enumerate() {
                table.insert(n as u64 + 1, encode(finding)?.as_slice())?;
            }
            write.open_table(SUMMARY)?.insert((), summary)?;
            Ok(())
        })
    }

    /// The scan's summary and its review, with the verdicts given so far, once the findings
    /// are saved.
    pub fn review(&self) -> Result<Option<(String, Review)>, Error> {
        let header = self.header()?;
        self.read(|read| {
            let Some(summary) = one(read, SUMMARY, |summary| Ok(summary.to_string()))? else {
                return Ok(None);
            };
            let source = one(read, RESOLVED, decode::<Resolved>)?
                .ok_or_else(|| anyhow!("findings, but no source"))?
                .source();
            let verdicts = present(read.open_table(VERDICTS))?;
            let mut findings = Vec::new();
            if let Some(table) = present(read.open_table(FINDINGS))? {
                for (position, entry) in table.iter()?.enumerate() {
                    let (index, finding) = entry?;
                    let index = index.value();
                    if index != position as u64 + 1 {
                        bail!("finding {index} follows finding {position}");
                    }
                    let judgment = match &verdicts {
                        Some(verdicts) => verdicts
                            .get(index)?
                            .map(|judgment| decode(judgment.value()))
                            .transpose()?,
                        None => None,
                    };
                    findings.push(Finding {
                        finding: decode(finding.value())
                            .with_context(|| format!("finding {index}"))?,
                        index: NonZeroU64::new(index)
                            .ok_or_else(|| anyhow!("a finding numbered 0"))?,
                        judgment,
                    });
                }
            }
            if let Some(verdicts) = &verdicts
                && let Some(entry) = verdicts.iter()?.next_back()
            {
                let index = entry?.0.value();
                if index > findings.len() as u64 {
                    bail!("verdict for finding {index}, which does not exist");
                }
            }
            Ok(Some((
                summary,
                Review {
                    source,
                    include: header.include,
                    exclude: header.exclude,
                    findings,
                },
            )))
        })
    }

    /// Records `judgment` as the verdict of finding `index`.
    pub fn judge(&self, index: u64, judgment: &Judgment) -> Result<(), JudgeError> {
        let stored = |e: Error| JudgeError::Store(e.context(format!("session {}", self.id)));
        let write = self.db.begin_write().map_err(|e| stored(e.into()))?;
        {
            let findings = write.open_table(FINDINGS).map_err(|e| stored(e.into()))?;
            if findings.get(index).map_err(|e| stored(e.into()))?.is_none() {
                let count = findings.len().map_err(|e| stored(e.into()))?;
                return Err(JudgeError::NoFinding { index, count });
            }
            let mut verdicts = write.open_table(VERDICTS).map_err(|e| stored(e.into()))?;
            if let Some(judged) = verdicts.get(index).map_err(|e| stored(e.into()))? {
                let judged: Judgment = decode(judged.value()).map_err(stored)?;
                return Err(JudgeError::Judged {
                    index,
                    verdict: judged.verdict,
                });
            }
            verdicts
                .insert(index, encode(judgment).map_err(stored)?.as_slice())
                .map_err(|e| stored(e.into()))?;
        }
        write.commit().map_err(|e| stored(e.into()))
    }

    /// The agent model's run as last saved, to carry on from where it stopped.
    pub fn agent_run(&self) -> Result<Option<AgentRun>, Error> {
        self.read(|read| {
            one(read, AGENT_RUN, |json| {
                serde_json::from_str(json).context("the saved agent run does not load")
            })
        })
    }

    /// Saves `run` as the agent model's run, in place of the one saved before.
    pub fn save_agent_run(&self, run: &AgentRun) -> Result<(), Error> {
        let json = serde_json::to_string(run).context("the agent run does not encode")?;
        self.write(|write| {
            write.open_table(AGENT_RUN)?.insert((), json.as_str())?;
            Ok(())
        })
    }

    /// How far the session has gone.
    pub fn stage(&self) -> Result<Stage, Error> {
        if self.rules()?.is_none() {
            return Ok(Stage::Rules);
        }
        if self.resolved()?.is_none() {
            return Ok(Stage::Source);
        }
        let Some((_, review)) = self.review()? else {
            return Ok(Stage::Decision);
        };
        let confirmed = review.count(Verdict::Confirmed);
        let rejected = review.count(Verdict::Rejected);
        Ok(match review.pending() {
            0 => Stage::Done {
                confirmed,
                rejected,
            },
            pending => Stage::Agent {
                confirmed,
                rejected,
                pending,
            },
        })
    }
}

/// The value of the table `definition` of one row, through `map`, or none when there is none yet.
fn one<V: redb::Value + 'static, T>(
    read: &redb::ReadTransaction,
    definition: TableDefinition<(), V>,
    map: impl for<'a> FnOnce(V::SelfType<'a>) -> Result<T, Error>,
) -> Result<Option<T>, Error> {
    let Some(table) = present(read.open_table(definition))? else {
        return Ok(None);
    };
    table.get(())?.map(|guard| map(guard.value())).transpose()
}

/// The table, or none when it does not exist yet.
fn present<T>(table: Result<T, redb::TableError>) -> Result<Option<T>, Error> {
    match table {
        Ok(table) => Ok(Some(table)),
        Err(redb::TableError::TableDoesNotExist(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JudgeError {
    #[error("index: {index} is not in 1..{count}")]
    NoFinding { index: u64, count: u64 },
    #[error("index: finding {index} is already {verdict}")]
    Judged { index: u64, verdict: Verdict },
    #[error("{0:#}")]
    Store(Error),
}
