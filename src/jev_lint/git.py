"""Git, through pygit2. Each read returns a model of what libgit2 reports, with
paths and line text decoded from git's bytes."""

import asyncio
import enum
import itertools
import logging
import pathlib
import typing as t
from collections import abc

import pydantic
import pygit2
import pygit2.enums

import jev_lint.files

# git diff's defaults: its indent heuristic is on unless diff.indentHeuristic
# turns it off.
_DIFF_OPTIONS = pygit2.enums.DiffOption.INDENT_HEURISTIC

_logger = logging.getLogger(__name__)

type GitCommitId = t.Annotated[
    str, pydantic.StringConstraints(pattern=r'^[0-9a-f]{40}$')
]


class GitError(Exception):
    pass


def _is_utf8(text: str) -> bool:
    """Whether text, decoded with surrogateescape, was valid UTF-8."""
    try:
        text.encode()
    except UnicodeEncodeError:
        return False
    return True


def _utf8_path(path: jev_lint.files.SourcePath) -> bool:
    """Whether path, decoded with surrogateescape, was valid UTF-8; one that
    was not is logged as skipped."""
    if _is_utf8(path):
        return True
    _logger.info(
        'skipping %s: not a UTF-8 path', path.encode(errors='surrogateescape')
    )
    return False


def _decode(raw: bytes) -> str:
    return raw.decode(errors='surrogateescape')


class GitAddedLine(pydantic.BaseModel):
    """A line the change adds, by its number in the dst file."""

    number: t.Annotated[int, pydantic.Field(ge=1)]
    text: str


class GitContextLine(pydantic.BaseModel):
    """A line the change keeps, by its number in the dst file."""

    number: t.Annotated[int, pydantic.Field(ge=1)]
    text: str


class GitRemovedLine(pydantic.BaseModel):
    """A line of the src file that the change removes; it is at the position of
    the hunk's lines it is among."""

    text: str


type _Line = GitAddedLine | GitContextLine | GitRemovedLine


class _Origin(enum.StrEnum):
    """The character libgit2 gives as a diff line's origin, and a diff writes
    before it."""

    ADDED = '+'
    CONTEXT = ' '
    REMOVED = '-'
    # Notes that a side does not end in a newline; not lines of the file.
    NO_NEWLINE_BOTH = '='
    NO_NEWLINE_NEW = '>'
    NO_NEWLINE_OLD = '<'


class GitHunk(pydantic.BaseModel):
    # The lines the hunk spans in the dst file; None when it has none there.
    dst_range: jev_lint.files.LineRange | None
    # The hunk's `@@` line as libgit2 writes it, with the function or section
    # git names.
    header: str
    lines: list[_Line]

    def render(self) -> tuple[str, list[str]]:
        """The hunk as a diff writes it: its @@ header, and each line after its
        origin."""
        lines = []
        for line in self.lines:
            match line:
                case GitAddedLine():
                    lines.append(f'{_Origin.ADDED}{line.text}')
                case GitContextLine():
                    lines.append(f'{_Origin.CONTEXT}{line.text}')
                case GitRemovedLine():
                    lines.append(f'{_Origin.REMOVED}{line.text}')
        return self.header, lines


