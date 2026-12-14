"""The contents of a rule set file, as typed models."""

import enum
import typing as t

import pathspec.patterns.gitignore.spec
import pydantic

type _GitIgnorePattern = t.Annotated[
    pathspec.patterns.gitignore.spec.GitIgnoreSpecPattern,
    pydantic.PlainValidator(
        pathspec.patterns.gitignore.spec.GitIgnoreSpecPattern,
        json_schema_input_type=str,
    ),
    pydantic.PlainSerializer(lambda pattern: pattern.pattern, return_type=str),
]


class Language(enum.StrEnum):
    """What a file is written in."""

    RUST = 'rust'
    PYTHON = 'python'
    SH = 'sh'
    JUST = 'just'
    MARKDOWN = 'markdown'


class Angle(enum.StrEnum):
    """What of a change a rule set judges."""

    # The code: each changed file whole, its hunks, and the ranges its
    # languages yield that the change touches.
    CONTENT = 'content'
    # The API objects the change adds or modifies, one surface per language.
    SURFACE = 'surface'


class When(pydantic.BaseModel):
    """An entry that selects what the set reviews. It matches when every key
    it gives matches, and a key it leaves out matches everything."""

    model_config = pydantic.ConfigDict(
        extra='forbid', frozen=True, use_attribute_docstrings=True
    )

    angle: t.Annotated[tuple[Angle, ...], pydantic.Field(min_length=1)] = (
        Angle.CONTENT,
    )
    """The angles whose states the entry selects."""
    language: tuple[Language, ...] = ()
    """The languages of the files, or of the surfaces, the entry matches."""
    matches: tuple[_GitIgnorePattern, ...] = ()
    """Gitignore patterns. The entry matches a file when one of them matches
    the file's path from the top of the repository."""
    exists: tuple[_GitIgnorePattern, ...] = ()
    """Gitignore patterns that must each match a path of the repository at
    the change's destination commit."""


class Rule(pydantic.BaseModel):
    """What a rule set flags, with examples."""

    model_config = pydantic.ConfigDict(
        extra='forbid', frozen=True, use_attribute_docstrings=True
    )

    flags: str
    """What the rule flags."""
    good: tuple[str, ...] = ()
    """Examples of code that follows the rule."""
    bad: tuple[str, ...] = ()
    """Examples of code that breaks the rule."""


type Threshold = t.Annotated[float, pydantic.Field(ge=0.0, le=1.0)]


class RuleSet(pydantic.BaseModel):
    """A YAML file of rules under a rules directory."""

    model_config = pydantic.ConfigDict(
        extra='forbid', frozen=True, use_attribute_docstrings=True
    )

    description: str | None = None
    """What the set covers."""
    when: tuple[When, ...] | None = None
    """The entries that select what the set reviews. The set reviews what any
    entry matches, and without entries it reviews nothing."""
    error_threshold: Threshold
    """The probability at or above which an answer is a finding."""
    rules: tuple[Rule, ...]
    """The rules. A rule's id is the set's file name and the rule's position
    in the set, counted from 1, such as `text.yaml#1`."""
