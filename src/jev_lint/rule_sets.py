"""The rule set files under the rules directories, each with the `when`
entries that select what it reviews and the questions jev is asked for it."""

import dataclasses
import functools
import pathlib
import typing as t
from collections import abc

import pathspec
import pathspec.patterns.gitignore.spec
import pydantic
import pydantic.dataclasses
import yaml

import jev_lint.files
import jev_lint.jev
import jev_lint.rules


class UserError(Exception):
    pass


@functools.cache
def _read_set(path: pathlib.Path) -> jev_lint.rules.RuleSet:
    try:
        return jev_lint.rules.RuleSet.model_validate(
            yaml.safe_load(path.read_text(encoding='utf-8'))
        )
    except (OSError, yaml.YAMLError, pydantic.ValidationError) as e:
        raise UserError(f'rule set {path}: {e}') from e


@dataclasses.dataclass(frozen=True)
class Condition:
    """One `when` entry; an empty field matches everything."""

    angles: frozenset[jev_lint.rules.Angle]
    languages: frozenset[jev_lint.rules.Language]
    patterns: pathspec.GitIgnoreSpec | None
    # Each matches at least one path of the source.
    exists: tuple[pathspec.patterns.gitignore.spec.GitIgnoreSpecPattern, ...]

    def holds_among(
        self, paths: abc.Collection[jev_lint.files.SourcePath]
    ) -> bool:
        return all(
            next(pathspec.GitIgnoreSpec([pattern]).match_files(paths), None)
            is not None
            for pattern in self.exists
        )

    def names(self, languages: abc.Iterable[jev_lint.rules.Language]) -> bool:
        """Whether the entry names one of languages, or names none."""
        return not self.languages or not self.languages.isdisjoint(languages)

    def matches(self, path: jev_lint.files.SourcePath) -> bool:
        """Whether the entry's patterns match path, or it has none."""
        return self.patterns is None or self.patterns.match_file(path)


@dataclasses.dataclass(frozen=True)
class RuleSet:
    path: pathlib.Path
    # The set reviews what any of these matches.
    conditions: tuple[Condition, ...]
    parsed: jev_lint.rules.RuleSet

    def of(self, angle: jev_lint.rules.Angle) -> RuleSet:
        """The set with only its conditions of angle."""
        return RuleSet(
            path=self.path,
            conditions=tuple(c for c in self.conditions if angle in c.angles),
            parsed=self.parsed,
        )

    def among(
        self, paths: abc.Collection[jev_lint.files.SourcePath]
    ) -> RuleSet:
        """The set as it applies to a source of `paths`: only the conditions
        whose paths exist among them."""
        return RuleSet(
            path=self.path,
            conditions=tuple(
                c for c in self.conditions if c.holds_among(paths)
            ),
            parsed=self.parsed,
        )

    @classmethod
    def load(
        cls,
        rules: abc.Iterable[pathlib.Path],
        paths: abc.Collection[jev_lint.files.SourcePath],
    ) -> tuple[RuleSet, ...]:
        """The rule sets under the directories of rules that can apply to a
        source of `paths`, each with only its conditions that do. A set found
        under two directories is loaded once."""
        sets = {
            found.path: found
            for directory in rules
            for found in _rule_sets(directory.resolve())
        }.values()
        return tuple(s for s in (s.among(paths) for s in sets) if s.conditions)


@functools.cache
def _rule_sets(rules: pathlib.Path) -> tuple[RuleSet, ...]:
    """Every rule set under `rules` with a `when` and a rule, sorted by path;
    a set of no rules has no question to ask."""
    if not rules.is_dir():
        raise UserError(f'rule sets directory {rules} is not a directory')
    found: list[RuleSet] = []
    for path in sorted(rules.rglob('*.yaml')):
        parsed = _read_set(path)
        if parsed.when is None or not parsed.rules:
            continue
        found.append(
            RuleSet(
                path=path,
                conditions=tuple(
                    Condition(
                        angles=frozenset(when.angle),
                        languages=frozenset(when.language),
                        patterns=pathspec.GitIgnoreSpec(when.matches)
                        if when.matches
                        else None,
                        exists=when.exists,
                    )
                    for when in parsed.when
                ),
                parsed=parsed,
            )
        )
    return tuple(found)


@pydantic.dataclasses.dataclass(frozen=True)
class Question:
    """A rule of a rule set, as jev is asked it about a state: true when the
    state is what the rule flags."""

    rule_set: pydantic.InstanceOf[RuleSet]
    # The rule's position in its rule set, from 0.
    index: pydantic.NonNegativeInt
    # What jev is told to judge of the state, by the angle that asks.
    task: t.Annotated[str, pydantic.StringConstraints(pattern=r'\S')]

    @property
    def rule(self) -> jev_lint.rules.Rule:
        return self.rule_set.parsed.rules[self.index]

    @property
    def error_threshold(self) -> jev_lint.rules.Threshold:
        """An answer at or above this is a finding."""
        return self.rule_set.parsed.error_threshold

    def query(self) -> jev_lint.jev.Query:
        """The query jev is asked: true when the state is what the rule
        flags."""
        rule = self.rule
        return jev_lint.jev.Query(
            instructions=jev_lint.jev.Instructions(
                task=self.task, flags=rule.flags
            ),
            criteria=jev_lint.jev.Criteria(
                true=' '.join(rule.bad), false=' '.join(rule.good)
            )
            if rule.good or rule.bad
            else None,
        )

    @classmethod
    def of_rule_sets(
        cls, sets: abc.Iterable[RuleSet], task: str
    ) -> tuple[Question, ...]:
        """A question of task for each rule of sets, in their order; a rule
        two sets both ask, word for word, is asked once, from the first."""
        asked: dict[str, Question] = {}
        for rule_set in sets:
            for index, rule in enumerate(rule_set.parsed.rules):
                if rule.flags not in asked:
                    asked[rule.flags] = cls(
                        rule_set=rule_set, index=index, task=task
                    )
        return tuple(asked.values())
