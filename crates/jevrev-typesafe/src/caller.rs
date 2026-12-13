//! Caller edge: every raw value (text, number, duration) becomes a domain value here, through
//! exactly one checked constructor per type, and leaves through the accessors here.
//! Primitives appear in signatures and fields only in this module and in the wire edge.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::num::NonZeroUsize;
use std::time::Duration;

use crate::error::JevError;
use crate::wire;

/// A run of ASCII letters up to this long is one token.
const ASCII_RUN_ONE_TOKEN_LONGEST: u64 = 8;
/// A longer run of ASCII letters is one token per this many letters, rounded up.
const ASCII_LETTERS_PER_TOKEN: u64 = 4;
/// A run of other alphabetic characters is one token per this many, rounded up.
const OTHER_LETTERS_PER_TOKEN: u64 = 3;
/// From this character upward, each alphabetic character is one token.
const WIDE_CHARACTERS_FROM: char = '\u{2E80}';
/// The longest asset reference, in bytes of UTF-8.
const ASSET_REFERENCE_LONGEST: usize = 1_024;
/// The largest image file, in decoded bytes (16 MiB).
const IMAGE_FILE_LARGEST: u64 = 16 * 1_024 * 1_024;
/// Characters in one base64 group.
const BASE64_GROUP: usize = 4;
/// Decoded bytes in one base64 group.
const BASE64_GROUP_BYTES: u64 = 3;
/// The base64 padding character.
const BASE64_PADDING: u8 = b'=';
/// The most padding characters a base64 text ends with.
const BASE64_PADDING_MOST: usize = 2;
/// Doubling multiplies by this.
const DOUBLE: u32 = 2;
/// A share is counted in thousandths.
const PER_MILLE: u64 = 1_000;
/// Thousandths in one percent, for display.
const PER_MILLE_PER_PERCENT: u64 = 10;
/// The product that names the calling application to jev, such as `name/version`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserAgent {
    product: String,
}

impl UserAgent {
    /// Text of visible ASCII characters and spaces, with at least one visible character.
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

    /// The product as text.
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
    /// A non-empty key of visible ASCII characters, as a bearer token requires.
    pub fn new(key: &str) -> Result<ApiKey, JevError> {
        if key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(JevError::InvalidApiKey);
        }
        Ok(ApiKey {
            key: key.to_owned(),
        })
    }

    /// The key as text.
    pub(crate) fn as_str(&self) -> &str {
        &self.key
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ApiKey(..)")
    }
}

/// The name or alias of the model that answers a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    name: String,
}

impl Model {
    /// A non-empty model name or alias.
    pub fn new(name: &str) -> Result<Model, JevError> {
        if name.is_empty() {
            return Err(JevError::EmptyModel);
        }
        Ok(Model {
            name: name.to_owned(),
        })
    }

    /// The name as text.
    pub(crate) fn as_str(&self) -> &str {
        &self.name
    }
}

/// The name a caller gives a question; answers come back under it. Not sent to the model.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QuestionName {
    name: String,
}

impl QuestionName {
    /// Any text names a question.
    #[must_use]
    pub fn new(name: &str) -> QuestionName {
        QuestionName {
            name: name.to_owned(),
        }
    }

    /// The name as text.
    pub(crate) fn as_str(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for QuestionName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.name)
    }
}

/// The name of one option of a Choice; a Choice answer names one of these.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OptionName {
    name: String,
}

impl OptionName {
    /// Any text names an option.
    #[must_use]
    pub fn new(name: &str) -> OptionName {
        OptionName {
            name: name.to_owned(),
        }
    }

    /// The name as text.
    pub(crate) fn as_str(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for OptionName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.name)
    }
}

/// Natural-language text: a string state, instructions, or a description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text {
    text: String,
}

