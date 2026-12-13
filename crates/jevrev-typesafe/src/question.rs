//! Questions and requests: what the caller asks jev, checked against the request rules at
//! construction so that an invalid request has no representation.

use std::collections::BTreeSet;

use crate::caller::{
    AssetReference, Bytes, Count, ImageData, Model, Nesting, OptionName, QuestionName, Structure,
    Text, Tokens,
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

/// The value of instructions, a Choice option description, a Score level or a Noul criterion:
/// text or JSON structure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// Natural-language text.
    Text(Text),
    /// A JSON object or array.
    Structure(Structure),
}

impl Entry {
    /// How deeply the entry nests; text does not nest.
    pub(crate) fn nesting(&self) -> Nesting {
        match self {
            Entry::Text(_) => Nesting::FLAT,
            Entry::Structure(structure) => structure.nesting(),
        }
    }
}

/// The content every question in a request refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    entry: Entry,
}

impl State {
    /// State from text or structure.
    #[must_use]
    pub fn new(entry: Entry) -> State {
        State { entry }
    }

    /// The state's content.
    pub(crate) fn entry(&self) -> &Entry {
        &self.entry
    }
}

/// What counts as a yes and what counts as a no for a Noul.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoulCriteria {
    yes: Entry,
    no: Entry,
}

impl NoulCriteria {
    /// Criteria from a description of a yes and of a no.
    #[must_use]
    pub fn new(yes: Entry, no: Entry) -> NoulCriteria {
        NoulCriteria { yes, no }
    }

    /// What counts as a yes.
    pub(crate) fn yes(&self) -> &Entry {
        &self.yes
    }

    /// What counts as a no.
    pub(crate) fn no(&self) -> &Entry {
        &self.no
    }
}

/// A yes/no question or statement, answered with the probability of yes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoulQuestion {
    instructions: Entry,
    criteria: Option<NoulCriteria>,
}

impl NoulQuestion {
    /// A Noul with optional criteria, nested at most `NESTING_LIMIT` levels within its criteria.
    pub fn new(
        instructions: Entry,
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
    pub(crate) fn instructions(&self) -> &Entry {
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
    instructions: Entry,
    options: Vec<(OptionName, Entry)>,
}

impl ChoiceQuestion {
    /// A Choice of 1 to 255 uniquely named options, each with a description.
    pub fn new(
        instructions: Entry,
        options: Vec<(OptionName, Entry)>,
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
    pub(crate) fn instructions(&self) -> &Entry {
        &self.instructions
    }

    /// The options, in the caller's order.
    pub(crate) fn options(&self) -> &[(OptionName, Entry)] {
        &self.options
    }
}

/// A question that rates content against ordered levels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScoreQuestion {
    instructions: Entry,
    levels: Vec<Entry>,
}

impl ScoreQuestion {
    /// A Score of 2 to 10 levels, lowest first.
    pub fn new(instructions: Entry, levels: Vec<Entry>) -> Result<ScoreQuestion, JevError> {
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
                .map(Entry::nesting)
                .max()
                .unwrap_or(Nesting::FLAT),
        )?;
        Ok(ScoreQuestion {
            instructions,
            levels,
        })
    }

    /// What to rate.
    pub(crate) fn instructions(&self) -> &Entry {
        &self.instructions
    }

    /// The levels, lowest first; a level's number is its position.
    pub(crate) fn levels(&self) -> &[Entry] {
        &self.levels
    }
}

/// A question that locates what its instructions describe in an image of the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxQuestion {
    instructions: Entry,
}

impl BoxQuestion {
    /// A Box from what to locate.
    #[must_use]
    pub fn new(instructions: Entry) -> BoxQuestion {
        BoxQuestion { instructions }
    }

    /// What to locate.
    pub(crate) fn instructions(&self) -> &Entry {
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
