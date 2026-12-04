//! Verification: a model confirms or rejects each finding of a saved review, reading the
//! scanned source through tools.

mod credentials;
pub mod retry;
mod tools;

pub use credentials::Credentials;

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Context, anyhow, bail};
use rig_agent::run::{
    AgentRun, AgentRunStep, InvalidToolCallAction, ModelTurn, ModelTurnOutcome, PendingToolCall,
    RetryRequest, TurnPolicy,
};
use rig_agent::tool::ToolSet;
use rig_core::DynModel;
use rig_core::ErrorReport;
use rig_core::catalog::{Connector, ModelSpec, SignIn, Transport};
use rig_core::client::signed_in::SignedInModel;
use rig_core::completion::{
    AssistantContent, CompletionRequest, CompletionResponse, GenerationOptions,
};
use rig_core::effect::{Family, family};
use rig_core::http_client::DynHttpClient;
use rig_core::operation::Completion;
use rig_core::providers::auth::{DeviceCodeHandler, DeviceCodePrompt, FileTokenStore};
use rig_core::providers::chatgpt::{
    self,
    auth::{AuthSource, Authenticator, SignInMethod, SignInPrompt, SignedOut},
};
use rig_core::providers::registry::{ConnectError, ProviderId};
use rig_core::serve::ErasedHandler;
use rig_core::serve::adapters::ModelAdapter;
use rig_core::serve::serve_inline;
use rig_core::tool::ToolContext;

use crate::Error;
use crate::files::Source;
use crate::session::{Review, Session};
use retry::{RetryPolicy, Verdict};
use tools::{ConfirmFinding, GlobSource, GrepSource, Judging, ReadSource, RejectFinding, Tree};

/// Most model turns a verification may take for each finding it judges.
const TURNS_PER_FINDING: usize = 10;
/// Most tokens each model reply may take.
const MAX_TOKENS: u64 = 8192;
/// Most times in a run the model may call a tool it does not have, each answered with its tools.
const MAX_INVALID_TOOL_CALLS: usize = 3;

const PREAMBLE: &str = "\
You judge the findings of jev, which checked the scanned source against rules. Each finding \
names a file of the scanned source by its path from the source's top, the lines jev flagged, \
what the rule flags, and the rule's examples of code that breaks it (violation) and that keeps \
it (accepted). Read the scanned source with read_source, grep_source and glob_source.

Confirm or reject each finding, with one sentence why. Once every finding has a verdict, reply \
with one line saying so, and call no tool.";

/// The model that judges the findings, as rig's catalog names it: `vendor/model`, such as
/// `anthropic/claude-opus-5-5`, `llamacpp/qwen3` or `chatgpt/gpt-6.2-sol`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelReference {
    vendor: String,
    model: String,
}

impl ModelReference {
    pub fn try_new(value: impl AsRef<OsStr>) -> Result<ModelReference, Error> {
        let value = value.as_ref();
        let text = value
            .to_str()
            .ok_or_else(|| anyhow!("the model: {value:?} is not UTF-8"))?;
        match text.split_once('/') {
            Some((vendor, model)) if !vendor.is_empty() && !model.is_empty() => {
                Ok(ModelReference {
                    vendor: vendor.to_string(),
                    model: model.to_string(),
                })
            }
            _ => bail!("{text:?} is not VENDOR/MODEL, such as anthropic/claude-opus-5-5"),
        }
    }
}

impl std::fmt::Display for ModelReference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.vendor, self.model)
    }
}

/// The model that judges a review's findings.
#[derive(Clone)]
pub struct Verifier {
    /// The model, as an effect handler.
    handler: ErasedHandler,
    /// The options sent with each request. A catalog model gets the catalog's defaults, and
    /// those cache the prompt when the model supports caching.
    options: GenerationOptions,
    retry: RetryPolicy,
}

/// The HTTP client every provider is reached through. It does not retry failed requests.
/// `Verifier::verify` retries failed model calls itself.
fn http_client() -> Result<DynHttpClient, Error> {
    let http = reqwest::Client::builder()
        .user_agent(format!("{}/{}", crate::APP_NAME, crate::APP_VERSION))
        .build()
        .context("HTTP")?;
    Ok(DynHttpClient::new(rig_reqwest::ReqwestClient::from(http)))
}

/// The ChatGPT authenticator over the sign-in kept in `dir`; it signs in afresh only when
/// `interactive`, showing the device code on stderr.
fn chatgpt_authenticator(dir: &Path, interactive: bool) -> Authenticator {
    let handler = if interactive {
        DeviceCodeHandler::new(|prompt: DeviceCodePrompt| {
            eprintln!(
                "Sign in with ChatGPT: visit {} and enter the code {}",
                prompt.verification_uri, prompt.user_code
            );
        })
    } else {
        DeviceCodeHandler::default()
    };
    Authenticator::new(
        AuthSource::OAuth,
        FileTokenStore::new(dir),
        handler,
        interactive,
    )
    .with_app_name(crate::APP_NAME)
}

