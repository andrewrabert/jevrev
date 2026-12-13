//! Questions and requests: what the caller asks jev, checked against the request rules at
//! construction so that an invalid request has no representation.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::caller::{
    AssetReference, Bytes, Count, ImageData, Model, Nesting, OptionName, QuestionName, Tokens,
};
use crate::error::JevError;

/// The most nested levels of objects and arrays in each of state, instructions and criteria.
pub(crate) const NESTING_LIMIT: Nesting = Nesting::new(64);
/// The fewest options a Choice offers.
pub(crate) const CHOICE_OPTIONS_LEAST: Count = Count::new(1);
/// The most options a Choice offers.
pub(crate) const CHOICE_OPTIONS_MOST: Count = Count::new(255);
/// The fewest levels a Score has.
pub(crate) const SCORE_LEVELS_LEAST: Count = Count::new(2);
/// The most levels a Score has.
pub(crate) const SCORE_LEVELS_MOST: Count = Count::new(10);
/// The most bytes all asset references in one request take together.
pub(crate) const ASSET_REFERENCES_LONGEST: Bytes = Bytes::new(65_536);

/// What every question in a request is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    value: Value,
}

impl State {
    /// A state that is text.
    #[must_use]
    pub fn text(text: &str) -> State {
        State {
            value: Value::String(text.to_owned()),
        }
    }

    /// A state of named fields, nested at most `NESTING_LIMIT` levels.
    pub fn fields(fields: impl serde::Serialize) -> Result<State, JevError> {
        Ok(State {
            value: checked_fields(fields)?,
        })
    }

    pub(crate) fn value(&self) -> &Value {
        &self.value
    }
}

/// What a question asks about the state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instructions {
    value: Value,
}

impl Instructions {
    /// Instructions that are text.
    #[must_use]
    pub fn text(text: &str) -> Instructions {
        Instructions {
            value: Value::String(text.to_owned()),
        }
    }

    /// Instructions of named fields, nested at most `NESTING_LIMIT` levels.
    pub fn fields(fields: impl serde::Serialize) -> Result<Instructions, JevError> {
        Ok(Instructions {
            value: checked_fields(fields)?,
        })
    }

    pub(crate) fn value(&self) -> &Value {
        &self.value
    }
}

/// What one answer means: true or false of a Noul, an option of a Choice, a level of a Score.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Criterion {
    value: Value,
}

impl Criterion {
    /// A criterion that is text.
    #[must_use]
    pub fn text(text: &str) -> Criterion {
        Criterion {
            value: Value::String(text.to_owned()),
        }
    }

    /// A criterion of named fields, nested at most `NESTING_LIMIT` levels.
    pub fn fields(fields: impl serde::Serialize) -> Result<Criterion, JevError> {
        Ok(Criterion {
            value: checked_fields(fields)?,
        })
    }

    pub(crate) fn value(&self) -> &Value {
        &self.value
    }

    fn nesting(&self) -> Nesting {
        nesting_of(&self.value)
    }
}

/// What counts as a yes and what counts as a no for a Noul.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoulCriteria {
    yes: Criterion,
    no: Criterion,
}

impl NoulCriteria {
    /// Criteria from a description of a yes and of a no.
    #[must_use]
    pub fn new(yes: Criterion, no: Criterion) -> NoulCriteria {
        NoulCriteria { yes, no }
    }

    /// What counts as a yes.
    pub(crate) fn yes(&self) -> &Criterion {
        &self.yes
    }

    /// What counts as a no.
    pub(crate) fn no(&self) -> &Criterion {
        &self.no
    }
}

/// A yes/no question or statement, answered with the probability of yes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoulQuestion {
    instructions: Instructions,
    criteria: Option<NoulCriteria>,
}

impl NoulQuestion {
    /// A Noul with optional criteria, nested at most `NESTING_LIMIT` levels within its criteria.
    pub fn new(
        instructions: Instructions,
        criteria: Option<NoulCriteria>,
    ) -> Result<NoulQuestion, JevError> {
        if let Some(criteria) = &criteria {
            criteria_within_nesting(criteria.yes.nesting().max(criteria.no.nesting()))?;
        }
        Ok(NoulQuestion {
            instructions,
            criteria,
        })
    }

    /// The question or statement.
    pub(crate) fn instructions(&self) -> &Instructions {
        &self.instructions
    }

    /// The criteria, when given.
    pub(crate) fn criteria(&self) -> Option<&NoulCriteria> {
        self.criteria.as_ref()
    }
}

