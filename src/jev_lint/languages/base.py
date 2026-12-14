"""What every language declares. Each language is a subclass, never
instantiated."""

import dataclasses
import re
import typing as t
from collections import abc

import tree_sitter

import jev_lint.files
import jev_lint.rules


class ParseError(Exception):
    """The text is not valid in the language."""


@dataclasses.dataclass(frozen=True)
class Unit:
    """Lines first to last of a text, numbered from 0, that a language yields
    as one range."""

    first: int
    last: int


@dataclasses.dataclass(frozen=True)
class MergeableUnit(Unit):
    """A unit that is one range with the mergeable units next to it."""


class Language:
    """A language whose files are one range."""

    # The name a rule set's `when.language` gives the language.
    name: t.ClassVar[jev_lint.rules.Language]
    # File name suffixes, such as `.rs`, that mark a file in the language.
    suffixes: t.ClassVar[tuple[str, ...]] = ()
    # Whole file names, such as `justfile`, that mark a file in the language.
    file_names: t.ClassVar[tuple[str, ...]] = ()
    # A first line that matches one of these marks a script in the language.
    shebangs: t.ClassVar[tuple[re.Pattern[str], ...]] = ()
    # A line marking where test code starts; no range reaches it or past it.
    test_marker: t.ClassVar[str | None] = None
    # Kinds of syntax tree nodes, such as comments, that belong to the unit
    # below them.
    leading_kinds: t.ClassVar[frozenset[str]] = frozenset()

    @classmethod
    def ranges(cls, text: str) -> list[jev_lint.files.LineRange]:
        """The line ranges of text, which cover every line once, in order;
        ParseError when text is not valid in the language."""
        return cls._tile(cls._units(text), text.splitlines())

    @classmethod
    def test_cutoff(cls, lines: abc.Sequence[str]) -> int:
        """The number of the first of lines that is the test marker, past the
        last line when there is none."""
        return next(
            (n for n, line in enumerate(lines, 1) if line == cls.test_marker),
            len(lines) + 1,
        )

    @classmethod
    def _units(cls, text: str) -> abc.Iterable[Unit]:
        """The units of text; ParseError when text is not valid in the
        language. Without units, the whole text is one range."""
        return ()

    @classmethod
    def _leading(cls, node: tree_sitter.Node) -> list[tree_sitter.Node]:
        """The siblings of leading_kinds directly above node, with no blank
        line between, top first."""
        found: list[tree_sitter.Node] = []
        sibling = node.prev_sibling
        while sibling is not None and sibling.type in cls.leading_kinds:
            below = found[0] if found else node
            if below.start_point[0] - sibling.end_point[0] > 1:
                break
            found.insert(0, sibling)
            sibling = sibling.prev_sibling
        return found

    @staticmethod
    def _tile(
        units: abc.Iterable[Unit], lines: list[str]
    ) -> list[jev_lint.files.LineRange]:
        """The ranges of a text of lines: each run of units, adjacent
        mergeable units with at most one blank line between joined, and each
        run of lines between them, so the ranges cover every line once."""
        joined: list[Unit] = []
        for unit in sorted(units, key=lambda u: u.first):
            previous = joined[-1] if joined else None
            if (
                isinstance(previous, MergeableUnit)
                and isinstance(unit, MergeableUnit)
                and unit.first - previous.last <= 2
                and not any(
                    line.strip()
                    for line in lines[previous.last + 1 : unit.first]
                )
            ):
                joined[-1] = MergeableUnit(previous.first, unit.last)
            elif previous is not None and unit.first <= previous.last:
                # Units that share a line are one range, so no line is in
                # two.
                joined[-1] = Unit(
                    previous.first, max(previous.last, unit.last)
                )
            else:
                joined.append(unit)
        ranges: list[jev_lint.files.LineRange] = []
        line = 0
        for unit in joined:
            if unit.first > line:
                ranges.append(
                    jev_lint.files.LineRange(first=line + 1, last=unit.first)
                )
            ranges.append(
                jev_lint.files.LineRange(
                    first=unit.first + 1, last=unit.last + 1
                )
            )
            line = unit.last + 1
        if line < len(lines):
            ranges.append(
                jev_lint.files.LineRange(first=line + 1, last=len(lines))
            )
        return ranges
