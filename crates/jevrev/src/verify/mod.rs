//! Verification: a model confirms or rejects each finding of a saved review, reading the
//! scanned source through tools.

mod credentials;
mod tools;

pub use credentials::Credentials;

use std::ffi::OsStr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use reqwest_retry::RetryTransientMiddleware;
use reqwest_retry::policies::ExponentialBackoff;
use rig_agent::AgentBuilder;
use rig_agent::handlers::Handlers;
use rig_core::DynModel;
use rig_core::catalog::{Connector, ModelSpec, SignIn, Transport};
use rig_core::client::signed_in::SignedInModel;
use rig_core::effect::{HandlerKey, model_key};
use rig_core::http_client::DynHttpClient;
use rig_core::operation::Completion;
use rig_core::providers::auth::{DeviceCodeHandler, DeviceCodePrompt, FileTokenStore};
use rig_core::providers::chatgpt::{
    self,
    auth::{AuthSource, Authenticator, SignInMethod, SignInPrompt, SignedOut},
};
use rig_core::providers::registry::{ConnectError, ProviderId};
use rig_core::serve::ErasedHandler;

use crate::Error;
use crate::files::Source;
use crate::session::{Review, Session};
use tools::{
    ConfirmFinding, FinishReview, GlobSource, GrepSource, Judging, ReadSource, RejectFinding, Tree,
};

const MAX_RETRIES: u32 = 3;
/// Most model turns a verification may take for each finding it judges.
const TURNS_PER_FINDING: usize = 10;
/// Most tokens each model reply may take.
const MAX_TOKENS: u64 = 8192;

const PREAMBLE: &str = "\
You judge the findings of jev, which checked the scanned source against rules. Each finding \
names a file of the scanned source by its path from the source's top, the lines jev flagged, \
what the rule flags, and the rule's examples of code that breaks it (violation) and that keeps \
it (accepted). Read the scanned source with read_source, grep_source and glob_source.

1. Confirm or reject each finding, with one sentence why.
2. Then finish the review.";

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
    model: VerifyModel,
}

#[derive(Clone)]
enum VerifyModel {
    Model(DynModel<Completion>),
    Connected {
        key: HandlerKey,
        handler: ErasedHandler,
    },
}

/// The HTTP client every provider is reached through: retrying transient failures.
fn http_client() -> Result<DynHttpClient, Error> {
    let http = reqwest::Client::builder()
        .user_agent(format!("{}/{}", crate::APP_NAME, crate::APP_VERSION))
        .build()
        .context("HTTP")?;
    let policy = ExponentialBackoff::builder()
        .retry_bounds(Duration::from_millis(500), Duration::from_secs(5))
        .build_with_max_retries(MAX_RETRIES);
    Ok(DynHttpClient::new(
        rig_reqwest::ReqwestMiddlewareClient::from(
            reqwest_middleware::ClientBuilder::new(http)
                .with(RetryTransientMiddleware::new_with_policy(policy))
                .build(),
        ),
    ))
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

/// Signs out of ChatGPT: revokes the sign-in kept in `credentials` and deletes it. Whether
/// there was one to sign out of.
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
            model: VerifyModel::Connected {
                key: model_key(spec.provider.vendor()),
                handler,
            },
        })
    }

    /// The agent's builder, over this verifier's model.
    fn agent(&self) -> Result<AgentBuilder, Error> {
        Ok(match &self.model {
            VerifyModel::Model(model) => AgentBuilder::new(model.clone()),
            VerifyModel::Connected { key, handler } => {
                let handlers = Handlers::default();
                handlers
                    .register_erased(key.clone(), handler.clone())
                    .map_err(|e| anyhow!("{e}"))?;
                AgentBuilder::over_handlers(handlers, crate::APP_NAME, key.clone())
            }
        })
    }

    pub fn from_model(model: impl Into<DynModel<Completion>>) -> Verifier {
        Verifier {
            model: VerifyModel::Model(model.into()),
        }
    }

    /// Each verdict is saved as the model gives it, so a failed run keeps the verdicts it got.
    pub async fn verify(&self, session: &Session, source: &impl Source) -> Result<Review, Error> {
        let review = scanned(session)?;
        let pending = review.pending();
        if pending > 0 {
            let tree = Arc::new(Tree::read(source).await?);
            let judging = Arc::new(Judging::new(session.clone()));
            let agent = self
                .agent()?
                .preamble(PREAMBLE)
                .max_tokens(MAX_TOKENS)
                .tool(ReadSource::new(tree.clone()))
                .tool(GrepSource::new(tree.clone()))
                .tool(GlobSource::new(tree))
                .tool(ConfirmFinding::new(judging.clone()))
                .tool(RejectFinding::new(judging.clone()))
                .tool(FinishReview::new(judging.clone()))
                .build();
            agent
                .prompt(brief(&review))
                .max_turns(pending * TURNS_PER_FINDING + TURNS_PER_FINDING)
                .tool_concurrency(1)
                .await
                .map_err(|e| anyhow!("verify: {e}"))?;
            if !judging.is_finished() {
                bail!("verify: the model ended without finishing the review");
            }
        }
        scanned(session)
    }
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