impl Text {
    /// Any UTF-8 text.
    #[must_use]
    pub fn new(text: &str) -> Text {
        Text {
            text: text.to_owned(),
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    /// The estimated input tokens of this text, by the crate's token-estimate rules.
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
                // A line break, a digit, a punctuation character, a wide alphabetic
                // character, or any other character: one token each.
                total += 1;
            }
        }
        Tokens::new(total)
    }

    /// How many times an asset reference appears in this text.
    pub(crate) fn uses_of(&self, reference: &AssetReference) -> Count {
        Count::new(self.text.matches(reference.as_str()).count())
    }
}

/// JSON structure: an object or array of finite values, nested at most `NESTING_LIMIT` levels,
/// held as compact JSON.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Structure {
    json: Text,
    nesting: Nesting,
}

impl Structure {
    /// Parses JSON text into a structure; rejects non-JSON, non-finite numbers, values that are
    /// not an object or array, and nesting beyond `NESTING_LIMIT`.
    pub fn parse(json: &str) -> Result<Structure, JevError> {
        let (json, nesting) = wire::parse_structure(json)?;
        Ok(Structure { json, nesting })
    }

    /// The compact JSON, as text to count or send.
    pub(crate) fn json(&self) -> &Text {
        &self.json
    }

    /// How deeply the structure nests.
    pub(crate) fn nesting(&self) -> Nesting {
        self.nesting
    }
}

/// How many requests one client keeps in flight to jev at most.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Concurrency {
    requests: NonZeroUsize,
}

impl Concurrency {
    /// A positive count of requests.
    #[must_use]
    pub fn new(requests: NonZeroUsize) -> Concurrency {
        Concurrency { requests }
    }

    pub(crate) fn requests(self) -> NonZeroUsize {
        self.requests
    }
}

/// How long one request may take before it counts as a connection failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestTimeout {
    wait: Wait,
}

impl RequestTimeout {
    /// A positive duration.
    pub fn new(timeout: Duration) -> Result<RequestTimeout, JevError> {
        if timeout.is_zero() {
            return Err(JevError::ZeroTimeout);
        }
        Ok(RequestTimeout {
            wait: Wait::new(timeout),
        })
    }

    /// The timeout as a wait.
    pub(crate) fn wait(&self) -> Wait {
        self.wait
    }
}

/// A length of time to wait: one jev asked for, a backoff, or a gap between request starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Wait {
    duration: Duration,
}

impl Wait {
    /// Any duration.
    #[must_use]
    pub const fn new(duration: Duration) -> Wait {
        Wait { duration }
    }

    /// Twice this wait.
    pub(crate) fn doubled(self) -> Wait {
        Wait {
            duration: self.duration.saturating_mul(DOUBLE),
        }
    }

    /// This wait doubled once per retry.
    pub(crate) fn doubled_times(self, retries: Retries) -> Wait {
        (0..retries.count).fold(self, |wait, _| wait.doubled())
    }

    /// This wait, at most the given one.
    pub(crate) fn capped(self, most: Wait) -> Wait {
        self.min(most)
    }

    pub(crate) fn less(self, part: Wait) -> Wait {
        Wait {
            duration: self.duration.saturating_sub(part.duration),
        }
    }

    pub(crate) fn less_random_part(self, most: Share) -> Wait {
        let largest = most.of_wait(self).duration.as_nanos();
        let random = u128::from(RandomState::new().build_hasher().finish());
        let part = random % (largest + 1);
        self.less(Wait {
            duration: Duration::from_nanos(u64::try_from(part).unwrap_or(u64::MAX)),
        })
    }
}

impl fmt::Display for Wait {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}", self.duration)
    }
}

/// A reading of a clock: the time elapsed since that clock's origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClockTime {
    elapsed: Duration,
}

impl ClockTime {
    /// The time this long after the clock's origin.
    pub(crate) const fn from_elapsed(elapsed: Duration) -> ClockTime {
        ClockTime { elapsed }
    }

    /// The time elapsed since the clock's origin.
    pub(crate) fn elapsed(&self) -> Duration {
        self.elapsed
    }

