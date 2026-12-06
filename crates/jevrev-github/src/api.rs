use std::num::{NonZeroU64, NonZeroUsize};
use std::time::Duration;

use http::HeaderValue;
use octocrab::service::middleware::auth_header::AuthHeaderLayer;
use octocrab::service::middleware::base_uri::BaseUriLayer;
use octocrab::service::middleware::reqwest_connector::ReqwestConnector;
use octocrab::{AuthState, Octocrab, OctocrabBuilder};

use crate::commit::{CommitSha, InvalidCommitSha, InvalidRef, Ref};
use crate::credentials::Token;
use crate::pull_request::{GithubPullRequest, PullRequest, User};
use crate::repo::{GithubHost, GithubRepo};

const DEFAULT_HOST: &str = "github.com";
const DEFAULT_API: &str = "https://api.github.com";
const UPLOADS: &str = "https://uploads.github.com";

const ADD_FILE_THREAD: &str = "
mutation($review: ID!, $path: String!, $body: String!) {
  addPullRequestReviewThread(input: {
    pullRequestReviewId: $review, path: $path, body: $body, subjectType: FILE
  }) { thread { id } }
}
";

const TIMEOUT: Duration = Duration::from_secs(300);

pub const REVIEW_DIFF_CONTEXT: u32 = 3;
pub const REVIEW_INTER_HUNK_CONTEXT: u32 = 1;

/// A review to submit: its body, its comments on lines of the diff, and its
/// comments on whole files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewDraft {
    pub body: String,
    pub line_comments: Vec<DraftLineComment>,
    pub file_comments: Vec<DraftFileComment>,
}

/// A comment on lines `start_line..=line` (or on `line` alone) of a file's new side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftLineComment {
    pub path: String,
    pub body: String,
    pub line: NonZeroUsize,
    pub start_line: Option<NonZeroUsize>,
}

/// A comment on a whole file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftFileComment {
    pub path: String,
    pub body: String,
}

#[derive(Clone)]
pub struct Client {
    host: GithubHost,
    rest: Octocrab,
    graphql: Octocrab,
    rest_base: url::Url,
}

#[derive(Debug)]
pub enum Error {
    Client(Box<reqwest::Error>),
    Token(http::header::InvalidHeaderValue),
    Request {
        what: String,
        source: Box<octocrab::Error>,
    },
    Sha {
        what: String,
        source: InvalidCommitSha,
    },
    NoAuthor {
        number: NonZeroU64,
    },
    NoDefaultBranch,
    DefaultBranch(InvalidRef),
    NoThread,
    Abandoned {
        review: u64,
        delete: Box<octocrab::Error>,
        source: Box<Error>,
    },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Client(_) => f.write_str("GitHub client"),
            Error::Token(_) => f.write_str("the GitHub token cannot be sent in a header"),
            Error::Request { what, .. } | Error::Sha { what, .. } => f.write_str(what),
            Error::NoAuthor { number } => write!(f, "pull request {number}: it has no author"),
            Error::NoDefaultBranch => f.write_str("the default branch: the repository has none"),
            Error::DefaultBranch(_) => f.write_str("the default branch"),
            Error::NoThread => f.write_str("adding a file comment: no thread was added"),
            Error::Abandoned { review, delete, .. } => write!(
                f,
                "the submit failed, and deleting its pending review {review} failed too: {delete}"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Client(source) => Some(source.as_ref()),
            Error::Token(source) => Some(source),
            Error::Request { source, .. } => Some(source.as_ref()),
            Error::Sha { source, .. } => Some(source),
            Error::DefaultBranch(source) => Some(source),
            Error::Abandoned { source, .. } => Some(source.as_ref()),
            Error::NoAuthor { .. } | Error::NoDefaultBranch | Error::NoThread => None,
        }
    }
}

fn failed(what: impl Into<String>) -> impl FnOnce(octocrab::Error) -> Error {
    let what = what.into();
    move |error| {
        tracing::error!("{what}: {error:?}");
        Error::Request {
            what,
            source: Box::new(error),
        }
    }
}