class GitKeptLines(pydantic.BaseModel, abc.Mapping[int, int]):
    """The lines a change keeps: each line's number in the src file, to its
    number in the dst file."""

    model_config = pydantic.ConfigDict(frozen=True)

    dst_by_src: dict[int, int]

    def __getitem__(self, src_line: int) -> int:
        return self.dst_by_src[src_line]

    # pydantic.BaseModel iterates (field, value) pairs; a GitKeptLines iterates
    # its src lines.
    def __iter__(self) -> abc.Iterator[int]:  # pyrefly: ignore[bad-override]
        return iter(self.dst_by_src)

    def __len__(self) -> int:
        return len(self.dst_by_src)

    def dst_lines(self, src_lines: abc.Set[int]) -> frozenset[int]:
        """The dst numbers of those of src_lines the change keeps."""
        return frozenset(self[n] for n in src_lines & self.keys())

    @classmethod
    def of_patch(
        cls, patch: pygit2.Patch, src_line_count: int
    ) -> GitKeptLines:
        """Each line of the src file of src_line_count lines that patch keeps,
        to its number in the dst file: its context lines, and every line
        between and around its hunks."""
        kept: dict[int, int] = {}
        src_line = dst_line = 1
        for hunk in patch.hunks:
            # A side a hunk has no lines on sits after its start line.
            while src_line < (
                hunk.old_start if hunk.old_lines else hunk.old_start + 1
            ):
                kept[src_line] = dst_line
                src_line += 1
                dst_line += 1
            for line in hunk.lines:
                if line.old_lineno > 0 and line.new_lineno > 0:
                    kept[line.old_lineno] = line.new_lineno
            src_line = hunk.old_start + max(hunk.old_lines, 1)
            dst_line = hunk.new_start + max(hunk.new_lines, 1)
        while src_line <= src_line_count:
            kept[src_line] = dst_line
            src_line += 1
            dst_line += 1
        return cls(dst_by_src=kept)


class GitChangedFile(pydantic.BaseModel):
    """A file the diff adds or modifies, by its path."""

    path: jev_lint.files.SourcePath
    hunks: list[GitHunk]
    # The src file's text, git's bytes decoded with surrogateescape; empty for
    # an added file.
    src_text: str
    kept_lines: GitKeptLines

    @classmethod
    def of_patch(
        cls,
        patch: pygit2.Patch,
        path: jev_lint.files.SourcePath,
        src: bytes | None,
    ) -> GitChangedFile | None:
        """The patch's added or modified text file, as path, its src file of
        src, None when it adds the file; None when it is removed, binary, not
        UTF-8 or a symlink, whose text is only its target's path."""
        delta = patch.delta
        if (
            delta.status == pygit2.enums.DeltaStatus.DELETED
            or delta.is_binary
            or delta.new_file.mode == pygit2.GIT_FILEMODE_LINK
        ):
            return None
        src_text = '' if src is None else _decode(src)
        changed = cls(
            path=path,
            src_text=src_text,
            kept_lines=GitKeptLines.of_patch(
                patch, len(src_text.splitlines())
            ),
            hunks=[
                GitHunk(
                    dst_range=_line_range(hunk.new_start, hunk.new_lines),
                    header=hunk.header.strip(),
                    lines=[
                        parsed
                        for parsed in map(_line, hunk.lines)
                        if parsed is not None
                    ],
                )
                for hunk in patch.hunks
            ],
        )
        if _is_utf8(changed.path) and all(
            _is_utf8(hunk.header) and _is_utf8(line.text)
            for hunk in changed.hunks
            for line in hunk.lines
            if not isinstance(line, GitRemovedLine)
        ):
            return changed
        return None


class GitDiff(pydantic.BaseModel):
    """The text files a diff adds or modifies. Removed and binary files are
    left out, and so is a file whose path or added and context lines are not
    UTF-8: it is not text. Removed lines keep git's bytes, decoded with
    surrogateescape."""

    files: list[GitChangedFile]


def _line(line: pygit2.DiffLine) -> _Line | None:
    """line as a line of the hunk; None for a note that a side does not end in
    a newline."""
    text = _decode(line.raw_content).removesuffix('\n')
    try:
        origin = _Origin(line.origin)
    except ValueError as e:
        raise GitError(f'unknown diff line origin {line.origin!r}') from e
    match origin:
        case _Origin.ADDED:
            return GitAddedLine(number=line.new_lineno, text=text)
        case _Origin.CONTEXT:
            return GitContextLine(number=line.new_lineno, text=text)
        case _Origin.REMOVED:
            return GitRemovedLine(text=text)
        case _:
            return None