    /// The time a wait after this one.
    pub(crate) fn after(self, wait: Wait) -> ClockTime {
        ClockTime {
            elapsed: self.elapsed.saturating_add(wait.duration),
        }
    }
}

/// A number of input or output tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tokens {
    tokens: u64,
}

impl Tokens {
    /// No tokens.
    pub(crate) const NONE: Tokens = Tokens { tokens: 0 };

    /// Any number of tokens.
    #[must_use]
    pub const fn new(tokens: u64) -> Tokens {
        Tokens { tokens }
    }

    /// The sum of both.
    pub(crate) fn plus(self, other: Tokens) -> Tokens {
        Tokens {
            tokens: self.tokens.saturating_add(other.tokens),
        }
    }

    /// These tokens once per counted use.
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

/// A number of bytes: of a body, an image file, or asset references.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bytes {
    bytes: u64,
}

impl Bytes {
    /// No bytes.
    pub(crate) const NONE: Bytes = Bytes { bytes: 0 };

    /// Any number of bytes.
    pub(crate) const fn new(bytes: u64) -> Bytes {
        Bytes { bytes }
    }

    /// The sum of both.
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

/// A count of things: Choice options, Score levels, uses of a reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Count {
    count: usize,
}

impl Count {
    /// Any count.
    pub(crate) const fn new(count: usize) -> Count {
        Count { count }
    }
}

impl fmt::Display for Count {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.count)
    }
}

/// How many levels of objects and arrays nest inside a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Nesting {
    levels: u32,
}

impl Nesting {
    /// A value with no object or array.
    pub(crate) const FLAT: Nesting = Nesting { levels: 0 };

    /// Any number of levels.
    pub(crate) const fn new(levels: u32) -> Nesting {
        Nesting { levels }
    }

    /// One level deeper, as when a value sits inside an object or array.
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

/// A proportion in thousandths. It may exceed the whole, as the refusal share does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    per_mille: u64,
}

impl Share {
    /// A share counted in thousandths of the whole.
    pub(crate) const fn per_mille(per_mille: u64) -> Share {
        Share { per_mille }
    }

    /// This share of a number of tokens, rounded up.
    pub(crate) fn of_tokens(self, whole: Tokens) -> Tokens {
        Tokens {
            tokens: whole
                .tokens
                .saturating_mul(self.per_mille)
                .div_ceil(PER_MILLE),
        }
    }

    /// This share of a wait, rounded down to the nanosecond.
    pub(crate) fn of_wait(self, whole: Wait) -> Wait {
        let nanos = whole.duration.as_nanos() * u128::from(self.per_mille) / u128::from(PER_MILLE);
        Wait {
            duration: Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX)),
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

/// How many times in a row one request has been sent again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Retries {
    count: u32,
}

impl Retries {
    /// Not yet retried.
    pub(crate) const NONE: Retries = Retries { count: 0 };

    /// Any number of retries.
    pub(crate) const fn new(count: u32) -> Retries {
        Retries { count }
    }

    /// One more retry.
    pub(crate) fn next(self) -> Retries {
        Retries {
            count: self.count.saturating_add(1),
        }
    }

    /// The attempts made: the first send and every retry.
    pub(crate) fn attempts(self) -> Attempts {
        Attempts {
            count: self.count.saturating_add(1),
        }
    }
}

/// How many times one request was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attempts {
    count: u32,
}

impl Attempts {
    /// Any number of attempts.
    #[must_use]
    pub const fn new(count: u32) -> Attempts {
        Attempts { count }
    }
}

impl fmt::Display for Attempts {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.count)
    }
}

/// A probability from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Probability {
    value: f64,
}

impl Probability {
    /// A number from 0 to 1, as read from a response.
    pub(crate) fn new(value: f64) -> Result<Probability, JevError> {
        unit_interval(value).map(|value| Probability { value })
    }

    #[must_use]
    pub fn value(&self) -> f64 {
        self.value
    }
}

/// Confidence from 0 to 1 in a Choice, Score or Box answer.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Confidence {
    value: f64,
}