fn sha(what: &str, text: &str) -> Result<CommitSha, Error> {
    CommitSha::parse(text).map_err(|source| Error::Sha {
        what: what.to_string(),
        source,
    })
}

#[derive(serde::Deserialize)]
struct PendingReview {
    id: u64,
    node_id: String,
}

#[derive(serde::Deserialize)]
struct SubmittedReview {
    html_url: url::Url,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ReviewEvent {
    Comment,
    RequestChanges,
}

#[derive(serde::Serialize)]
struct StartReviewRequest<'r> {
    commit_id: &'r CommitSha,
    body: &'r str,
    comments: Vec<LineComment<'r>>,
}

#[derive(serde::Serialize)]
struct LineComment<'r> {
    path: &'r str,
    body: &'r str,
    line: NonZeroUsize,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_line: Option<NonZeroUsize>,
    side: ReviewSide,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ReviewSide {
    Right,
}

#[derive(serde::Serialize)]
struct AddThreadRequest<'r> {
    query: &'static str,
    variables: AddThreadVariables<'r>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AddThreadVariables<'r> {
    review: &'r str,
    path: &'r str,
    body: &'r str,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddThreadResponse {
    add_pull_request_review_thread: AddedReviewThread,
}

#[derive(serde::Deserialize)]
struct AddedReviewThread {
    thread: ReviewThread,
}

#[derive(serde::Deserialize)]
struct ReviewThread {
    id: String,
}

#[derive(serde::Serialize)]
struct SubmitReviewRequest {
    event: ReviewEvent,
}

/// What a client names itself to GitHub on every request, such as `name/version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserAgent(HeaderValue);

/// A user agent that is blank or cannot be sent in a header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidUserAgent(String);

impl std::fmt::Display for InvalidUserAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the user agent: {:?} is blank or not header text",
            self.0
        )
    }
}

impl std::error::Error for InvalidUserAgent {}

impl UserAgent {
    pub fn try_new(text: &str) -> Result<UserAgent, InvalidUserAgent> {
        match HeaderValue::from_str(text) {
            Ok(value) if !text.trim().is_empty() => Ok(UserAgent(value)),
            _ => Err(InvalidUserAgent(text.to_string())),
        }
    }
}

/// An octocrab client of the API at `base` that sends its requests through `http`. Built by hand
/// because octocrab's own builder always names itself `octocrab`; here the only user agent is
/// the one `http` sends.
fn octocrab(http: &reqwest::Client, base: &url::Url, authorization: &HeaderValue) -> Octocrab {
    let base: http::Uri = base.as_str().parse().expect("a URL is a URI");
    let uploads = http::Uri::from_static(UPLOADS);
    let built = OctocrabBuilder::new_empty()
        .with_service(ReqwestConnector::new(http.clone()))
        .with_layer(&BaseUriLayer::new(base.clone()))
        .with_layer(&AuthHeaderLayer::new(
            Some(authorization.clone()),
            base,
            uploads,
        ))
        .with_auth(AuthState::None)
        .build();
    match built {
        Ok(octocrab) => octocrab,
        Err(never) => match never {},
    }
}

fn with_segments(url: &url::Url, segments: &[&str]) -> url::Url {
    let mut url = url.clone();
    url.path_segments_mut()
        .expect("an https URL has path segments")
        .pop_if_empty()
        .extend(segments);
    url
}

