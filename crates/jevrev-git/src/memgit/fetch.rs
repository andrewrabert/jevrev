use std::io::Read as _;
use std::ops::ControlFlow;

use gix::protocol::fetch as wire;
use gix::protocol::transport;
use gix::protocol::transport::client::blocking_io::{self, ExtendedBufRead as _};

use super::Pack;
use crate::error::Cause;
use crate::id::GitObjectId;

const MISSING_COMMIT: [&str; 3] = [
    "not our ref",
    "couldn't find remote ref",
    "no such remote ref",
];

type Authenticate = Box<
    dyn FnMut(
            gix::credentials::helper::Action,
        ) -> gix::Result<Option<gix::credentials::protocol::Outcome>>
        + Send,
>;

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("the remote URL is invalid")]
    Url(#[source] Cause),
    #[error("connecting to the remote")]
    Connect(#[source] Cause),
    #[error("greeting the remote")]
    Handshake(#[source] Cause),
    #[error("the remote lacks a feature a fetch needs")]
    Features(#[source] Cause),
    #[error("the remote cannot send commits without their history")]
    NoShallow,
    #[error("sending the fetch request")]
    Send(#[source] Cause),
    #[error("reading the remote's reply")]
    Response(#[source] Cause),
    #[error("a commit is no longer available on the remote")]
    CommitUnavailable(#[source] Cause),
    #[error("the remote sent no pack")]
    NoPack,
    #[error("reading the pack")]
    Read(#[source] std::io::Error),
}

pub struct Remote {
    url: gix::Url,
    authenticate: Authenticate,
}

impl Remote {
    pub fn at(url: &str) -> Result<Remote, FetchError> {
        Ok(Remote {
            url: gix::Url::try_from(url).map_err(|e| FetchError::Url(Box::new(e)))?,
            authenticate: Box::new(|_| Ok(None)),
        })
    }

    #[must_use]
    pub fn with_password(mut self, username: &str, password: &str) -> Remote {
        let (username, password) = (username.to_string(), password.to_string());
        self.authenticate = Box::new(move |action| match action {
            gix::credentials::helper::Action::Get(context) => {
                Ok(Some(gix::credentials::protocol::Outcome {
                    credentials: gix::sec::identity::Credentials::UsernamePassword {
                        username: username.clone(),
                        password: password.clone(),
                        oauth_refresh_token: None,
                    },
                    next: context.into(),
                }))
            }
            _ => Ok(None),
        });
        self
    }

    pub fn fetch(mut self, commits: &[GitObjectId]) -> Result<Pack, FetchError> {
        let mut transport = blocking_io::connect::connect(
            self.url,
            blocking_io::connect::Options {
                version: transport::Protocol::V2,
                ..Default::default()
            },
        )
        .map_err(|e| FetchError::Connect(e.into()))?;
        let handshake = gix::protocol::handshake(
            &mut transport,
            transport::Service::UploadPack,
            &mut self.authenticate,
            Vec::new(),
            &mut gix::progress::Discard,
        )
        .map_err(|e| FetchError::Handshake(e.into()))?;

        let version = handshake.server_protocol_version;
        let mut features =
            gix::protocol::Command::Fetch.default_features(version, &handshake.capabilities);
        features.push(("agent", Some(gix::protocol::agent(gix::env::agent()))));
        wire::Response::check_required_features(version, &features)
            .map_err(|e| FetchError::Features(e.into()))?;
        let mut arguments = wire::Arguments::new(version, features, false);
        if !arguments.can_use_shallow() {
            return Err(FetchError::NoShallow);
        }
        for commit in commits {
            arguments.want(commit.to_gix());
        }
        arguments.deepen(1);
        let fetched = (|| -> Result<Vec<u8>, FetchError> {
            let mut reader = arguments
                .send(&mut transport, true)
                .map_err(|e| FetchError::Send(e.into()))?;
            let response = wire::Response::from_line_reader(version, &mut reader, true, false)
                .map_err(|e| {
                    let detail = format!("{e:?}");
                    if MISSING_COMMIT.iter().any(|phrase| detail.contains(phrase)) {
                        FetchError::CommitUnavailable(e.into())
                    } else {
                        FetchError::Response(e.into())
                    }
                })?;
            if !response.has_pack() {
                return Err(FetchError::NoPack);
            }
            reader.set_progress_handler(Some(Box::new(|_, _| ControlFlow::Continue(()))));
            let mut pack = Vec::new();
            reader.read_to_end(&mut pack).map_err(FetchError::Read)?;
            Ok(pack)
        })();
        let _ = gix::protocol::indicate_end_of_interaction(&mut transport, false);
        match fetched? {
            pack if pack.is_empty() => Err(FetchError::NoPack),
            pack => Ok(Pack::from(pack)),
        }
    }
}
