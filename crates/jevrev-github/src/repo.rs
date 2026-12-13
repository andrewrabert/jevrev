use std::ffi::{OsStr, OsString};
use std::sync::LazyLock;

const HOST_PATTERN: &str = r"^[A-Za-z0-9](?:[A-Za-z0-9.-]*[A-Za-z0-9])?(?::[0-9]{1,5})?$";

static HOST: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(HOST_PATTERN).expect("a valid host pattern"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GithubHostError {
    NotUtf8(OsString),
    Pattern(String),
    Url {
        text: String,
        source: url::ParseError,
    },
}

impl std::fmt::Display for GithubHostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GithubHostError::NotUtf8(value) => write!(f, "host: {value:?} is not UTF-8"),
            GithubHostError::Pattern(text) => {
                write!(f, "host: {text:?} does not match {HOST_PATTERN}")
            }
            GithubHostError::Url { text, .. } => write!(f, "host: {text:?}"),
        }
    }
}

impl std::error::Error for GithubHostError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            GithubHostError::Url { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubHost {
    text: String,
    url: url::Url,
}

impl GithubHost {
    pub fn try_new(value: impl AsRef<OsStr>) -> Result<GithubHost, GithubHostError> {
        let value = value.as_ref();
        let text = value
            .to_str()
            .ok_or_else(|| GithubHostError::NotUtf8(value.to_os_string()))?;
        if !HOST.is_match(text) {
            return Err(GithubHostError::Pattern(text.to_string()));
        }
        let url = url::Url::parse(&format!("https://{text}/")).map_err(|source| {
            GithubHostError::Url {
                text: text.to_string(),
                source,
            }
        })?;
        Ok(GithubHost {
            text: text.to_string(),
            url,
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn url(&self) -> &url::Url {
        &self.url
    }
}

impl std::fmt::Display for GithubHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl serde::Serialize for GithubHost {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text)
    }
}

impl<'de> serde::Deserialize<'de> for GithubHost {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<GithubHost, D::Error> {
        GithubHost::try_new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[nutype::nutype(
    validate(predicate = |org| !org.is_empty()
        && org != "."
        && org != ".."
        && org.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))),
    derive(Debug, Clone, PartialEq, Eq, Display, Deref)
)]
pub struct GithubOrg(String);

#[nutype::nutype(
    validate(predicate = |name| !name.is_empty()
        && name != "."
        && name != ".."
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))),
    derive(Debug, Clone, PartialEq, Eq, Display, Deref)
)]
pub struct GithubName(String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GithubRepoNameError {
    NotUtf8(OsString),
    NotOrgName(String),
    Org(String),
    Name(String),
}

impl std::fmt::Display for GithubRepoNameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GithubRepoNameError::NotUtf8(value) => write!(f, "{value:?} is not UTF-8"),
            GithubRepoNameError::NotOrgName(text) => write!(f, "{text}: expected ORG/NAME"),
            GithubRepoNameError::Org(text) => write!(f, "{text}: org: invalid github name"),
            GithubRepoNameError::Name(text) => write!(f, "{text}: name: invalid github name"),
        }
    }
}

impl std::error::Error for GithubRepoNameError {}

/// A repo's ORG/NAME.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubRepoName {
    org: GithubOrg,
    name: GithubName,
}

impl GithubRepoName {
    pub fn parse(value: impl AsRef<OsStr>) -> Result<GithubRepoName, GithubRepoNameError> {
        let value = value.as_ref();
        let text = value
            .to_str()
            .ok_or_else(|| GithubRepoNameError::NotUtf8(value.to_os_string()))?;
        let Some((org, name)) = text.split_once('/') else {
            return Err(GithubRepoNameError::NotOrgName(text.to_string()));
        };
        Ok(GithubRepoName {
            org: GithubOrg::try_new(org.to_string())
                .map_err(|_| GithubRepoNameError::Org(text.to_string()))?,
            name: GithubName::try_new(name.to_string())
                .map_err(|_| GithubRepoNameError::Name(text.to_string()))?,
        })
    }

    #[must_use]
    pub fn org(&self) -> &GithubOrg {
        &self.org
    }

    #[must_use]
    pub fn name(&self) -> &GithubName {
        &self.name
    }
}

impl std::fmt::Display for GithubRepoName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.org, self.name)
    }
}

impl serde::Serialize for GithubRepoName {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for GithubRepoName {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<GithubRepoName, D::Error> {
        GithubRepoName::parse(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GithubRepo {
    host: GithubHost,
    name: GithubRepoName,
}

impl GithubRepo {
    #[must_use]
    pub fn new(host: GithubHost, name: GithubRepoName) -> GithubRepo {
        GithubRepo { host, name }
    }

    #[must_use]
    pub fn host(&self) -> &GithubHost {
        &self.host
    }

    #[must_use]
    pub fn name(&self) -> &GithubRepoName {
        &self.name
    }
}
