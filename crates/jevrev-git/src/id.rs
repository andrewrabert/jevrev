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
pub struct GitObjectId(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{text:?} is not an object id")]
pub struct InvalidObjectId {
    pub text: String,
}

impl GitObjectId {
    pub fn parse(text: &str) -> Result<GitObjectId, InvalidObjectId> {
        GitObjectId::try_new(text.to_string()).map_err(|_| InvalidObjectId {
            text: text.to_string(),
        })
    }

    pub(crate) fn from_gix(id: gix::hash::ObjectId) -> GitObjectId {
        GitObjectId::try_new(id.to_string()).expect("a SHA-1 object id is 40 lowercase hex digits")
    }

    pub(crate) fn to_gix(&self) -> gix::hash::ObjectId {
        gix::hash::ObjectId::from_hex(self.as_bytes()).expect("a GitObjectId is 40 hex digits")
    }
}
