"""The Python surface: the API objects griffe reads from the code, each as
its kind keyword and its dotted path. Only definitions are API objects, never
names a module imports. Private names, those with a leading underscore or left
out of `__all__`, are API objects too."""

import asyncio
import dataclasses
import pathlib
import tempfile
import typing as t
from collections import abc

import griffe

import jev_lint.files

# The kind keyword each kind of API object prints with, in the order the
# members of a module or class are listed by kind.
_KEYWORDS: dict[griffe.Kind, str] = {
    griffe.Kind.MODULE: 'mod',
    griffe.Kind.TYPE_ALIAS: 'type',
    griffe.Kind.ATTRIBUTE: 'attr',
    griffe.Kind.CLASS: 'class',
    griffe.Kind.FUNCTION: 'def',
}

# The width of the longest kind keyword, which every keyword is padded to.
_WIDTH = max(map(len, _KEYWORDS.values()))

# Each kind's place in the order of _KEYWORDS.
_ORDER: dict[griffe.Kind, int] = {kind: i for i, kind in enumerate(_KEYWORDS)}


@dataclasses.dataclass(frozen=True)
class ApiObject:
    """A definition griffe reads, by its dotted path."""

    path: str
    definition: griffe.Object

    def line(self) -> str:
        """The object as its kind keyword, padded to _WIDTH, and its dotted
        path, so the paths of a surface's lines align."""
        return f'{_KEYWORDS[self.definition.kind]:<{_WIDTH}} {self.path}'

    def modifies(self, before: ApiObject) -> bool:
        """Whether the object changes before: its kind, or a function's
        type parameters, parameters or return annotation, a class's type
        parameters or bases, an attribute's annotation, or a type alias's
        type parameters or value. Not a body, docstring or decorator."""
        old, new = before.definition, self.definition
        if old.kind is not new.kind:
            return True
        if isinstance(old, griffe.Function) and isinstance(
            new, griffe.Function
        ):
            return (
                _type_parameters(old) != _type_parameters(new)
                or list(old.parameters) != list(new.parameters)
                or old.returns != new.returns
            )
        if isinstance(old, griffe.Class) and isinstance(new, griffe.Class):
            return (
                _type_parameters(old) != _type_parameters(new)
                or old.bases != new.bases
            )
        if isinstance(old, griffe.Attribute) and isinstance(
            new, griffe.Attribute
        ):
            return old.annotation != new.annotation
        if isinstance(old, griffe.TypeAlias) and isinstance(
            new, griffe.TypeAlias
        ):
            return (
                _type_parameters(old) != _type_parameters(new)
                or old.value != new.value
            )
        return False


def _type_parameters(
    definition: griffe.Class | griffe.Function | griffe.TypeAlias,
) -> list[str]:
    """Each type parameter of definition as its source spells it."""
    spelled: list[str] = []
    for parameter in definition.type_parameters:
        spelling = parameter.name
        if parameter.kind is griffe.TypeParameterKind.type_var_tuple:
            spelling = '*' + spelling
        elif parameter.kind is griffe.TypeParameterKind.param_spec:
            spelling = '**' + spelling
        if parameter.bound is not None:
            spelling += f': {parameter.bound}'
        if parameter.default is not None:
            spelling += f' = {parameter.default}'
        spelled.append(spelling)
    return spelled


