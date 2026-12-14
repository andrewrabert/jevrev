"""The surface angle: the API objects the change adds or modifies, one surface
per language that has one, read from the language's changed files."""

import typing as t
from collections import abc

import jev_lint.files
import jev_lint.languages
import jev_lint.rule_sets
import jev_lint.rules
import jev_lint.state
from jev_lint.angles import base
from jev_lint.angles.surface import python

__all__ = ['Surface', 'api']

# The API objects defined in a file of the scope that the change from src to
# dst adds or modifies, each a line as the language prints it, in the order
# its language reads them.
type _Extractor = abc.Callable[
    [
        jev_lint.files.Files,
        jev_lint.files.Files,
        abc.Collection[jev_lint.files.SourcePath],
    ],
    abc.Awaitable[list[str]],
]

# Every API object in files, each a line as the language prints it, in the
# order its language reads them.
type _ApiObjects = abc.Callable[
    [jev_lint.files.Files, abc.Collection[jev_lint.files.SourcePath]],
    abc.Awaitable[list[str]],
]

# What a query tells jev to judge.
_TASK = (
    'Judge the API objects the change adds or modifies, one to a line, each '
    'as its kind keyword and dotted path.'
)

# Each language that has a surface, and how its surface is read.
_EXTRACTORS: dict[jev_lint.rules.Language, _Extractor] = {
    jev_lint.rules.Language.PYTHON: python.surface
}
_API_OBJECTS: dict[jev_lint.rules.Language, _ApiObjects] = {
    jev_lint.rules.Language.PYTHON: python.api
}


async def api(
    language: jev_lint.rules.Language,
    files: jev_lint.files.Files,
    scope: abc.Collection[jev_lint.files.SourcePath],
) -> list[str]:
    """Every API object of language defined in a file of scope among files,
    each as the language prints it, in the order the language reads them;
    none for a language without a surface. Every file is still read, so
    imports resolve."""
    if language not in _API_OBJECTS:
        return []
    return await _API_OBJECTS[language](files, scope)


class Surface(base.Angle):
    name = jev_lint.rules.Angle.SURFACE

    # The languages that have a surface.
    languages: t.ClassVar[frozenset[jev_lint.rules.Language]] = frozenset(
        _EXTRACTORS
    )

    async def _changed(
        self,
    ) -> dict[jev_lint.rules.Language, list[jev_lint.files.SourcePath]]:
        """The changed files in scope of each language that has a surface."""
        changed: dict[
            jev_lint.rules.Language, list[jev_lint.files.SourcePath]
        ] = {}
        for change in self.context.diff.files:
            if change.path not in self.context.scope:
                continue
            source = await self.context.dst.read(change.path)
            for language in jev_lint.languages.detect(change.path, source):
                if language.name in _EXTRACTORS:
                    changed.setdefault(language.name, []).append(change.path)
        return changed

    async def objects(self, language: jev_lint.rules.Language) -> list[str]:
        """The API objects in scope the change adds or modifies in language,
        each as the language prints it, in the order the language reads
        them; none for a language without a surface."""
        if language not in await self._changed():
            return []
        return await _EXTRACTORS[language](
            self.context.src, self.context.dst, self.context.scope
        )

    async def state_questions(self) -> list[jev_lint.state.StateQuestions]:
        sets = self.rule_sets
        if not sets:
            return []
        changed = await self._changed()
        found: list[jev_lint.state.StateQuestions] = []
        for language in sorted(changed):
            paths = changed[language]
            # A set selects the surface when an entry names the language, or
            # none, and matches one of its changed files, or has no patterns.
            selecting = [
                s
                for s in sets
                if any(
                    c.names([language]) and any(map(c.matches, paths))
                    for c in s.conditions
                )
            ]
            if not selecting:
                continue
            objects = await _EXTRACTORS[language](
                self.context.src, self.context.dst, self.context.scope
            )
            if not objects:
                continue
            found.append(
                jev_lint.state.StateQuestions(
                    state=jev_lint.state.SurfaceState(
                        language=language, objects=tuple(objects)
                    ),
                    questions=jev_lint.rule_sets.Question.of_rule_sets(
                        selecting, _TASK
                    ),
                )
            )
        return found
