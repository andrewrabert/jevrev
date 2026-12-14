"""Scan a change with jev: every angle's states of the scan's context, each
asked every question a rule set that selects it asks."""

import builtins
import dataclasses
import json
import logging
import typing as t
from collections import abc

import pydantic

import jev_lint.angles
import jev_lint.files
import jev_lint.jev
import jev_lint.rule_sets
import jev_lint.rules
import jev_lint.scan_context
import jev_lint.state

_logger = logging.getLogger(__name__)

# How likely jev judges the rule broken, rounded to 2 places.
type Probability = t.Annotated[float, pydantic.Field(ge=0.0, le=1.0)]


class Finding(pydantic.BaseModel):
    """jev's finding, with probability, that state is what question's rule
    flags."""

    state: jev_lint.state.State
    question: jev_lint.rule_sets.Question
    probability: Probability

    @property
    def file(self) -> jev_lint.files.SourcePath | None:
        """The state's file; None on a surface, which is of no one file."""
        if isinstance(self.state, jev_lint.state.FileLinesState):
            return self.state.file
        return None

    @property
    def lines(self) -> jev_lint.files.LineRange | None:
        """The state's lines; None on a surface."""
        if isinstance(self.state, jev_lint.state.FileLinesState):
            return self.state.lines
        return None

    def json_line(self) -> str:
        """The finding as a line of JSON, its lines as start and end, each
        null with its file on a surface, keys sorted."""
        lines = self.lines
        question = self.question
        rule = question.rule
        return json.dumps(
            {
                'bad': ' '.join(rule.bad),
                'end': None if lines is None else lines.last,
                'file': self.file,
                'flags': rule.flags,
                'good': ' '.join(rule.good),
                'probability': self.probability,
                'rule': f'{question.rule_set.path.name}#{question.index + 1}',
                'start': None if lines is None else lines.first,
                'state': self.state.kind,
            },
            ensure_ascii=False,
            sort_keys=True,
        )


class AskFailed(Exception):
    """Asking jev about a state failed."""

    def __init__(self, state: jev_lint.state.State, stderr: str) -> None:
        super().__init__(state, stderr)
        self.state = state
        self.stderr = stderr

    def __str__(self) -> str:
        return f'{self.state.where()} {self.state.kind}: {self.stderr.strip()}'


@dataclasses.dataclass(frozen=True)
class Scan:
    """The states of a scan, each with every question jev is asked about
    it."""

    # The context lines around each change of a diff a scan reviews.
    DIFF_CONTEXT: t.ClassVar[int] = 20

    state_questions: list[jev_lint.state.StateQuestions]

    @classmethod
    async def collect(
        cls,
        context: jev_lint.scan_context.ScanContext,
        angles: abc.Collection[jev_lint.rules.Angle] = tuple(
            jev_lint.rules.Angle
        ),
    ) -> Scan:
        """The scan of the states of context of each of angles, every angle
        when none is given."""
        found: list[jev_lint.state.StateQuestions] = []
        for name, angle in jev_lint.angles.ANGLES.items():
            if name in angles:
                found += await angle(context).state_questions()
        return cls(state_questions=found)

    def _asks(self) -> dict[jev_lint.jev.Ask, list[tuple[int, int]]]:
        """Each ask of the scan, to the positions of the states and of their
        questions it asks: two of the same are asked once."""
        asked: dict[jev_lint.jev.Ask, list[tuple[int, int]]] = {}
        for i, sq in enumerate(self.state_questions):
            for j, question in enumerate(sq.questions):
                ask = jev_lint.jev.Ask(state=sq.state, query=question.query())
                asked.setdefault(ask, []).append((i, j))
        return asked

    def _skip(
        self, positions: abc.Iterable[tuple[int, int]], error: Exception
    ) -> None:
        """Warn that the questions at positions are skipped, for error."""
        for i, j in positions:
            sq = self.state_questions[i]
            question = sq.questions[j]
            _logger.warning(
                '%s#%d: %s %s: skipped: %s',
                question.rule_set.path.name,
                question.index + 1,
                sq.state.where(),
                sq.state.kind,
                error,
            )

    def _findings(
        self, answers: abc.Mapping[tuple[int, int], float]
    ) -> list[Finding]:
        """The findings of answers, each by the positions of its state and of
        its question, in that order, so the output does not change with the
        order of jev's responses."""
        return [
            Finding(
                state=sq.state,
                question=question,
                probability=round(answers[i, j], 2),
            )
            for i, sq in enumerate(self.state_questions)
            for j, question in enumerate(sq.questions)
            if (i, j) in answers and answers[i, j] >= question.error_threshold
        ]

    async def review(self, client: jev_lint.jev.Client) -> ScanResult:
        """What jev, asked through client, reports on the scan's states, all
        asked together. A question too large to ask about its state is
        skipped with a warning; the states whose asking failed raise together
        as an ExceptionGroup of AskFailed, once every state is asked."""
        asked = self._asks()
        # Each answer, by the positions of its state and of its question.
        answers: dict[tuple[int, int], float] = {}
        # Each failed state, by its position.
        failed: dict[int, AskFailed] = {}
        async for result in client.ask(asked.keys()):
            positions = [p for ask in result.asks for p in asked[ask]]
            try:
                probabilities = result.result()
            except jev_lint.jev.TooLarge as e:
                self._skip(positions, e)
                continue
            except jev_lint.jev.RequestFailed as e:
                failed = {
                    i: AskFailed(self.state_questions[i].state, str(e))
                    for i, _ in positions
                } | failed
                continue
            for ask, probability in probabilities.items():
                for position in asked[ask]:
                    answers[position] = probability
        if failed:
            # Through builtins, as SonarQube's python:S5953 does not know
            # ExceptionGroup.
            raise builtins.ExceptionGroup(
                f'asking jev about {len(failed)} states failed',
                [e for _, e in sorted(failed.items(), key=lambda f: f[0])],
            )
        return ScanResult(
            scan=self,
            findings=_without_file_repeats(self._findings(answers)),
            reviewed=len({position[0] for position in answers}),
        )


@dataclasses.dataclass(frozen=True)
class ScanResult:
    """What jev reported on a scan: its findings, and the number of its
    states jev answered at least one question about."""

    scan: Scan
    findings: list[Finding]
    reviewed: int

    def summary(self) -> str:
        """The scan's summary."""
        return (
            f'{self.reviewed} states reviewed, {len(self.findings)} findings'
        )


def _without_file_repeats(found: abc.Collection[Finding]) -> list[Finding]:
    """`found` without each finding on a whole file or change whose rule also
    fired on a hunk or range of the same file, as that finding names the
    lines."""
    on_lines = {
        (finding.file, finding.question.rule.flags)
        for finding in found
        if finding.state.kind in jev_lint.state.LINE_KINDS
    }
    return [
        finding
        for finding in found
        if finding.state.kind in jev_lint.state.LINE_KINDS
        or (finding.file, finding.question.rule.flags) not in on_lines
    ]
