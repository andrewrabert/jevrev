import functools
import pathlib
import tempfile
from unittest import mock

import httpx2
import pydantic
import pygit2
import typesafe_sdk

from jev_lint import git, jev

SYSTEM_ONE_PATH = '/v1/systemone'

PYTHON_RULES = """\
description: Python rules.
error_threshold: 0.5
when:
  - language: [python]
rules:
  - flags: calls to print
    good: [log.info(x)]
    bad: [print(x)]
  - flags: bare except clauses
"""


def jev_response(answers: dict[str, object]) -> dict[str, object]:
    """A System One response body answering each question with a noul of its
    probability, or with the answer object given."""
    return {
        'model': 'jev-latest',
        'usage': {'input_tokens': 1, 'output_tokens': 1},
        'answers': {
            name: answer
            if isinstance(answer, dict)
            else {'type': 'noul', 'noul': answer}
            for name, answer in answers.items()
        },
    }


class TextState(jev.State):
    """A state that jev is given as its text."""

    text: str

    @pydantic.model_serializer
    def _serialize(self) -> str:
        return self.text


class SentCriteria(pydantic.BaseModel):
    true: str
    false: str


class SentQuestion(pydantic.BaseModel):
    criteria: SentCriteria | None = None


class SentRequest(pydantic.BaseModel):
    """A System One request body, as the transport received it."""

    model: str
    state: object
    questions: dict[str, SentQuestion]


class TempDirMixin:
    def make_dir(self) -> pathlib.Path:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)  # type: ignore[attr-defined]
        return pathlib.Path(directory.name).resolve()

    def write(
        self, root: pathlib.Path, files: dict[str, str | bytes]
    ) -> pathlib.Path:
        for name, content in files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            if isinstance(content, bytes):
                path.write_bytes(content)
            else:
                path.write_text(content)
        return root

    def rules_dir(self, sets: dict[str, str] | None = None) -> pathlib.Path:
        return self.write(
            self.make_dir(), sets or {'python.yaml': PYTHON_RULES}
        )


class _Stub(pydantic.BaseModel):
    """A System One answer to the requests whose body holds contains, or to
    every request when it is None; of those that match a request, the one of
    lowest priority answers it. With times, it answers only that many."""

    status: int
    body: object
    headers: dict[str, str]
    contains: str | None
    priority: int
    times: int | None


class JevMixin(TempDirMixin):
    """For a test case whose jev requests go to a mock transport, which starts
    each test with no stubs and no requests."""

    def setUp(self) -> None:
        super().setUp()  # type: ignore[misc]
        self.stubs: list[_Stub] = []
        self.sent: list[httpx2.Request] = []
        self.enterContext(  # type: ignore[attr-defined]
            mock.patch.object(
                typesafe_sdk,
                'AsyncTypeSafeClient',
                functools.partial(
                    typesafe_sdk.AsyncTypeSafeClient,
                    transport=httpx2.MockTransport(self._answer),
                ),
            )
        )
        self.base_url = jev.typesafe_url('http://jev.test')

    def _answer(self, request: httpx2.Request) -> httpx2.Response:
        """The answer of the stub of lowest priority that matches request."""
        self.sent.append(request)
        body = request.content.decode()
        stub = min(
            (
                stub
                for stub in self.stubs
                if request.url.path == SYSTEM_ONE_PATH
                and (stub.contains is None or stub.contains in body)
            ),
            key=lambda stub: stub.priority,
        )
        if stub.times is not None:
            stub.times -= 1
            if not stub.times:
                self.stubs.remove(stub)
        return httpx2.Response(
            stub.status, json=stub.body, headers=stub.headers
        )

    def stub_jev(
        self,
        answers: dict[str, object] | None = None,
        *,
        status: int = 200,
        body: object = None,
        headers: dict[str, str] | None = None,
        contains: str | None = None,
        priority: int = 5,
        times: int | None = None,
    ) -> None:
        """Answer System One requests, those whose body holds `contains` when
        it is given, and only `times` of them when it is given."""
        self.stubs.append(
            _Stub(
                status=status,
                body=jev_response(answers or {}) if body is None else body,
                headers=headers or {},
                contains=contains,
                priority=priority,
                times=times,
            )
        )

    def jev_requests(self) -> list[SentRequest]:
        """The bodies of the System One requests the transport received."""
        return [
            SentRequest.model_validate_json(request.content)
            for request in self.sent
            if request.url.path == SYSTEM_ONE_PATH
        ]


class Link(str):
    """A symlink's target, as a GitRepo file."""


class Gitlink(str):
    """A submodule's commit, as a GitRepo file."""


class GitRepo:
    """A repository in a directory, whose commits are built from trees of
    files rather than from its working tree."""

    signature = pygit2.Signature('Test', 'test@example.com', 0, 0)

    def __init__(self, path: pathlib.Path) -> None:
        self.path = path
        self.repo = pygit2.init_repository(str(path), initial_head='main')

    def _tree(self, files: dict[str, object]) -> pygit2.Oid:
        children: dict[str, dict[str, object]] = {}
        builder = self.repo.TreeBuilder()
        for name, content in sorted(files.items()):
            head, _, rest = name.partition('/')
            if rest:
                children.setdefault(head, {})[rest] = content
            elif isinstance(content, Link):
                builder.insert(
                    name,
                    self.repo.create_blob(str(content).encode()),
                    pygit2.GIT_FILEMODE_LINK,
                )
            elif isinstance(content, Gitlink):
                builder.insert(
                    name, pygit2.Oid(hex=content), pygit2.GIT_FILEMODE_COMMIT
                )
            else:
                data = (
                    content
                    if isinstance(content, bytes)
                    else str(content).encode()
                )
                builder.insert(
                    name, self.repo.create_blob(data), pygit2.GIT_FILEMODE_BLOB
                )
        for name, subtree in children.items():
            builder.insert(name, self._tree(subtree), pygit2.GIT_FILEMODE_TREE)
        return builder.write()

    def commit(
        self,
        files: dict[str, object],
        parents: list[git.GitCommitId] | None = None,
        ref: str | None = 'HEAD',
        message: str = 'commit',
    ) -> git.GitCommitId:
        """A commit of files, after HEAD unless parents are given."""
        if parents is None:
            parents = (
                []
                if self.repo.head_is_unborn
                else [str(self.repo.head.target)]
            )
        oid = self.repo.create_commit(
            ref,
            self.signature,
            self.signature,
            message,
            self._tree(files),
            [pygit2.Oid(hex=p) for p in parents],
        )
        return str(oid)
