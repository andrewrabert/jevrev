//! The `ChatGPT` sign-in of `jevrev auth`, in `DIR/chatgpt.json`, readable by the owner alone.

use std::path::{Path, PathBuf};

use anyhow::Context;
use rig_core::providers::auth::FileTokenStore;
use rig_core::providers::chatgpt;

use crate::Error;

/// The directory of the credentials.
#[derive(Debug, Clone)]
pub struct Credentials {
    dir: PathBuf,
}

impl Credentials {
    #[must_use]
    pub fn new(dir: PathBuf) -> Credentials {
        Credentials { dir }
    }

    /// The credentials in jevrev's directory of the user's configuration directory, such as
    /// ~/.config/jevrev/auth.
    pub fn in_config_dir() -> Result<Credentials, Error> {
        use etcetera::BaseStrategy as _;
        Ok(Credentials::new(
            etcetera::choose_base_strategy()
                .context("the user's configuration directory")?
                .config_dir()
                .join(crate::APP_NAME)
                .join("auth"),
        ))
    }

    /// The directory the `ChatGPT` sign-in is kept in.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file the `ChatGPT` sign-in is kept in.
    #[must_use]
    pub fn chatgpt_file(&self) -> PathBuf {
        FileTokenStore::new(&self.dir).path(chatgpt::PROVIDER_NAME)
    }
}
