use crate::Error;
use crate::decision::api::Probability;
use crate::gitignore::Pattern;
use anyhow::anyhow;
use std::path::{Path, PathBuf};

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Deserialize,
    schemars::JsonSchema,
    strum::AsRefStr,
    strum::VariantArray,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Language {
    Rust,
    Python,
    Sh,
    Just,
    Markdown,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(try_from = "RawWhen")]
pub struct When {
    pub language: Vec<Language>,
    pub matches: Vec<Pattern>,
    pub exists: Vec<Pattern>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// String: the defect the rule flags.
    pub flags: String,
    /// List of strings: examples of code that keeps the rule. Absent: no examples.
    #[serde(default)]
    pub good: Vec<String>,
    /// List of strings: examples of code that breaks the rule. Absent: no examples.
    #[serde(default)]
    pub bad: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum Conditions {
    Given(Vec<When>),
    Absent,
}

#[derive(Debug, Clone)]
pub struct RuleSet {
    pub when: Conditions,
    pub error_threshold: Probability,
    pub rules: Vec<Rule>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawWhen {
    /// List of language names, one of which the file must be in. Absent or empty: any file.
    #[serde(default)]
    language: Vec<Language>,
    /// List of gitignore patterns the file's path must match. Absent or empty: any path.
    #[serde(default)]
    matches: Vec<String>,
    /// List of gitignore patterns, each of which some path of the source must match. Absent or empty: no requirement.
    #[serde(default)]
    exists: Vec<String>,
}

impl TryFrom<RawWhen> for When {
    type Error = Error;

    fn try_from(raw: RawWhen) -> Result<When, Error> {
        let patterns = |texts: &[String]| texts.iter().map(|text| Pattern::new(text)).collect();
        Ok(When {
            language: raw.language,
            matches: patterns(&raw.matches),
            exists: patterns(&raw.exists),
        })
    }
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawRuleSet {
    /// String: what the rule set is for. It has no effect on a scan.
    #[serde(rename = "description")]
    _description: Option<String>,
    /// List of selectors: the files the rule set reviews. Absent or empty: it reviews no file.
    #[schemars(with = "Option<Vec<RawWhen>>")]
    when: Option<Vec<When>>,
    /// Number from 0 to 1: the least probability at which a broken rule is a finding.
    #[schemars(with = "f64", range(min = 0.0, max = 1.0))]
    error_threshold: Probability,
    /// List of rules.
    rules: Vec<Rule>,
}

impl When {
    /// The keys a selector is read with.
    #[must_use]
    pub fn schema() -> schemars::Schema {
        schemars::schema_for!(RawWhen)
    }
}

impl Rule {
    /// The keys a rule is read with.
    #[must_use]
    pub fn schema() -> schemars::Schema {
        schemars::schema_for!(Rule)
    }
}

impl RuleSet {
    /// The keys a rule set file is read with.
    #[must_use]
    pub fn schema() -> schemars::Schema {
        schemars::schema_for!(RawRuleSet)
    }

    pub fn parse(text: &str) -> Result<RuleSet, Error> {
        let raw: RawRuleSet = serde_saphyr::from_str(text)?;
        Ok(RuleSet {
            when: raw.when.map_or(Conditions::Absent, Conditions::Given),
            error_threshold: raw.error_threshold,
            rules: raw.rules,
        })
    }

    pub fn load(path: &Path) -> Result<RuleSet, Error> {
        RuleFile::read(path)?.parse()
    }
}

/// A rule set's file: its path and its text, as read.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RuleFile {
    pub path: PathBuf,
    pub text: String,
}

impl RuleFile {
    pub fn read(path: &Path) -> Result<RuleFile, Error> {
        let text = std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| String::from_utf8(bytes).map_err(|e| e.to_string()))
            .map_err(|cause| anyhow!("rule set {}: {cause}", path.display()))?;
        Ok(RuleFile {
            path: path.to_path_buf(),
            text,
        })
    }

    pub fn parse(&self) -> Result<RuleSet, Error> {
        RuleSet::parse(&self.text)
            .map_err(|cause| anyhow!("rule set {}: {cause}", self.path.display()))
    }
}