/// A question that selects one option from a set the caller defines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceQuestion {
    instructions: Instructions,
    options: Vec<(OptionName, Criterion)>,
}

impl ChoiceQuestion {
    /// A Choice of 1 to 255 uniquely named options, each with a description.
    pub fn new(
        instructions: Instructions,
        options: Vec<(OptionName, Criterion)>,
    ) -> Result<ChoiceQuestion, JevError> {
        let count = Count::new(options.len());
        if count < CHOICE_OPTIONS_LEAST || count > CHOICE_OPTIONS_MOST {
            return Err(JevError::ChoiceOptionCount {
                count,
                least: CHOICE_OPTIONS_LEAST,
                most: CHOICE_OPTIONS_MOST,
            });
        }
        let mut seen = BTreeSet::new();
        for (name, _) in &options {
            if !seen.insert(name) {
                return Err(JevError::DuplicateOptionName { name: name.clone() });
            }
        }
        criteria_within_nesting(
            options
                .iter()
                .map(|(_, description)| description.nesting())
                .max()
                .unwrap_or(Nesting::FLAT),
        )?;
        Ok(ChoiceQuestion {
            instructions,
            options,
        })
    }

    /// What to decide.
    pub(crate) fn instructions(&self) -> &Instructions {
        &self.instructions
    }

    /// The options, in the caller's order.
    pub(crate) fn options(&self) -> &[(OptionName, Criterion)] {
        &self.options
    }
}

/// A question that rates content against ordered levels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScoreQuestion {
    instructions: Instructions,
    levels: Vec<Criterion>,
}

impl ScoreQuestion {
    /// A Score of 2 to 10 levels, lowest first.
    pub fn new(
        instructions: Instructions,
        levels: Vec<Criterion>,
    ) -> Result<ScoreQuestion, JevError> {
        let count = Count::new(levels.len());
        if count < SCORE_LEVELS_LEAST || count > SCORE_LEVELS_MOST {
            return Err(JevError::ScoreLevelCount {
                count,
                least: SCORE_LEVELS_LEAST,
                most: SCORE_LEVELS_MOST,
            });
        }
        criteria_within_nesting(
            levels
                .iter()
                .map(Criterion::nesting)
                .max()
                .unwrap_or(Nesting::FLAT),
        )?;
        Ok(ScoreQuestion {
            instructions,
            levels,
        })
    }

    /// What to rate.
    pub(crate) fn instructions(&self) -> &Instructions {
        &self.instructions
    }

    /// The levels, lowest first; a level's number is its position.
    pub(crate) fn levels(&self) -> &[Criterion] {
        &self.levels
    }
}

/// A question that locates what its instructions describe in an image of the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxQuestion {
    instructions: Instructions,
}

impl BoxQuestion {
    /// A Box from what to locate.
    #[must_use]
    pub fn new(instructions: Instructions) -> BoxQuestion {
        BoxQuestion { instructions }
    }

    /// What to locate.
    pub(crate) fn instructions(&self) -> &Instructions {
        &self.instructions
    }
}

/// One typed question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    /// Yes or no.
    Noul(NoulQuestion),
    /// One of a set of options.
    Choice(ChoiceQuestion),
    /// A position on ordered levels.
    Score(ScoreQuestion),
    /// Where something is in an image.
    Box(BoxQuestion),
}

/// The named questions of one request: at least one, each name once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Questions {
    questions: Vec<(QuestionName, Question)>,
}

impl Questions {
    /// A non-empty set of uniquely named questions, in the caller's order.
    pub fn new(questions: Vec<(QuestionName, Question)>) -> Result<Questions, JevError> {
        if questions.is_empty() {
            return Err(JevError::NoQuestions);
        }
        let mut seen = BTreeSet::new();
        for (name, _) in &questions {
            if !seen.insert(name) {
                return Err(JevError::DuplicateQuestionName { name: name.clone() });
            }
        }
        Ok(Questions { questions })
    }

    /// The named questions, in the caller's order.
    pub(crate) fn iter(&self) -> std::slice::Iter<'_, (QuestionName, Question)> {
        self.questions.iter()
    }
}

/// The format of an image file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    /// PNG.
    Png,
    /// JPEG.
    Jpg,
}

/// An image that replaces its reference wherever the reference appears in the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    reference: AssetReference,
    format: ImageFormat,
    data: ImageData,
    tokens: Tokens,
}

impl Asset {
    /// An image with its reference, format, data and the input tokens one use of it costs.
    #[must_use]
    pub fn new(
        reference: AssetReference,
        format: ImageFormat,
        data: ImageData,
        tokens: Tokens,
    ) -> Asset {
        Asset {
            reference,
            format,
            data,
            tokens,
        }
    }