/// Signs in to ChatGPT in the browser, or with a device code when `device_code` is set or no
/// browser opens.
pub async fn chatgpt_login(credentials: &Credentials, device_code: bool) -> Result<(), Error> {
    let http = http_client()?;
    chatgpt_authenticator(credentials.dir(), true)
        .sign_in(
            &http,
            SignInMethod::detect(device_code),
            |prompt| match prompt {
                SignInPrompt::Browser(page) if page.browser_launched => {
                    eprintln!(
                        "Sign in with ChatGPT in the browser, or open {}",
                        page.authorize_url
                    );
                }
                SignInPrompt::Browser(page) => {
                    eprintln!("Sign in with ChatGPT: open {}", page.authorize_url);
                }
                SignInPrompt::BrowserUnavailable(reason) => {
                    eprintln!(
                        "The browser sign-in is unavailable ({reason}); using a device code."
                    );
                }
            },
        )
        .await
        .map_err(|e| anyhow!("ChatGPT sign-in: {e}"))?;
    Ok(())
}

/// Signs out of ChatGPT: revokes the sign-in kept in `credentials` and deletes it. Returns
/// false when there was no sign-in.
pub async fn chatgpt_logout(credentials: &Credentials) -> Result<bool, Error> {
    let http = http_client()?;
    match chatgpt_authenticator(credentials.dir(), false)
        .sign_out(&http)
        .await
        .map_err(|e| anyhow!("ChatGPT sign-out: {e}"))?
    {
        SignedOut::NotSignedIn => Ok(false),
        SignedOut::Forgotten { revoked: Ok(()) } => Ok(true),
        SignedOut::Forgotten {
            revoked: Err(reason),
        } => bail!(
            "ChatGPT sign-out: the sign-in is deleted here, but revoking it failed, so it may stay valid until it expires: {reason}"
        ),
    }
}

/// The variables rig reads ChatGPT's access token from, used instead of the sign-in.
pub fn chatgpt_token_variables() -> Vec<&'static str> {
    ProviderId::resolve(chatgpt::PROVIDER_NAME)
        .map(|provider| provider.api_key_envs())
        .unwrap_or_default()
}

/// Connects ChatGPT models through the saved sign-in; rig asks for it only when
/// CHATGPT_ACCESS_TOKEN is unset.
struct ChatgptSignIn {
    credentials: Credentials,
}

impl SignIn for ChatgptSignIn {
    fn handler(
        &self,
        spec: &ModelSpec,
        transport: &Transport,
    ) -> Option<Result<ErasedHandler, ConnectError>> {
        if spec.provider.vendor() != chatgpt::PROVIDER_NAME
            || !self.credentials.chatgpt_file().is_file()
        {
            return None;
        }
        let http = match transport.shared() {
            Some(http) => http,
            None => return Some(Err(ConnectError::NoHttpClient)),
        };
        let auth = chatgpt_authenticator(self.credentials.dir(), false);
        Some(SignedInModel::new(spec.clone(), auth, http).map(ErasedHandler::new))
    }

    fn plan(&self, spec: &ModelSpec) -> Option<&'static str> {
        (spec.provider.vendor() == chatgpt::PROVIDER_NAME).then_some("ChatGPT")
    }
}

impl Verifier {
    /// When rig knows the vendor but its catalog doesn't list the model, the model is added to
    /// the catalog, so a local server's models connect.
    pub fn connect(
        reference: &ModelReference,
        credentials: &Credentials,
    ) -> Result<Verifier, Error> {
        let mut connector = Connector::default();
        let http = http_client()?;
        connector.wrap_http(move |_| http.clone());
        connector.add_sign_in(ChatgptSignIn {
            credentials: credentials.clone(),
        });
        let text = reference.to_string();
        if connector.catalog().resolve(&text).is_err()
            && let Some(vendor) = ProviderId::catalog(&reference.vendor)
        {
            connector
                .catalog_mut()
                .insert(ModelSpec::new(vendor, &reference.model).with_tools(true));
        }
        let (spec, handler) = connector
            .connect(&text)
            .map_err(|e| connect_error(reference, e))?;
        Ok(Verifier {
            handler,
            options: spec.default_options(None),
            retry: RetryPolicy::default(),
        })
    }

    pub fn from_model(model: impl Into<DynModel<Completion>>) -> Verifier {
        Verifier {
            handler: ErasedHandler::new(ModelAdapter::new("verify", model.into())),
            options: GenerationOptions::default(),
            retry: RetryPolicy::default(),
        }
    }