def _line_range(start: int, length: int) -> jev_lint.files.LineRange | None:
    """The length lines from start that libgit2 gives a hunk's side; None when
    it has none."""
    if not length:
        return None
    return jev_lint.files.LineRange(first=start, last=start + length - 1)


# File modes of a tree entry that is neither a regular file nor executable.
_NOT_FILES = (pygit2.enums.FileMode.LINK, pygit2.enums.FileMode.COMMIT)


class GitCommitFiles:
    """repository's files at commit, from its top. Symlinks and submodules are
    left out."""

    def __init__(
        self, repository: GitRepository, commit: pygit2.Commit
    ) -> None:
        self.repository = repository
        self.commit = commit

    async def paths(self) -> list[jev_lint.files.SourcePath]:
        def paths() -> list[jev_lint.files.SourcePath]:
            found: list[jev_lint.files.SourcePath] = []
            stack = [('', self.commit.tree)]
            while stack:
                directory, current = stack.pop()
                for entry in current:
                    # Only an object read from a tree has a name, and every
                    # entry is one.
                    if entry.raw_name is None:
                        raise GitError(
                            f'an entry of {directory!r} has no name'
                        )
                    path = directory + _decode(entry.raw_name)
                    if isinstance(entry, pygit2.Tree):
                        stack.append((path + '/', entry))
                    elif (
                        isinstance(entry, pygit2.Blob)
                        and entry.filemode not in _NOT_FILES
                        and _utf8_path(path)
                    ):
                        found.append(path)
            return sorted(found)

        return await _run(paths)

    async def read(self, path: jev_lint.files.SourcePath) -> bytes:
        def read() -> bytes:
            try:
                entry = self.commit.tree[path]
            except KeyError as e:
                raise GitError(f'{path} is not in {self.commit.id}') from e
            if not isinstance(entry, pygit2.Blob):
                raise GitError(f'{path} is not a file in {self.commit.id}')
            return entry.data

        return await _run(read)


class GitWorkingTreeFiles:
    """repository's files as checked out, from its top, committed or not:
    those its index tracks and those untracked it does not ignore, less those
    deleted. Symlinks and submodules are left out."""

    def __init__(self, repository: GitRepository) -> None:
        self.repository = repository

    def _top_directory(self) -> pathlib.Path:
        workdir = self.repository.pygit2_repository.workdir
        if workdir is None:
            raise GitError(f'{self.repository.path} has no working tree')
        return pathlib.Path(workdir)

    async def paths(self) -> list[jev_lint.files.SourcePath]:
        def paths() -> list[jev_lint.files.SourcePath]:
            repository = self.repository.pygit2_repository
            top = self._top_directory()
            status = repository.status()
            found = {
                entry.path
                for entry in repository.index
                if entry.mode not in _NOT_FILES
            } | {
                path
                for path, flags in status.items()
                if flags & pygit2.enums.FileStatus.WT_NEW
            }
            return sorted(
                path
                for path in found
                if not status.get(path, 0) & pygit2.enums.FileStatus.WT_DELETED
                and (top / path).is_file()
                and not (top / path).is_symlink()
                and _utf8_path(path)
            )

        return await _run(paths)

    async def read(self, path: jev_lint.files.SourcePath) -> bytes:
        return await asyncio.to_thread(
            (self._top_directory() / path).read_bytes
        )


class GitRepository:
    """The repository at path, or the one path is in; GitError when there is
    none."""

    def __init__(self, path: pathlib.Path) -> None:
        self.path = path
        found = pygit2.discover_repository(str(path))
        if found is None:
            raise GitError(f'{path} is not in a git repository')
        self.pygit2_repository = pygit2.Repository(found)

    def _commit(self, revision: str) -> pygit2.Commit:
        try:
            return self.pygit2_repository.revparse_single(revision).peel(
                pygit2.Commit
            )
        except (KeyError, ValueError, pygit2.GitError) as e:
            raise GitError(f'{revision!r} is not a commit: {e}') from e

    def diff(self, diff: pygit2.Diff) -> GitDiff:
        files: list[GitChangedFile] = []
        for patch in diff:
            # pygit2 yields None for a delta libgit2 makes no patch for.
            if patch is None:
                continue
            path = _decode(patch.delta.new_file.raw_path)
            # A submodule's src is a commit, which this repository can lack
            # and which is no blob.
            src = (
                None
                if patch.delta.status == pygit2.enums.DeltaStatus.ADDED
                or patch.delta.old_file.mode == pygit2.enums.FileMode.COMMIT
                else self.pygit2_repository[patch.delta.old_file.id]
                .peel(pygit2.Blob)
                .data
            )
            if changed := GitChangedFile.of_patch(patch, path, src):
                files.append(changed)
        return GitDiff(files=files)


