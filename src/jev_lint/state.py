"""What jev is asked about: a state, of lines of one file, of a change to one
file, or of a change's surface in one language, with every question asked
about it."""

import enum
import typing as t

import pydantic

import jev_lint.files
import jev_lint.jev
import jev_lint.rule_sets
import jev_lint.rules


class StateKind(enum.StrEnum):
    """What of a change a state holds."""

    # The whole file.
    FILE = 'file'
    # One hunk of a change to the file.
    HUNK = 'hunk'
    # Every hunk of a change to the file.
    HUNKS = 'hunks'
    # One range of the file that a language yields.
    LANGUAGE = 'language'
    # The API objects a change adds or modifies, in one language.
    SURFACE = 'surface'


# The kinds of states that hold a few lines of a file, which a finding on one
# points at; the other kinds hold a whole file or change.
LINE_KINDS = frozenset({StateKind.HUNK, StateKind.LANGUAGE})


class DiffHunk(pydantic.BaseModel):
    header: str
    lines: list[str]


class State(jev_lint.jev.State):
    """What jev is asked about."""

    kind: t.ClassVar[StateKind]

    def where(self) -> str:
        """Where the state is, for a message."""
        raise NotImplementedError


class FileLinesState(State):
    """Lines of one file."""

    file: jev_lint.files.SourcePath
    lines: jev_lint.files.LineRange

    def where(self) -> str:
        return f'{self.file}:{self.lines.first}-{self.lines.last}'


class _Text(FileLinesState):
    """Lines of the file as it is, serialized as they are under a line naming
    the file and their numbers."""

    text: str

    @pydantic.model_serializer
    def _serialize(self) -> str:
        return f'{self.where()}\n{self.text}'


class FileState(_Text):
    kind = StateKind.FILE


class LanguageState(_Text):
    kind = StateKind.LANGUAGE


class _Diff(FileLinesState):
    """Lines of a change to the file, serialized as a diff."""

    # Whether the serialized diff leaves out its `@@` lines.
    headless: t.ClassVar[bool] = False

    def _hunks(self) -> list[DiffHunk]:
        raise NotImplementedError

    @pydantic.model_serializer
    def _serialize(self) -> str:
        return '\n'.join(
            [
                f'diff --git a/{self.file} b/{self.file}',
                f'--- a/{self.file}',
                f'+++ b/{self.file}',
                *(
                    line
                    for hunk in self._hunks()
                    for line in (
                        hunk.lines
                        if self.headless
                        else [hunk.header, *hunk.lines]
                    )
                ),
            ]
        )


class HunkState(_Diff):
    kind = StateKind.HUNK
    headless = True

    hunk: DiffHunk

    def _hunks(self) -> list[DiffHunk]:
        return [self.hunk]


class HunksState(_Diff):
    kind = StateKind.HUNKS

    hunks: t.Annotated[list[DiffHunk], pydantic.Field(min_length=1)]

    def _hunks(self) -> list[DiffHunk]:
        return self.hunks


class SurfaceState(State):
    """The API objects a change adds or modifies in one language, each as its
    language prints it, such as `def pkg.mod.f` for Python, serialized one to
    a line."""

    kind = StateKind.SURFACE

    language: jev_lint.rules.Language
    objects: tuple[str, ...]

    def where(self) -> str:
        return f'{self.language} surface'

    @pydantic.model_serializer
    def _serialize(self) -> str:
        return '\n'.join(self.objects)


class StateQuestions(pydantic.BaseModel):
    """A state and every question jev is asked about it."""

    model_config = pydantic.ConfigDict(frozen=True)

    state: State
    questions: t.Annotated[
        tuple[jev_lint.rule_sets.Question, ...], pydantic.Field(min_length=1)
    ]