    /// This verifier, retrying failed model calls under `retry`.
    pub fn with_retry(self, retry: RetryPolicy) -> Verifier {
        Verifier { retry, ..self }
    }

    /// Drives rig's run of the verifying model, saving it to `session` after each model turn
    /// and each batch of tool calls, so a failed verification carries on where it stopped. A
    /// failed model call is sent again, unchanged, as long as `self.retry` says. Each verdict
    /// is saved as the model gives it.
    pub async fn verify(&self, session: &Session, source: &impl Source) -> Result<Review, Error> {
        let review = scanned(session)?;
        let pending = review.pending();
        if pending == 0 {
            return Ok(review);
        }
        let tree = Arc::new(Tree::read(source).await?);
        let judging = Arc::new(Judging::new(session.clone()));
        let mut tools = ToolSet::default();
        tools.add_tool(ReadSource::new(tree.clone()));
        tools.add_tool(GrepSource::new(tree.clone()));
        tools.add_tool(GlobSource::new(tree));
        tools.add_tool(ConfirmFinding::new(judging.clone()));
        tools.add_tool(RejectFinding::new(judging));
        let definitions = tools.tool_definitions();
        let names: BTreeSet<String> = definitions.iter().map(|d| d.name.to_string()).collect();

        let mut run = match session.verify_run() {
            Ok(Some(run)) if !run.is_done() => run,
            saved => {
                if let Err(e) = saved {
                    eprintln!("verify: {e:#}; starting the verification over");
                }
                AgentRun::new(brief(&review))
                    .max_turns(pending * TURNS_PER_FINDING + TURNS_PER_FINDING)
                    .max_invalid_tool_call_retries(MAX_INVALID_TOOL_CALLS)
            }
        };
        let mut retries = 0;
        loop {
            match run.next_step().map_err(|e| anyhow!("verify: {e}"))? {
                AgentRunStep::CallModel {
                    prompt, history, ..
                } => {
                    let request = CompletionRequest::new(prompt)
                        .messages(history)
                        .preamble(PREAMBLE)
                        .tools(definitions.clone())
                        .max_tokens(MAX_TOKENS)
                        .options(self.options.clone());
                    let response = match self.complete(request).await {
                        Ok(response) => response,
                        Err(report) => {
                            match self.retry.verdict(&report, retries, SystemTime::now()) {
                                Verdict::Retry(wait) => {
                                    retries += 1;
                                    eprintln!(
                                        "verify: {report}; retrying in {}s (retry {retries}/{})",
                                        wait.as_secs_f64().ceil(),
                                        self.retry.max_retries
                                    );
                                    tokio::time::sleep(wait).await;
                                    // The run re-emits the same model call.
                                    continue;
                                }
                                Verdict::GaveUp(why) => bail!("verify: {report}; giving up: {why}"),
                                Verdict::Final => bail!("verify: {report}"),
                            }
                        }
                    };
                    retries = 0;
                    let answered = !response
                        .choice
                        .iter()
                        .any(|content| matches!(content, AssistantContent::ToolCall(_)));
                    let policy = TurnPolicy::new(names.clone(), None, None)
                        .map_err(|e| anyhow!("verify: {e}"))?;
                    let mut outcome = run
                        .model_response(ModelTurn::from_policy(&response, policy))
                        .map_err(|e| anyhow!("verify: {e}"))?;
                    while let ModelTurnOutcome::NeedsResolution(context) = outcome {
                        let feedback = format!(
                            "There is no tool named `{}`. Your tools are: {}.",
                            context.tool_name,
                            names
                                .iter()
                                .map(|name| format!("`{name}`"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                        outcome = run
                            .resolve_invalid_tool_call(InvalidToolCallAction::retry(feedback))
                            .map_err(|e| anyhow!("verify: {e}"))?;
                    }
                    if answered {
                        let left = unjudged(&scanned(session)?);
                        if !left.is_empty() {
                            run.retry_model_turn(RetryRequest::Feedback(format!(
                                "Findings without a verdict: {}. Confirm or reject each.",
                                listed(&left)
                            )))
                            .map_err(|e| anyhow!("verify: {e}"))?;
                        }
                    }
                    session.save_verify_run(&run)?;
                }
                AgentRunStep::CallTools { calls } => {
                    for call in calls {
                        let answer = match call {
                            PendingToolCall::Execute(call) => {
                                let args = call.arguments().to_string();
                                let mut context = ToolContext::new();
                                let result = tools.execute(call.name(), args, &mut context).await;
                                call.answer(result)
                            }
                            PendingToolCall::Malformed(call) => call.answer(None),
                            other => bail!(
                                "verify: a tool call rig does not say how to answer: {other:?}"
                            ),
                        };
                        run.answer(answer).map_err(|e| anyhow!("verify: {e}"))?;
                    }
                    session.save_verify_run(&run)?;
                }
                AgentRunStep::Done(_) => break,
            }
        }
        let review = scanned(session)?;
        let left = unjudged(&review);
        if !left.is_empty() {
            bail!(
                "verify: the model ended with findings without a verdict: {}",
                listed(&left)
            );
        }
        Ok(review)
    }

    /// The model's reply to `request`, or rig's report of why there is none.
    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, Box<ErrorReport>> {
        let kind = family::Completion::wrap(request)?;
        Ok(family::Completion::unwrap(
            serve_inline(&self.handler, kind).await?,
        )?)
    }
}

/// The indexes of the findings of `review` without a verdict.
fn unjudged(review: &Review) -> Vec<NonZeroU64> {
    review
        .findings
        .iter()
        .filter(|f| f.judgment.is_none())
        .map(|f| f.index)
        .collect()
}

/// `indexes` as a comma-separated list.
fn listed(indexes: &[NonZeroU64]) -> String {
    indexes
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn connect_error(reference: &ModelReference, error: ConnectError) -> Error {
    match error {
        ConnectError::MissingKey { vendor, tried } => {
            let tried: Vec<String> = tried.iter().map(ToString::to_string).collect();
            let sign_in = if vendor == chatgpt::PROVIDER_NAME {
                format!(", or sign in with `{} auth login`", crate::APP_NAME)
            } else {
                String::new()
            };
            anyhow!(
                "verify: {}: no key: set {}{sign_in}",
                reference,
                tried.join(" or ")
            )
        }
        error => anyhow!("verify: {}: {error}", reference),
    }
}

/// The review of `session`, whose scan has saved its findings.
fn scanned(session: &Session) -> Result<Review, Error> {
    session.review()?.map(|(_, review)| review).ok_or_else(|| {
        anyhow!(
            "session {}: the scan has not saved its findings",
            session.id()
        )
    })
}

#[derive(serde::Serialize)]
struct BriefLine<'r> {
    index: std::num::NonZeroU64,
    file: &'r str,
    start: std::num::NonZeroUsize,
    end: std::num::NonZeroUsize,
    flags: &'r str,
    violation: &'r str,
    accepted: &'r str,
}

/// The findings without a verdict, one JSON line each.
fn brief(review: &Review) -> String {
    let mut out = String::new();
    for f in review.findings.iter().filter(|f| f.judgment.is_none()) {
        let line = BriefLine {
            index: f.index,
            file: &f.finding.file,
            start: f.finding.line_range.start(),
            end: f.finding.line_range.end(),
            flags: &f.finding.flags,
            violation: &f.finding.violation,
            accepted: &f.finding.accepted,
        };
        out.push_str(&serde_json::to_string(&line).expect("a finding serializes"));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> (tempfile::TempDir, Credentials) {
        let directory = tempfile::tempdir().unwrap();
        let credentials = Credentials::new(directory.path().to_path_buf());
        (directory, credentials)
    }

    fn reference(text: &str) -> ModelReference {
        ModelReference::try_new(text).unwrap()
    }

    #[test]
    fn references_name_a_vendor_and_a_model() {
        let local = reference("ollama/qwen3:4b");
        assert_eq!(
            (local.vendor.as_str(), local.model.as_str()),
            ("ollama", "qwen3:4b")
        );
        assert_eq!(local.to_string(), "ollama/qwen3:4b");
        assert_eq!(reference("openrouter/a/b").model, "a/b");
        for text in ["gpt-5", "/gpt-5", "openai/", ""] {
            assert!(ModelReference::try_new(text).is_err(), "{text}");
        }
    }

    #[test]
    fn a_local_server_s_model_connects_without_a_key_or_a_listing() {
        let (_directory, credentials) = credentials();
        if let Err(error) = Verifier::connect(&reference("llamacpp/any-local-model"), &credentials)
        {
            panic!("{error:#}");
        }
    }

    #[test]
    fn an_unknown_vendor_does_not_connect() {
        let (_directory, credentials) = credentials();
        let error = Verifier::connect(&reference("nope/model"), &credentials)
            .err()
            .unwrap();
        assert!(error.to_string().contains("nope/model"), "{error}");
    }

    #[test]
    fn chatgpt_without_a_token_or_a_sign_in_says_how_to_sign_in() {
        if std::env::var_os("CHATGPT_ACCESS_TOKEN").is_some() {
            return;
        }
        let (directory, credentials) = credentials();
        let error = Verifier::connect(&reference("chatgpt/gpt-6.2-sol"), &credentials)
            .err()
            .unwrap();
        assert!(error.to_string().contains("auth login"), "{error}");
        assert!(!directory.path().join("chatgpt.json").exists());
    }
}