    /// The reference it replaces.
    pub(crate) fn reference(&self) -> &AssetReference {
        &self.reference
    }

    pub(crate) fn format(&self) -> ImageFormat {
        self.format
    }

    pub(crate) fn data(&self) -> &ImageData {
        &self.data
    }

    /// The input tokens one use of the image costs, as the caller states it.
    pub(crate) fn tokens(&self) -> Tokens {
        self.tokens
    }
}

/// The images of one request: each reference once, all references together within
/// `ASSET_REFERENCES_LONGEST` bytes. May be empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assets {
    assets: Vec<Asset>,
}

impl Assets {
    /// Uniquely referenced assets whose references fit the limit; none is allowed.
    pub fn new(assets: Vec<Asset>) -> Result<Assets, JevError> {
        let mut total = Bytes::NONE;
        for (index, asset) in assets.iter().enumerate() {
            if assets[..index]
                .iter()
                .any(|earlier| earlier.reference == asset.reference)
            {
                return Err(JevError::DuplicateAssetReference {
                    reference: asset.reference.clone(),
                });
            }
            total = total.plus(asset.reference.size());
        }
        if total > ASSET_REFERENCES_LONGEST {
            return Err(JevError::AssetReferencesTooLong {
                size: total,
                limit: ASSET_REFERENCES_LONGEST,
            });
        }
        Ok(Assets { assets })
    }

    /// The assets, in the caller's order.
    pub(crate) fn iter(&self) -> std::slice::Iter<'_, Asset> {
        self.assets.iter()
    }
}

/// Which context limits a request is held to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextLength {
    /// The default limits: per-question and per-request.
    Default,
    /// Long context: both limits raised, sent as the long-context header.
    Long,
}

/// One System One request: a model, a state, named questions, images and a context length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    model: Model,
    state: State,
    questions: Questions,
    assets: Assets,
    context_length: ContextLength,
}

impl Request {
    /// A request; a Box question needs at least one image in the request.
    pub fn new(
        model: Model,
        state: State,
        questions: Questions,
        assets: Assets,
        context_length: ContextLength,
    ) -> Result<Request, JevError> {
        let asks_box = questions
            .iter()
            .any(|(_, question)| matches!(question, Question::Box(_)));
        if asks_box && assets.iter().next().is_none() {
            return Err(JevError::BoxWithoutImage);
        }
        Ok(Request {
            model,
            state,
            questions,
            assets,
            context_length,
        })
    }

    pub(crate) fn model(&self) -> &Model {
        &self.model
    }

    pub(crate) fn state(&self) -> &State {
        &self.state
    }

    pub(crate) fn questions(&self) -> &Questions {
        &self.questions
    }

    pub(crate) fn assets(&self) -> &Assets {
        &self.assets
    }

    pub(crate) fn context_length(&self) -> ContextLength {
        self.context_length
    }
}

/// Checks that criteria whose deepest value nests this deep stay within `NESTING_LIMIT`,
/// counting the criteria object or array itself as one level.
fn criteria_within_nesting(deepest_value: Nesting) -> Result<(), JevError> {
    let nesting = deepest_value.deeper();
    if nesting > NESTING_LIMIT {
        return Err(JevError::TooDeep {
            nesting,
            limit: NESTING_LIMIT,
        });
    }
    Ok(())
}

/// Fields as sent: an object or array, nested at most `NESTING_LIMIT` levels.
fn checked_fields(fields: impl serde::Serialize) -> Result<Value, JevError> {
    let value = serde_json::to_value(fields).map_err(|_| JevError::Unserializable)?;
    if !(value.is_object() || value.is_array()) {
        return Err(JevError::NotFields);
    }
    let nesting = nesting_of(&value);
    if nesting > NESTING_LIMIT {
        return Err(JevError::TooDeep {
            nesting,
            limit: NESTING_LIMIT,
        });
    }
    Ok(value)
}

/// How many levels of objects and arrays nest in a value.
fn nesting_of(value: &Value) -> Nesting {
    match value {
        Value::Array(items) => items
            .iter()
            .map(nesting_of)
            .max()
            .unwrap_or(Nesting::FLAT)
            .deeper(),
        Value::Object(fields) => fields
            .values()
            .map(nesting_of)
            .max()
            .unwrap_or(Nesting::FLAT)
            .deeper(),
        _ => Nesting::FLAT,
    }
}