async def _run[T](operation: abc.Callable[[], T]) -> T:
    """operation, off the event loop, its libgit2 errors as GitError."""
    try:
        return await asyncio.to_thread(operation)
    except pygit2.GitError as e:
        raise GitError(str(e)) from e


class Git:
    """Git's reads of a repository."""

    async def repository(self, path: pathlib.Path) -> GitRepository:
        """The repository at path, or the one path is in; GitError when there
        is none."""
        return await _run(lambda: GitRepository(path))

    async def commit(
        self, repository: GitRepository, revision: str
    ) -> GitCommitId:
        """The commit revision names in repository; GitError when it names
        none."""
        return await _run(lambda: str(repository._commit(revision).id))

    async def merge_base(
        self, repository: GitRepository, a: GitCommitId, b: GitCommitId
    ) -> GitCommitId:
        """The best common ancestor of commits a and b, as git merge-base
        finds it; GitError when they have none."""

        def merge_base() -> GitCommitId:
            found = repository.pygit2_repository.merge_base(a, b)
            if found is None:
                raise GitError(f'{a} and {b} have no merge base')
            return str(found)

        return await _run(merge_base)

    async def subjects(
        self,
        repository: GitRepository,
        git_src_commit: GitCommitId,
        git_dst_commit: GitCommitId,
    ) -> list[str]:
        """The subject of each commit git_dst_commit has and git_src_commit
        lacks, merges left out, oldest first, as git log --no-merges
        --reverse SRC..DST lists them."""

        def subjects() -> list[str]:
            walker = repository.pygit2_repository.walk(
                repository._commit(git_dst_commit).id,
                pygit2.enums.SortMode.TOPOLOGICAL
                | pygit2.enums.SortMode.REVERSE,
            )
            walker.hide(repository._commit(git_src_commit).id)
            # A subject is the message's lines up to the first blank one,
            # joined by spaces, as git log --format=%s prints it. A line of
            # only whitespace, such as the \r of a CRLF ending, is blank.
            return [
                ' '.join(
                    line.strip()
                    for line in itertools.takewhile(
                        str.strip, commit.message.strip().splitlines()
                    )
                )
                for commit in walker
                if len(commit.parent_ids) < 2
            ]

        return await _run(subjects)

    def working_tree_files(
        self, repository: GitRepository
    ) -> GitWorkingTreeFiles:
        return GitWorkingTreeFiles(repository)

    def commit_files(
        self, repository: GitRepository, commit: GitCommitId
    ) -> GitCommitFiles:
        return GitCommitFiles(repository, repository._commit(commit))

    async def diff(
        self,
        repository: GitRepository,
        git_src_commit: GitCommitId,
        git_dst_commit: GitCommitId,
        context: int,
        inter_hunk_context: int,
    ) -> GitDiff:
        """The diff from git_src_commit to git_dst_commit, with context lines
        around each change, and changes at most inter_hunk_context lines apart
        in one hunk."""

        def diff() -> GitDiff:
            return repository.diff(
                repository.pygit2_repository.diff(
                    repository._commit(git_src_commit),
                    repository._commit(git_dst_commit),
                    flags=_DIFF_OPTIONS,
                    context_lines=context,
                    interhunk_lines=inter_hunk_context,
                )
            )

        return await _run(diff)