impl Client {
    /// A client of `host`, or of github.com, that names itself `user_agent` on every request.
    pub fn new(
        host: Option<GithubHost>,
        token: &Token,
        user_agent: &UserAgent,
    ) -> Result<Client, Error> {
        let host = match host {
            Some(host) => host,
            None => GithubHost::try_new(DEFAULT_HOST).expect("a valid host"),
        };
        let (rest, graphql) = if host.as_str() == DEFAULT_HOST {
            let api = url::Url::parse(DEFAULT_API).expect("a valid URL");
            (api.clone(), api)
        } else {
            (
                with_segments(host.url(), &["api", "v3"]),
                with_segments(host.url(), &["api"]),
            )
        };
        let http = reqwest::Client::builder()
            .user_agent(user_agent.0.clone())
            .connect_timeout(TIMEOUT)
            .read_timeout(TIMEOUT)
            .build()
            .map_err(|e| {
                tracing::error!("GitHub client: {e:?}");
                Error::Client(Box::new(e))
            })?;
        let mut authorization =
            HeaderValue::from_str(&format!("Bearer {}", token.as_str())).map_err(Error::Token)?;
        authorization.set_sensitive(true);
        let build = |base: &url::Url| octocrab(&http, base, &authorization);
        Ok(Client {
            host,
            rest: build(&rest),
            graphql: build(&graphql),
            rest_base: rest,
        })
    }

    pub fn host(&self) -> &GithubHost {
        &self.host
    }

    fn route(&self, repo: &GithubRepo, segments: &[&str]) -> url::Url {
        let mut url = with_segments(
            &self.rest_base,
            &[
                "repos",
                repo.name().org().as_str(),
                repo.name().name().as_str(),
            ],
        );
        url.path_segments_mut()
            .expect("an https URL has path segments")
            .extend(segments);
        url
    }

    pub async fn current_user(&self) -> Result<User, Error> {
        let user = self
            .rest
            .current()
            .user()
            .await
            .map_err(failed("GET /user"))?;
        Ok(User { login: user.login })
    }

    pub async fn pull_request(
        &self,
        repo: &GithubRepo,
        number: NonZeroU64,
    ) -> Result<PullRequest, Error> {
        let what = format!("pull request {number}");
        let pr = self
            .rest
            .pulls(repo.name().org().as_str(), repo.name().name().as_str())
            .get(number.get())
            .await
            .map_err(failed(&what))?;
        let author = pr.user.ok_or(Error::NoAuthor { number })?;
        Ok(PullRequest {
            author: User {
                login: author.login,
            },
            head: sha(&what, &pr.head.sha)?,
            target: sha(&what, &pr.base.sha)?,
        })
    }

    pub async fn commit(&self, repo: &GithubRepo, rev: &Ref) -> Result<CommitSha, Error> {
        let what = format!("commit {rev}");
        let commit = self
            .rest
            .commits(repo.name().org().as_str(), repo.name().name().as_str())
            .get(rev.as_str())
            .await
            .map_err(failed(&what))?;
        sha(&what, &commit.sha)
    }

    pub async fn default_branch_head(&self, repo: &GithubRepo) -> Result<CommitSha, Error> {
        let what = "the default branch";
        let found = self
            .rest
            .repos(repo.name().org().as_str(), repo.name().name().as_str())
            .get()
            .await
            .map_err(failed(what))?;
        let branch = found.default_branch.ok_or(Error::NoDefaultBranch)?;
        let branch = Ref::parse(&branch).map_err(Error::DefaultBranch)?;
        self.commit(repo, &branch).await
    }

    pub async fn merge_base(
        &self,
        repo: &GithubRepo,
        first: &CommitSha,
        second: &CommitSha,
    ) -> Result<CommitSha, Error> {
        let what = format!("merge base of {first} and {second}");
        let compared = self
            .rest
            .commits(repo.name().org().as_str(), repo.name().name().as_str())
            .compare(first.as_str(), second.as_str())
            .send()
            .await
            .map_err(failed(&what))?;
        sha(&what, &compared.merge_base_commit.sha)
    }

    pub async fn submit_review(
        &self,
        repo: &GithubRepo,
        pr: &GithubPullRequest,
        draft: &ReviewDraft,
    ) -> Result<url::Url, Error> {
        let pull_request = self.pull_request(repo, pr.number).await?;
        let reviewer = self.current_user().await?;
        let reviews = self.route(repo, &["pulls", &pr.number.to_string(), "reviews"]);
        let pending = self.start_review(&reviews, pr, draft).await?;
        let finished = async {
            self.add_file_threads(&pending, draft).await?;
            self.finish_review(&reviews, &pending, &pull_request.author, &reviewer)
                .await
        }
        .await;
        match finished {
            Ok(url) => Ok(url),
            Err(error) => {
                match self
                    .rest
                    ._delete(
                        with_segments(&reviews, &[&pending.id.to_string()]).as_str(),
                        None::<&()>,
                    )
                    .await
                {
                    Ok(_) => Err(error),
                    Err(e) => Err(Error::Abandoned {
                        review: pending.id,
                        delete: Box::new(e),
                        source: Box::new(error),
                    }),
                }
            }
        }
    }

