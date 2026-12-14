"""The content angle: the code of each file the change touches. Each file a
rule set selects is reviewed whole, each of its hunks and all of them together,
and, for each of its languages that parses it, each range of the file that
language yields that the change touches."""

import dataclasses
import logging
from collections import abc

import jev_lint.files
import jev_lint.git
import jev_lint.languages
import jev_lint.rule_sets
import jev_lint.rules
import jev_lint.state
from jev_lint.angles import base

type Language = type[jev_lint.languages.Language]

_logger = logging.getLogger(__name__)

# What a query tells jev to judge: the lines of a file as they are, or a diff
# of a change to the file.
_TEXT_TASK = (
    'The first line names a file and the numbers of the lines after it; '
    'judge those lines.'
)
_DIFF_TASK = (
    'Judge only the lines that begin with "+" in this diff; '
    'other lines are context.'
)
_TASKS: dict[jev_lint.state.StateKind, str] = {
    jev_lint.state.StateKind.FILE: _TEXT_TASK,
    jev_lint.state.StateKind.LANGUAGE: _TEXT_TASK,
    jev_lint.state.StateKind.HUNK: _DIFF_TASK,
    jev_lint.state.StateKind.HUNKS: _DIFF_TASK,
}


@dataclasses.dataclass(frozen=True)
class TouchedFile:
    """A text file the change touches, with the languages it is in."""

    change: jev_lint.git.GitChangedFile
    text: str
    languages: abc.Set[Language]

    @classmethod
    def of(
        cls,
        change: jev_lint.git.GitChangedFile,
        source: bytes,
        languages: abc.Set[Language],
    ) -> TouchedFile | None:
        """The file change touches, of source; None, logged at debug, when
        source is not UTF-8."""
        try:
            text = source.decode()
        except UnicodeDecodeError as e:
            _logger.debug('skipping %s: not UTF-8 text: %s', change.path, e)
            return None
        return cls(change=change, text=text, languages=languages)

    def states(self) -> list[jev_lint.state.State]:
        """Every state of the file: the whole file, its change's hunks, and
        the ranges of each of its languages that the change touches."""
        return [
            jev_lint.state.FileState(
                file=self.change.path,
                lines=jev_lint.files.LineRange(
                    first=1, last=max(len(self.text.splitlines()), 1)
                ),
                text=self.text,
            ),
            *self._hunk_states(),
            *(
                state
                for language in sorted(
                    self.languages, key=lambda language: language.name
                )
                for state in self._language_states(language)
            ),
        ]

    def _hunk_states(self) -> list[jev_lint.state.State]:
        """A state of each hunk of the change, and one of all of them
        together."""
        states: list[jev_lint.state.HunkState] = []
        for hunk in self.change.hunks:
            header, lines = hunk.render()
            states.append(
                jev_lint.state.HunkState(
                    file=self.change.path,
                    # A hunk with no lines in the dst file leaves it empty:
                    # line 1.
                    lines=hunk.dst_range
                    or jev_lint.files.LineRange(first=1, last=1),
                    hunk=jev_lint.state.DiffHunk(header=header, lines=lines),
                )
            )
        if not states:
            return []
        return [
            *states,
            jev_lint.state.HunksState(
                file=self.change.path,
                lines=jev_lint.files.LineRange(
                    first=states[0].lines.first, last=states[-1].lines.last
                ),
                hunks=[state.hunk for state in states],
            ),
        ]

    def _language_states(
        self, language: Language
    ) -> list[jev_lint.state.LanguageState]:
        """The states of language's ranges of the file that the change
        touches, before its test code. None when the file is not valid in
        language."""
        try:
            ranges: abc.Sequence[jev_lint.files.LineRange] = language.ranges(
                self.text
            )
        except jev_lint.languages.ParseError:
            _logger.info(
                '%s: does not parse as %s, so it has no %s states',
                self.change.path,
                language.name,
                language.name,
            )
            return []
        lines = self.text.splitlines()
        cutoff = language.test_cutoff(lines)
        states: list[jev_lint.state.LanguageState] = []
        for r in self._touched_ranges(language, ranges):
            if r.first >= cutoff:
                continue
            end = min(r.last, cutoff - 1)
            part = lines[r.first - 1 : end]
            # Blank lines between definitions hold nothing to judge.
            if not any(line.strip() for line in part):
                continue
            states.append(
                jev_lint.state.LanguageState(
                    file=self.change.path,
                    lines=jev_lint.files.LineRange(first=r.first, last=end),
                    text='\n'.join(part),
                )
            )
        return states

    def _touched_ranges(
        self,
        language: Language,
        git_dst_ranges: abc.Sequence[jev_lint.files.LineRange],
    ) -> abc.Sequence[jev_lint.files.LineRange]:
        """The ranges of git_dst_ranges, language's ranges of the file, that
        the change touches: each holding an added line, or a line kept from a
        range of the src file that lost a line. Every range when the src file
        is not valid in language."""
        change = self.change
        try:
            git_src_ranges = language.ranges(change.src_text)
        except jev_lint.languages.ParseError:
            _logger.info(
                '%s: the src file does not parse as %s, so every range counts '
                'as touched',
                change.path,
                language.name,
            )
            return git_dst_ranges
        touched = {
            line.number
            for hunk in change.hunks
            for line in hunk.lines
            if isinstance(line, jev_lint.git.GitAddedLine)
        }
        for src_range in git_src_ranges:
            # A range that lost a line: its lines the change kept count as
            # touched.
            if any(line not in change.kept_lines for line in src_range):
                touched |= change.kept_lines.dst_lines(src_range)
        return [r for r in git_dst_ranges if not touched.isdisjoint(r)]


class Content(base.Angle):
    name = jev_lint.rules.Angle.CONTENT

    async def state_questions(self) -> list[jev_lint.state.StateQuestions]:
        sets = self.rule_sets
        if not sets:
            return []
        found: list[jev_lint.state.StateQuestions] = []
        for change in self.context.diff.files:
            # A submodule's diff names its directory, which is no file.
            if change.path not in self.context.scope:
                continue
            source = await self.context.dst.read(change.path)
            languages = jev_lint.languages.detect(change.path, source)
            names = {language.name for language in languages}
            selecting = [
                s
                for s in sets
                if any(
                    c.names(names) and c.matches(change.path)
                    for c in s.conditions
                )
            ]
            if not selecting:
                continue
            touched = TouchedFile.of(change, source, languages)
            if touched is None:
                continue
            found += [
                jev_lint.state.StateQuestions(
                    state=state,
                    questions=jev_lint.rule_sets.Question.of_rule_sets(
                        selecting, _TASKS[state.kind]
                    ),
                )
                for state in touched.states()
            ]
        return found
