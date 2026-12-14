"""What every angle declares."""

import abc
import typing as t

import jev_lint.rule_sets
import jev_lint.rules
import jev_lint.scan_context
import jev_lint.state


class Angle(abc.ABC):
    """What of a change a rule set judges."""

    name: t.ClassVar[jev_lint.rules.Angle]

    def __init__(self, context: jev_lint.scan_context.ScanContext) -> None:
        self.context = context

    @property
    def rule_sets(self) -> tuple[jev_lint.rule_sets.RuleSet, ...]:
        """The context's rule sets with a `when` entry of this angle, each
        with only those entries."""
        return tuple(
            s
            for s in (s.of(self.name) for s in self.context.rule_sets)
            if s.conditions
        )

    @abc.abstractmethod
    async def state_questions(self) -> list[jev_lint.state.StateQuestions]:
        """Each state of the change this angle holds that a rule set selects,
        with the questions of every set that does."""
