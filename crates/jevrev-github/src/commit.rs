#[nutype::nutype(
    validate(regex = "^[0-9a-f]{40}$"),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        Deref,
        Serialize,
        Deserialize
    )
)]
pub struct CommitSha(String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidCommitSha {
    pub text: String,
}

impl std::fmt::Display for InvalidCommitSha {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} is not an object id", self.text)
    }
}

impl std::error::Error for InvalidCommitSha {}

impl CommitSha {
    pub fn parse(text: &str) -> Result<CommitSha, InvalidCommitSha> {
        CommitSha::try_new(text.to_string()).map_err(|_| InvalidCommitSha {
            text: text.to_string(),
        })
    }
}

#[nutype::nutype(
    validate(regex = r"^[^\s\x00-\x1f\x7f-][^\s\x00-\x1f\x7f]*$"),
    derive(Debug, Clone, PartialEq, Eq, Display, Deref)
)]
pub struct Ref(String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidRef {
    pub text: String,
}

impl std::fmt::Display for InvalidRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} is not a revision", self.text)
    }
}

impl std::error::Error for InvalidRef {}

impl Ref {
    pub fn parse(text: &str) -> Result<Ref, InvalidRef> {
        Ref::try_new(text.to_string()).map_err(|_| InvalidRef {
            text: text.to_string(),
        })
    }
}
