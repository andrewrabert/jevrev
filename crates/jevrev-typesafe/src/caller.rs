use std::fmt;
use std::num::NonZeroUsize;
use std::time::Duration;

use crate::error::JevError;

const ASCII_RUN_ONE_TOKEN_LONGEST: u64 = 8;
const ASCII_LETTERS_PER_TOKEN: u64 = 4;
const OTHER_LETTERS_PER_TOKEN: u64 = 3;
const WIDE_CHARACTERS_FROM: char = '\u{2E80}';
const ASSET_REFERENCE_LONGEST: usize = 1_024;
const IMAGE_FILE_LARGEST: u64 = 16 * 1_024 * 1_024;
const PER_MILLE: u64 = 1_000;
const PER_MILLE_PER_PERCENT: u64 = 10;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserAgent {
    product: String,
}

impl UserAgent {
    pub fn new(product: &str) -> Result<UserAgent, JevError> {
        let visible = |byte: u8| byte.is_ascii_graphic();
        if !product.bytes().any(visible)
            || !product.bytes().all(|byte| visible(byte) || byte == b' ')
        {
            return Err(JevError::InvalidUserAgent);
        }
        Ok(UserAgent {
            product: product.to_owned(),
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.product
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey {
    key: String,
}

impl ApiKey {
    pub fn new(key: &str) -> Result<ApiKey, JevError> {
        if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(JevError::InvalidApiKey);
        }
        Ok(ApiKey {
            key: key.to_owned(),
        })
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.key
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ApiKey(..)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    name: String,
}

impl Model {
    pub fn new(name: &str) -> Result<Model, JevError> {
        if name.is_empty() {
            return Err(JevError::EmptyModel);
        }
        Ok(Model {
            name: name.to_owned(),
        })
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.name
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QuestionName {
    name: String,
}

impl QuestionName {
    #[must_use]
    pub fn new(name: &str) -> QuestionName {
        QuestionName {
            name: name.to_owned(),
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for QuestionName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OptionName {
    name: String,
}

impl OptionName {
    #[must_use]
    pub fn new(name: &str) -> OptionName {
        OptionName {
            name: name.to_owned(),
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for OptionName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text {
    text: String,
}

impl Text {
    #[must_use]
    pub fn new(text: &str) -> Text {
        Text {
            text: text.to_owned(),
        }
    }

    pub(crate) fn tokens(&self) -> Tokens {
        let mut total: u64 = 0;
        let mut characters = self.text.chars().peekable();
        while let Some(character) = characters.next() {
            if character.is_ascii_alphabetic() {
                let mut run: u64 = 1;
                while characters.next_if(char::is_ascii_alphabetic).is_some() {
                    run += 1;
                }
                total += if run <= ASCII_RUN_ONE_TOKEN_LONGEST {
                    1
                } else {
                    run.div_ceil(ASCII_LETTERS_PER_TOKEN)
                };
            } else if character.is_alphabetic() && character < WIDE_CHARACTERS_FROM {
                let mut run: u64 = 1;
                while characters
                    .next_if(|next| {
                        next.is_alphabetic()
                            && !next.is_ascii_alphabetic()
                            && *next < WIDE_CHARACTERS_FROM
                    })
                    .is_some()
                {
                    run += 1;
                }
                total += run.div_ceil(OTHER_LETTERS_PER_TOKEN);
            } else if character == ' ' || character == '\t' {
                let mut run: u64 = 1;
                while characters
                    .next_if(|next| *next == ' ' || *next == '\t')
                    .is_some()
                {
                    run += 1;
                }
                if run > 1 || character == '\t' {
                    total += 1;
                }
            } else if character == '\r' {
                let _ = characters.next_if_eq(&'\n');
                total += 1;
            } else {
                total += 1;
            }
        }
        Tokens::new(total)
    }

    pub(crate) fn uses_of(&self, reference: &AssetReference) -> Count {
        Count::new(self.text.matches(reference.as_str()).count())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Concurrency {
    requests: NonZeroUsize,
}

impl Concurrency {
    #[must_use]
    pub fn new(requests: NonZeroUsize) -> Concurrency {
        Concurrency { requests }
    }

    pub(crate) fn requests(self) -> NonZeroUsize {
        self.requests
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestTimeout {
    duration: Duration,
}

impl RequestTimeout {
    #[must_use]
    pub fn new(timeout: Duration) -> RequestTimeout {
        RequestTimeout { duration: timeout }
    }

    pub(crate) fn duration(self) -> Duration {
        self.duration
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RetryAfter {
    duration: Duration,
}

impl RetryAfter {
    pub(crate) const fn new(duration: Duration) -> RetryAfter {
        RetryAfter { duration }
    }

    pub(crate) fn duration(self) -> Duration {
        self.duration
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tokens {
    tokens: u64,
}

impl Tokens {
    pub(crate) const NONE: Tokens = Tokens { tokens: 0 };

    #[must_use]
    pub const fn new(tokens: u64) -> Tokens {
        Tokens { tokens }
    }

    pub(crate) fn plus(self, other: Tokens) -> Tokens {
        Tokens {
            tokens: self.tokens.saturating_add(other.tokens),
        }
    }

    pub(crate) fn times(self, uses: Count) -> Tokens {
        Tokens {
            tokens: self
                .tokens
                .saturating_mul(u64::try_from(uses.count).unwrap_or(u64::MAX)),
        }
    }
}

impl fmt::Display for Tokens {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.tokens)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bytes {
    bytes: u64,
}

impl Bytes {
    pub(crate) const NONE: Bytes = Bytes { bytes: 0 };

    pub(crate) const fn new(bytes: u64) -> Bytes {
        Bytes { bytes }
    }

    pub(crate) fn plus(self, other: Bytes) -> Bytes {
        Bytes {
            bytes: self.bytes.saturating_add(other.bytes),
        }
    }
}

impl fmt::Display for Bytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Count {
    count: usize,
}

impl Count {
    pub(crate) const fn new(count: usize) -> Count {
        Count { count }
    }
}

impl fmt::Display for Count {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.count)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Nesting {
    levels: u32,
}

impl Nesting {
    pub(crate) const FLAT: Nesting = Nesting { levels: 0 };

    pub(crate) const fn new(levels: u32) -> Nesting {
        Nesting { levels }
    }

    pub(crate) fn deeper(self) -> Nesting {
        Nesting {
            levels: self.levels.saturating_add(1),
        }
    }
}

impl fmt::Display for Nesting {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.levels)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    per_mille: u64,
}

impl Share {
    pub(crate) const fn per_mille(per_mille: u64) -> Share {
        Share { per_mille }
    }

    pub(crate) fn of_tokens(self, whole: Tokens) -> Tokens {
        Tokens {
            tokens: whole
                .tokens
                .saturating_mul(self.per_mille)
                .div_ceil(PER_MILLE),
        }
    }
}

impl fmt::Display for Share {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}.{}%",
            self.per_mille / PER_MILLE_PER_PERCENT,
            self.per_mille % PER_MILLE_PER_PERCENT
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Probability {
    value: f64,
}

impl Probability {
    pub(crate) fn new(value: f64) -> Result<Probability, JevError> {
        unit_interval(value).map(|value| Probability { value })
    }

    #[must_use]
    pub fn value(&self) -> f64 {
        self.value
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Confidence {
    value: f64,
}

impl Confidence {
    pub(crate) fn new(value: f64) -> Result<Confidence, JevError> {
        unit_interval(value).map(|value| Confidence { value })
    }

    #[must_use]
    pub fn value(&self) -> f64 {
        self.value
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Fraction {
    value: f64,
}

impl Fraction {
    pub(crate) fn new(value: f64) -> Result<Fraction, JevError> {
        unit_interval(value).map(|value| Fraction { value })
    }

    #[must_use]
    pub fn value(&self) -> f64 {
        self.value
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct ExpectedScore {
    value: f64,
}

impl ExpectedScore {
    pub(crate) fn new(value: f64) -> ExpectedScore {
        ExpectedScore { value }
    }

    #[must_use]
    pub fn value(&self) -> f64 {
        self.value
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level {
    index: usize,
}

impl Level {
    pub(crate) fn new(index: usize) -> Level {
        Level { index }
    }

    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detail {
    text: String,
}

impl Detail {
    pub(crate) fn new(text: &str) -> Detail {
        Detail {
            text: text.to_owned(),
        }
    }
}

impl fmt::Display for Detail {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetReference {
    reference: String,
}

impl AssetReference {
    pub fn new(reference: &str) -> Result<AssetReference, JevError> {
        if reference.trim().is_empty() || reference.len() > ASSET_REFERENCE_LONGEST {
            return Err(JevError::InvalidAssetReference);
        }
        Ok(AssetReference {
            reference: reference.to_owned(),
        })
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.reference
    }

    pub(crate) fn size(&self) -> Bytes {
        Bytes {
            bytes: u64::try_from(self.reference.len()).unwrap_or(u64::MAX),
        }
    }
}

impl fmt::Display for AssetReference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.reference)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageData {
    bytes: Vec<u8>,
}

impl ImageData {
    pub fn new(bytes: Vec<u8>) -> Result<ImageData, JevError> {
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if size > IMAGE_FILE_LARGEST {
            return Err(JevError::ImageTooLarge {
                size: Bytes::new(size),
                limit: Bytes::new(IMAGE_FILE_LARGEST),
            });
        }
        Ok(ImageData { bytes })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

fn unit_interval(value: f64) -> Result<f64, JevError> {
    if (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err(JevError::MalformedResponse {
            detail: Detail::new("a probability, confidence or fraction lies outside 0 to 1"),
        })
    }
}
