use std::ffi::OsStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenError {
    NotUtf8,
    Empty,
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenError::NotUtf8 => f.write_str("the GitHub token is not UTF-8"),
            TokenError::Empty => f.write_str("the GitHub token is empty"),
        }
    }
}

impl std::error::Error for TokenError {}

#[derive(Clone)]
pub struct Token(String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(..)")
    }
}

impl Token {
    pub fn try_new(value: impl AsRef<OsStr>) -> Result<Token, TokenError> {
        let value = value.as_ref();
        let text = value.to_str().ok_or(TokenError::NotUtf8)?;
        if text.is_empty() {
            return Err(TokenError::Empty);
        }
        Ok(Token(text.to_string()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