@dataclasses.dataclass(frozen=True)
class PythonApi:
    """The API objects of the top-level modules and packages in a source's
    `src` directory, in the order they are walked: each object's members by
    kind, in the order of _KEYWORDS, modules by name, as files have no order,
    and the rest in source order."""

    # The directory, from the top of the source, whose top-level modules and
    # packages hold the API.
    DIRECTORY: t.ClassVar[str] = 'src'

    objects: dict[str, ApiObject]

    @classmethod
    async def read(
        cls,
        files: jev_lint.files.Files,
        scope: abc.Collection[jev_lint.files.SourcePath] | None = None,
    ) -> PythonApi:
        """The API of files: its objects defined in a file of scope, or every
        one when there is no scope. Every file is read, so imports
        resolve."""
        every = frozenset(await files.paths())
        prefix = f'{cls.DIRECTORY}/'
        paths = [
            p for p in every if p.startswith(prefix) and p.endswith('.py')
        ]
        data = await asyncio.gather(*(files.read(p) for p in paths))
        return await asyncio.to_thread(
            cls._load,
            dict(zip(paths, data, strict=True)),
            cls._packages(every),
            every if scope is None else scope,
        )

    @classmethod
    def _packages(cls, paths: abc.Collection[str]) -> list[str]:
        """The top-level modules and packages directly in DIRECTORY, among a
        revision's paths."""
        prefix = f'{cls.DIRECTORY}/'
        names: set[str] = set()
        for path in paths:
            if not path.startswith(prefix):
                continue
            name, sep, _ = path.removeprefix(prefix).partition('/')
            # src is no package, and bytecode caches hold no source.
            if name in {'__init__.py', '__pycache__'}:
                continue
            if not sep:
                if name.endswith('.py') and name[:-3].isidentifier():
                    names.add(name[:-3])
            elif (
                name.isidentifier() and f'{prefix}{name}/__init__.py' in paths
            ):
                names.add(name)
        return sorted(names)

    @classmethod
    def _load(
        cls,
        sources: abc.Mapping[str, bytes],
        names: abc.Iterable[str],
        scope: abc.Collection[str],
    ) -> PythonApi:
        """The API of the top-level modules and packages names, read from
        sources, each file's bytes by its path: the objects defined in a file
        of scope."""
        objects: dict[str, ApiObject] = {}
        with tempfile.TemporaryDirectory() as tmp:
            # Resolved, as griffe resolves the filepaths it reports.
            top = pathlib.Path(tmp).resolve()
            for path, data in sources.items():
                target = top / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(data)
            for name in names:
                try:
                    root = griffe.load(
                        name,
                        search_paths=[top / cls.DIRECTORY],
                        # Else griffe reads a file or directory of this
                        # name in the working directory instead.
                        try_relative_path=False,
                        resolve_aliases=True,
                        resolve_external=False,
                    )
                except ImportError:
                    continue  # absent at this revision
                except griffe.LoadingError:
                    # Unreadable at this revision, such as by a syntax
                    # error: it has no API objects to compare.
                    continue
                if isinstance(root, griffe.Alias):
                    root = root.final_target
                for found in cls._walk(
                    root, root.path, frozenset({root.path})
                ):
                    filepath = found.definition.filepath
                    if (
                        isinstance(filepath, pathlib.Path)
                        and filepath.relative_to(top).as_posix() in scope
                    ):
                        objects[found.path] = found
        return cls(objects=objects)

    @classmethod
    def _walk(
        cls, parent: griffe.Object, prefix: str, seen: frozenset[str]
    ) -> abc.Iterator[ApiObject]:
        """Each API object under parent, depth first. Classes and modules
        are walked into, each once."""
        # A module's imports are aliases, which are no API objects.
        members = [
            m
            for m in parent.members.values()
            if not isinstance(m, griffe.Alias)
        ]
        for member in sorted(
            members,
            key=lambda m: (_ORDER[m.kind], m.name if m.is_module else ''),
        ):
            path = f'{prefix}.{member.name}'
            yield ApiObject(path=path, definition=member)
            if (
                isinstance(member, griffe.Class | griffe.Module)
                and member.path not in seen
            ):
                yield from cls._walk(member, path, seen | {member.path})

    def lines(self) -> list[str]:
        """Every API object, each as its line."""
        return [found.line() for found in self.objects.values()]

    def changes_from(self, before: PythonApi) -> list[str]:
        """The API objects this API adds to before or modifies, each as its
        line."""
        return [
            found.line()
            for path, found in self.objects.items()
            if path not in before.objects
            or found.modifies(before.objects[path])
        ]


async def api(
    files: jev_lint.files.Files,
    scope: abc.Collection[jev_lint.files.SourcePath],
) -> list[str]:
    """Every API object defined in a file of scope among files, each as its
    kind keyword and dotted path."""
    return (await PythonApi.read(files, scope)).lines()


async def surface(
    src: jev_lint.files.Files,
    dst: jev_lint.files.Files,
    scope: abc.Collection[jev_lint.files.SourcePath],
) -> list[str]:
    """The API objects defined in a file of scope that the change from src
    to dst adds or modifies, each as its kind keyword and dotted path at
    dst."""
    # All of src is compared against: scope holds paths of dst, and an
    # object of dst may be defined in another file at src.
    before = await PythonApi.read(src)
    after = await PythonApi.read(dst, scope)
    return after.changes_from(before)
