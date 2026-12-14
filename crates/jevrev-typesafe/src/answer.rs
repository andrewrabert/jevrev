use crate::caller::{
    Confidence, ExpectedScore, Fraction, Level, Model, OptionName, Probability, QuestionName,
    Tokens,
};

#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceAnswer {
    choice: OptionName,
    confidence: Confidence,
    probabilities: Vec<(OptionName, Probability)>,
}

impl ChoiceAnswer {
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

    #[must_use]
    pub fn choice(&self) -> &OptionName {
        &self.choice
    }

    #[must_use]
    pub fn confidence(&self) -> Confidence {
        self.confidence
    }

    #[must_use]
    pub fn probabilities(&self) -> &[(OptionName, Probability)] {
        &self.probabilities
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScoreAnswer {
    score: ExpectedScore,
    confidence: Confidence,
    probabilities: Vec<(Level, Probability)>,
}

impl ScoreAnswer {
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

    #[must_use]
    pub fn score(&self) -> ExpectedScore {
        self.score
    }

    #[must_use]
    pub fn confidence(&self) -> Confidence {
        self.confidence
    }

    #[must_use]
    pub fn probabilities(&self) -> &[(Level, Probability)] {
        &self.probabilities
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BoxConfidence {
    Given(Confidence),
    NotGiven,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoxAnswer {
    top: Fraction,
    bottom: Fraction,
    left: Fraction,
    right: Fraction,
    confidence: BoxConfidence,
}

impl BoxAnswer {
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

    #[must_use]
    pub fn top(&self) -> Fraction {
        self.top
    }

    #[must_use]
    pub fn bottom(&self) -> Fraction {
        self.bottom
    }

    #[must_use]
    pub fn left(&self) -> Fraction {
        self.left
    }

    #[must_use]
    pub fn right(&self) -> Fraction {
        self.right
    }

    #[must_use]
    pub fn confidence(&self) -> BoxConfidence {
        self.confidence
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Noul(Probability),
    Choice(ChoiceAnswer),
    Score(ScoreAnswer),
    Box(BoxAnswer),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Answers {
    answers: Vec<(QuestionName, Answer)>,
}

impl Answers {
    pub(crate) fn new(answers: Vec<(QuestionName, Answer)>) -> Answers {
        Answers { answers }
    }

    #[must_use]
    pub fn get(&self, name: &QuestionName) -> Option<&Answer> {
        self.answers
            .iter()
            .find(|(asked, _)| asked == name)
            .map(|(_, answer)| answer)
    }

    pub fn iter(&self) -> std::slice::Iter<'_, (QuestionName, Answer)> {
        self.answers.iter()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    input_tokens: Tokens,
    output_tokens: Tokens,
}

impl Usage {
    pub(crate) fn new(input_tokens: Tokens, output_tokens: Tokens) -> Usage {
        Usage {
            input_tokens,
            output_tokens,
        }
    }

    #[must_use]
    pub fn input_tokens(&self) -> Tokens {
        self.input_tokens
    }

    #[must_use]
    pub fn output_tokens(&self) -> Tokens {
        self.output_tokens
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    model: Model,
    answers: Answers,
    usage: Usage,
}

impl Response {
    pub(crate) fn new(model: Model, answers: Answers, usage: Usage) -> Response {
        Response {
            model,
            answers,
            usage,
        }
    }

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
