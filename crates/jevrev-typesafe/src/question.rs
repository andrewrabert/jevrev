use std::collections::BTreeSet;

use serde_json::Value;

use crate::caller::{
    AssetReference, Bytes, Count, ImageData, Model, Nesting, OptionName, QuestionName, Tokens,
};
use crate::error::JevError;

pub(crate) const NESTING_LIMIT: Nesting = Nesting::new(64);
pub(crate) const CHOICE_OPTIONS_LEAST: Count = Count::new(1);
pub(crate) const CHOICE_OPTIONS_MOST: Count = Count::new(255);
pub(crate) const SCORE_LEVELS_LEAST: Count = Count::new(2);
pub(crate) const SCORE_LEVELS_MOST: Count = Count::new(10);
pub(crate) const ASSET_REFERENCES_LONGEST: Bytes = Bytes::new(65_536);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    value: Value,
}

impl State {
    #[must_use]
    pub fn text(text: &str) -> State {
        State {
            value: Value::String(text.to_owned()),
        }
    }

    pub fn fields(fields: impl serde::Serialize) -> Result<State, JevError> {
        Ok(State {
            value: checked_fields(fields)?,
        })
    }

    pub(crate) fn value(&self) -> &Value {
        &self.value
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instructions {
    value: Value,
}

impl Instructions {
    #[must_use]
    pub fn text(text: &str) -> Instructions {
        Instructions {
            value: Value::String(text.to_owned()),
        }
    }

    pub fn fields(fields: impl serde::Serialize) -> Result<Instructions, JevError> {
        Ok(Instructions {
            value: checked_fields(fields)?,
        })
    }

    pub(crate) fn value(&self) -> &Value {
        &self.value
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Criterion {
    value: Value,
}

impl Criterion {
    #[must_use]
    pub fn text(text: &str) -> Criterion {
        Criterion {
            value: Value::String(text.to_owned()),
        }
    }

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoulCriteria {
    yes: Criterion,
    no: Criterion,
}

impl NoulCriteria {
    #[must_use]
    pub fn new(yes: Criterion, no: Criterion) -> NoulCriteria {
        NoulCriteria { yes, no }
    }

    pub(crate) fn yes(&self) -> &Criterion {
        &self.yes
    }

    pub(crate) fn no(&self) -> &Criterion {
        &self.no
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoulQuestion {
    instructions: Instructions,
    criteria: Option<NoulCriteria>,
}

impl NoulQuestion {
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

    pub(crate) fn instructions(&self) -> &Instructions {
        &self.instructions
    }

    pub(crate) fn criteria(&self) -> Option<&NoulCriteria> {
        self.criteria.as_ref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceQuestion {
    instructions: Instructions,
    options: Vec<(OptionName, Criterion)>,
}

impl ChoiceQuestion {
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

    pub(crate) fn instructions(&self) -> &Instructions {
        &self.instructions
    }

    pub(crate) fn options(&self) -> &[(OptionName, Criterion)] {
        &self.options
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScoreQuestion {
    instructions: Instructions,
    levels: Vec<Criterion>,
}

impl ScoreQuestion {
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

    pub(crate) fn instructions(&self) -> &Instructions {
        &self.instructions
    }

    pub(crate) fn levels(&self) -> &[Criterion] {
        &self.levels
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxQuestion {
    instructions: Instructions,
}

impl BoxQuestion {
    #[must_use]
    pub fn new(instructions: Instructions) -> BoxQuestion {
        BoxQuestion { instructions }
    }

    pub(crate) fn instructions(&self) -> &Instructions {
        &self.instructions
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    Noul(NoulQuestion),
    Choice(ChoiceQuestion),
    Score(ScoreQuestion),
    Box(BoxQuestion),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Questions {
    questions: Vec<(QuestionName, Question)>,
}

impl Questions {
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

    pub(crate) fn iter(&self) -> std::slice::Iter<'_, (QuestionName, Question)> {
        self.questions.iter()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpg,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    reference: AssetReference,
    format: ImageFormat,
    data: ImageData,
    tokens: Tokens,
}

impl Asset {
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

    pub(crate) fn reference(&self) -> &AssetReference {
        &self.reference
    }

    pub(crate) fn format(&self) -> ImageFormat {
        self.format
    }

    pub(crate) fn data(&self) -> &ImageData {
        &self.data
    }

    pub(crate) fn tokens(&self) -> Tokens {
        self.tokens
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assets {
    assets: Vec<Asset>,
}

impl Assets {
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

    pub(crate) fn iter(&self) -> std::slice::Iter<'_, Asset> {
        self.assets.iter()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextLength {
    Default,
    Long,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    model: Model,
    state: State,
    questions: Questions,
    assets: Assets,
    context_length: ContextLength,
}

impl Request {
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
