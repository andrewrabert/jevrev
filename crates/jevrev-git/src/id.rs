/// A git object id, written as its 40 lowercase hex digits.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GitObjectId(gix::hash::ObjectId);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{text:?} is not an object id")]
pub struct InvalidObjectId {
    pub text: String,
}

impl GitObjectId {
    pub fn parse(text: &str) -> Result<GitObjectId, InvalidObjectId> {
        gix::hash::ObjectId::from_hex(text.as_bytes())
            .map(GitObjectId)
            .map_err(|_| InvalidObjectId {
                text: text.to_string(),
            })
    }

    pub(crate) fn from_gix(id: gix::hash::ObjectId) -> GitObjectId {
        GitObjectId(id)
    }

    pub(crate) fn to_gix(&self) -> gix::hash::ObjectId {
        self.0
    }
}

impl std::fmt::Display for GitObjectId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl serde::Serialize for GitObjectId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for GitObjectId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<GitObjectId, D::Error> {
        GitObjectId::parse(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}