impl Confidence {
    /// A number from 0 to 1, as read from a response.
    pub(crate) fn new(value: f64) -> Result<Confidence, JevError> {
        unit_interval(value).map(|value| Confidence { value })
    }

    #[must_use]
    pub fn value(&self) -> f64 {
        self.value
    }
}

/// A fraction from 0 to 1 of an image's width or height: one edge of a Box answer.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Fraction {
    value: f64,
}

impl Fraction {
    /// A number from 0 to 1, as read from a response.
    pub(crate) fn new(value: f64) -> Result<Fraction, JevError> {
        unit_interval(value).map(|value| Fraction { value })
    }

    #[must_use]
    pub fn value(&self) -> f64 {
        self.value
    }
}

/// The expected score of a Score answer: the probability-weighted mean of the level numbers.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct ExpectedScore {
    value: f64,
}

impl ExpectedScore {
    /// A finite number, as read from a response.
    pub(crate) fn new(value: f64) -> ExpectedScore {
        ExpectedScore { value }
    }

    #[must_use]
    pub fn value(&self) -> f64 {
        self.value
    }
}

/// The number of a Score level: its position in the levels, from zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level {
    index: usize,
}

impl Level {
    /// A level number below the question's level count, as read from a response.
    pub(crate) fn new(index: usize) -> Level {
        Level { index }
    }

    #[must_use]
    pub fn index(&self) -> usize {
        self.index
    }
}

/// What jev or the response said went wrong, as text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detail {
    text: String,
}

impl Detail {
    /// Text read from a response, or the crate's own account of a malformed response.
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

/// The placeholder text that an asset replaces wherever it appears in a request's strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetReference {
    reference: String,
}

impl AssetReference {
    /// Text that is not empty, not only whitespace, and at most 1,024 bytes of UTF-8.
    pub fn new(reference: &str) -> Result<AssetReference, JevError> {
        if reference.trim().is_empty() || reference.len() > ASSET_REFERENCE_LONGEST {
            return Err(JevError::InvalidAssetReference);
        }
        Ok(AssetReference {
            reference: reference.to_owned(),
        })
    }

    /// The reference text.
    pub(crate) fn as_str(&self) -> &str {
        &self.reference
    }

    /// The reference's size in bytes of UTF-8.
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

/// An image file, base64-encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageData {
    base64: String,
}

impl ImageData {
    /// Standard-alphabet base64 with padding and no whitespace, decoding to at most 16 MiB.
    pub fn new(base64: &str) -> Result<ImageData, JevError> {
        let bytes = base64.as_bytes();
        let padding = bytes
            .iter()
            .rev()
            .take_while(|byte| **byte == BASE64_PADDING)
            .count();
        let encoded = &bytes[..bytes.len() - padding];
        let valid = !bytes.is_empty()
            && bytes.len().is_multiple_of(BASE64_GROUP)
            && padding <= BASE64_PADDING_MOST
            && encoded
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'+' || *byte == b'/');
        if !valid {
            return Err(JevError::InvalidImageData);
        }
        let groups = u64::try_from(bytes.len() / BASE64_GROUP).unwrap_or(u64::MAX);
        let decoded = groups
            .saturating_mul(BASE64_GROUP_BYTES)
            .saturating_sub(u64::try_from(padding).unwrap_or(u64::MAX));
        if decoded > IMAGE_FILE_LARGEST {
            return Err(JevError::ImageTooLarge {
                size: Bytes::new(decoded),
                limit: Bytes::new(IMAGE_FILE_LARGEST),
            });
        }
        Ok(ImageData {
            base64: base64.to_owned(),
        })
    }

    /// The base64 text.
    pub(crate) fn as_str(&self) -> &str {
        &self.base64
    }
}

/// Accepts a number from 0 to 1; anything else is a malformed response.
fn unit_interval(value: f64) -> Result<f64, JevError> {
    if (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err(JevError::MalformedResponse {
            detail: Detail::new("a probability, confidence or fraction lies outside 0 to 1"),
        })
    }
}
