"""The files of one version of a source, and the line ranges of a file."""

import typing as t
from collections import abc

import pydantic

# A file's path from the top of its source, "/"-separated.
type SourcePath = t.Annotated[str, pydantic.StringConstraints(min_length=1)]

type LineNumber = t.Annotated[int, pydantic.Field(ge=1)]


class LineRange(pydantic.BaseModel, abc.Set[int]):
    """Lines first to last of a file, both included: the set of their
    numbers."""

    model_config = pydantic.ConfigDict(frozen=True)

    first: LineNumber
    last: LineNumber

    @pydantic.model_validator(mode='after')
    def _ordered(self) -> LineRange:
        if self.last < self.first:
            raise ValueError(f'line {self.last} is before line {self.first}')
        return self

    def __len__(self) -> int:
        return self.last - self.first + 1

    def __contains__(self, line: object) -> bool:
        return isinstance(line, int) and self.first <= line <= self.last

    # pydantic.BaseModel iterates (field, value) pairs; a LineRange iterates
    # its line numbers.
    def __iter__(self) -> abc.Iterator[int]:  # pyrefly: ignore[bad-override]
        return iter(range(self.first, self.last + 1))

    @classmethod
    def _from_iterable[T](cls, lines: abc.Iterable[T], /) -> frozenset[T]:
        # A set operation's result need not be one range.
        return frozenset(lines)

    @t.overload
    def __and__(self, other: LineRange) -> LineRange | None: ...

    @t.overload
    def __and__(self, other: abc.Set[object]) -> abc.Set[int]: ...

    def __and__(
        self, other: abc.Set[object]
    ) -> LineRange | abc.Set[int] | None:
        """The intersection: with another range, the range both hold, None when
        they share none; with any other set, the line numbers both hold."""
        if not isinstance(other, LineRange):
            return super().__and__(other)
        first, last = max(self.first, other.first), min(self.last, other.last)
        if last < first:
            return None
        return LineRange(first=first, last=last)


class Files(t.Protocol):
    """The files of one version of a source, by path relative to the source."""

    # Every file path, "/"-separated.
    async def paths(self) -> list[SourcePath]: ...

    async def read(self, path: SourcePath) -> bytes: ...