    async fn start_review(
        &self,
        reviews: &url::Url,
        pr: &GithubPullRequest,
        draft: &ReviewDraft,
    ) -> Result<PendingReview, Error> {
        let comments = draft
            .line_comments
            .iter()
            .map(|c| LineComment {
                path: &c.path,
                body: &c.body,
                line: c.line,
                start_line: c.start_line,
                side: ReviewSide::Right,
            })
            .collect();
        self.rest
            .post(
                reviews.as_str(),
                Some(&StartReviewRequest {
                    commit_id: &pr.head,
                    body: &draft.body,
                    comments,
                }),
            )
            .await
            .map_err(failed("starting the review"))
    }

    async fn add_file_threads(
        &self,
        pending: &PendingReview,
        draft: &ReviewDraft,
    ) -> Result<(), Error> {
        for c in &draft.file_comments {
            let variables = AddThreadVariables {
                review: &pending.node_id,
                path: &c.path,
                body: &c.body,
            };
            let added: AddThreadResponse = self
                .graphql
                .graphql(&AddThreadRequest {
                    query: ADD_FILE_THREAD,
                    variables,
                })
                .await
                .map_err(failed("adding a file comment"))?;
            if added.add_pull_request_review_thread.thread.id.is_empty() {
                return Err(Error::NoThread);
            }
        }
        Ok(())
    }

    async fn finish_review(
        &self,
        reviews: &url::Url,
        pending: &PendingReview,
        author: &User,
        reviewer: &User,
    ) -> Result<url::Url, Error> {
        // GitHub refuses a request for changes on one's own pull request.
        let event = if author.login == reviewer.login {
            ReviewEvent::Comment
        } else {
            ReviewEvent::RequestChanges
        };
        let submitted: SubmittedReview = self
            .rest
            .post(
                with_segments(reviews, &[&pending.id.to_string(), "events"]).as_str(),
                Some(&SubmitReviewRequest { event }),
            )
            .await
            .map_err(failed("submitting the review"))?;
        Ok(submitted.html_url)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[test]
    fn a_user_agent_is_header_text_and_not_blank() {
        assert!(UserAgent::try_new("jevrev/0.1.0-dev+abc1234-dirty").is_ok());
        for text in ["", "  ", "jevrev\n/1"] {
            assert!(UserAgent::try_new(text).is_err(), "{text:?}");
        }
    }

    #[tokio::test]
    async fn a_request_names_only_the_given_user_agent_and_carries_the_token() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = url::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let received = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut chunk = [0_u8; 4096];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).await.unwrap();
                head.extend_from_slice(&chunk[..read]);
            }
            let reply = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
            stream.write_all(reply).await.unwrap();
            String::from_utf8(head).unwrap().to_ascii_lowercase()
        });
        let http = reqwest::Client::builder()
            .user_agent("jevrev/1.2.3")
            .build()
            .unwrap();
        let client = octocrab(&http, &base, &HeaderValue::from_static("Bearer secret"));
        let _: serde_json::Value = client.get("/user", None::<&()>).await.unwrap();
        let head = received.await.unwrap();
        let agents: Vec<&str> = head
            .lines()
            .filter(|line| line.starts_with("user-agent:"))
            .collect();
        assert_eq!(agents, ["user-agent: jevrev/1.2.3"], "{head}");
        assert!(head.contains("authorization: bearer secret\r\n"), "{head}");
        assert!(head.starts_with("get /user http/1.1\r\n"), "{head}");
    }
}
