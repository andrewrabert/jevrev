//! Answers: what jev returns for a request, already checked against the questions asked.

use crate::caller::{
    Confidence, ExpectedScore, Fraction, Level, Model, OptionName, Probability, QuestionName,
    Tokens,
};

/// A Choice answer: the chosen option, confidence, and the probability of each option.
#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceAnswer {
    choice: OptionName,
    confidence: Confidence,
    probabilities: Vec<(OptionName, Probability)>,
}

impl ChoiceAnswer {
    /// An answer read from a response; every name is an option the question offered.
    pub(crate) fn new(
        choice: OptionName,
        confidence: Confidence,
        probabilities: Vec<(OptionName, Probability)>,
    ) -> ChoiceAnswer {
        ChoiceAnswer {
            choice,
            confidence,
            probabilities,
        }
    }

    /// The option with the highest probability.
    #[must_use]
    pub fn choice(&self) -> &OptionName {
        &self.choice
    }

    /// Confidence in the chosen option.
    #[must_use]
    pub fn confidence(&self) -> Confidence {
        self.confidence
    }

    /// The probability of each option.
    #[must_use]
    pub fn probabilities(&self) -> &[(OptionName, Probability)] {
        &self.probabilities
    }
}

/// A Score answer: the expected score, confidence, and the probability of each level.
#[derive(Clone, Debug, PartialEq)]
pub struct ScoreAnswer {
    score: ExpectedScore,
    confidence: Confidence,
    probabilities: Vec<(Level, Probability)>,
}

impl ScoreAnswer {
    /// An answer read from a response; every level is one the question has.
    pub(crate) fn new(
        score: ExpectedScore,
        confidence: Confidence,
        probabilities: Vec<(Level, Probability)>,
    ) -> ScoreAnswer {
        ScoreAnswer {
            score,
            confidence,
            probabilities,
        }
    }

    /// The expected score.
    #[must_use]
    pub fn score(&self) -> ExpectedScore {
        self.score
    }

    /// Confidence in the score.
    #[must_use]
    pub fn confidence(&self) -> Confidence {
        self.confidence
    }

    /// The probability of each level.
    #[must_use]
    pub fn probabilities(&self) -> &[(Level, Probability)] {
        &self.probabilities
    }
}

/// Whether jev gave a confidence for a Box answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BoxConfidence {
    /// jev gave this confidence.
    Given(Confidence),
    /// The model does not provide confidence for this answer.
    NotGiven,
}

/// A Box answer: the four edges of the box, as fractions of the image, and its confidence.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxAnswer {
    top: Fraction,
    bottom: Fraction,
    left: Fraction,
    right: Fraction,
    confidence: BoxConfidence,
}

impl BoxAnswer {
    /// An answer read from a response.
    pub(crate) fn new(
        top: Fraction,
        bottom: Fraction,
        left: Fraction,
        right: Fraction,
        confidence: BoxConfidence,
    ) -> BoxAnswer {
        BoxAnswer {
            top,
            bottom,
            left,
            right,
            confidence,
        }
    }

    /// The top edge, as a fraction of the image height from the top.
    #[must_use]
    pub fn top(&self) -> Fraction {
        self.top
    }

    /// The bottom edge, as a fraction of the image height from the top.
    #[must_use]
    pub fn bottom(&self) -> Fraction {
        self.bottom
    }

    /// The left edge, as a fraction of the image width from the left.
    #[must_use]
    pub fn left(&self) -> Fraction {
        self.left
    }

    /// The right edge, as a fraction of the image width from the left.
    #[must_use]
    pub fn right(&self) -> Fraction {
        self.right
    }

    /// The confidence, when given.
    #[must_use]
    pub fn confidence(&self) -> BoxConfidence {
        self.confidence
    }
}

/// One typed answer; its type matches its question's type.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// The probability of yes.
    Noul(Probability),
    /// The chosen option.
    Choice(ChoiceAnswer),
    /// The expected score.
    Score(ScoreAnswer),
    /// The located box.
    Box(BoxAnswer),
}

/// Exactly one answer per question asked, under the question's name.
#[derive(Clone, Debug, PartialEq)]
pub struct Answers {
    answers: Vec<(QuestionName, Answer)>,
}

impl Answers {
    /// Answers read from a response, one per question asked, in the questions' order.
    pub(crate) fn new(answers: Vec<(QuestionName, Answer)>) -> Answers {
        Answers { answers }
    }

    /// The answer to the named question; none only for a name that was not asked.
    #[must_use]
    pub fn get(&self, name: &QuestionName) -> Option<&Answer> {
        self.answers
            .iter()
            .find(|(asked, _)| asked == name)
            .map(|(_, answer)| answer)
    }

    /// Every answer with its question's name.
    pub fn iter(&self) -> std::slice::Iter<'_, (QuestionName, Answer)> {
        self.answers.iter()
    }
}

/// The tokens jev counted for a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    input_tokens: Tokens,
    output_tokens: Tokens,
}

impl Usage {
    /// Usage read from a response.
    pub(crate) fn new(input_tokens: Tokens, output_tokens: Tokens) -> Usage {
        Usage {
            input_tokens,
            output_tokens,
        }
    }

    /// The billable input tokens jev charged.
    #[must_use]
    pub fn input_tokens(&self) -> Tokens {
        self.input_tokens
    }

    #[must_use]
    pub fn output_tokens(&self) -> Tokens {
        self.output_tokens
    }
}

/// jev's answer to one request.
#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    model: Model,
    answers: Answers,
    usage: Usage,
}

impl Response {
    /// A response read from the wire.
    pub(crate) fn new(model: Model, answers: Answers, usage: Usage) -> Response {
        Response {
            model,
            answers,
            usage,
        }
    }

    /// The versioned model that answered.
    #[must_use]
    pub fn model(&self) -> &Model {
        &self.model
    }

    #[must_use]
    pub fn answers(&self) -> &Answers {
        &self.answers
    }

    #[must_use]
    pub fn usage(&self) -> Usage {
        self.usage
    }
}
