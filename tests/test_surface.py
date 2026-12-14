import contextlib
import unittest

from jev_lint import rules
from jev_lint.angles import surface
from jev_lint.angles.surface import python
from tests import base


class _Files:
    """Files of a source held in memory, each text by its path."""

    def __init__(self, files: dict[str, str]) -> None:
        self.files = files

    async def paths(self) -> list[str]:
        return sorted(self.files)

    async def read(self, path: str) -> bytes:
        return self.files[path].encode()


_PACKAGE = {
    'README.md': '# Hi\n',
    'src/pkg/__init__.py': 'from .mod import A\n',
    'src/pkg/mod.py': (
        'class A:\n'
        '    x: int = 1\n'
        '\n'
        '    def m(self) -> None: ...\n'
        '\n'
        '\n'
        'def _helper() -> None: ...\n'
        '\n'
        '\n'
        'type T = int\n'
    ),
    'src/single.py': 'Y = 1\n',
    'tests/test_pkg.py': 'def test() -> None: ...\n',
}


class ApiTestCase(base.TempDirMixin, unittest.IsolatedAsyncioTestCase):
    async def test_api(self) -> None:
        # Each module's members by kind, the rest in source order; an import
        # is no API object.
        self.assertEqual(
            await python.api(_Files(_PACKAGE), _PACKAGE.keys()),
            [
                'mod   pkg.mod',
                'type  pkg.mod.T',
                'class pkg.mod.A',
                'attr  pkg.mod.A.x',
                'def   pkg.mod.A.m',
                'def   pkg.mod._helper',
                'attr  single.Y',
            ],
        )

    async def test_only_objects_defined_in_the_scope(self) -> None:
        # pkg/__init__.py imports from pkg/mod.py, which is still read so
        # the import resolves, but none of its objects print.
        self.assertEqual(
            await python.api(_Files(_PACKAGE), {'src/single.py'}),
            ['attr  single.Y'],
        )

    async def test_a_dunder_named_root(self) -> None:
        self.assertEqual(
            await python.api(
                _Files({'src/__internal.py': 'X = 1\n'}), {'src/__internal.py'}
            ),
            ['attr  __internal.X'],
        )

    async def test_a_root_named_as_a_directory_of_the_working_directory(
        self,
    ) -> None:
        cwd = self.make_dir()
        self.write(cwd, {'single/__init__.py': 'Z = 1\n'})
        with contextlib.chdir(cwd):
            self.assertEqual(
                await python.api(
                    _Files({'src/single.py': 'Y = 1\n'}), {'src/single.py'}
                ),
                ['attr  single.Y'],
            )

    async def test_a_language_without_a_surface(self) -> None:
        self.assertEqual(
            await surface.api(
                rules.Language.RUST, _Files(_PACKAGE), _PACKAGE.keys()
            ),
            [],
        )
        self.assertEqual(
            await surface.api(
                rules.Language.PYTHON, _Files(_PACKAGE), _PACKAGE.keys()
            ),
            await python.api(_Files(_PACKAGE), _PACKAGE.keys()),
        )


class SurfaceTestCase(unittest.IsolatedAsyncioTestCase):
    async def _surface(
        self,
        src: dict[str, str],
        dst: dict[str, str],
        scope: set[str] | None = None,
    ) -> list[str]:
        """The surface of the change from src to dst, in a scope of every
        file of dst when it is None."""
        return await python.surface(
            _Files(src), _Files(dst), dst.keys() if scope is None else scope
        )

    async def test_only_objects_defined_in_the_scope(self) -> None:
        dst = {
            'src/a.py': 'from b import g\ndef f() -> None: ...\n',
            'src/b.py': 'def g() -> None: ...\n',
        }
        self.assertEqual(
            await self._surface({}, dst, scope={'src/a.py'}), ['def   a.f']
        )

    async def test_an_object_defined_out_of_scope_at_src(self) -> None:
        # pkg/m.py is no file of dst, so not in its scope, but f is still
        # compared with what it was there.
        f = 'def f() -> None: ...\n'
        src = {'src/pkg/__init__.py': '', 'src/pkg/m.py': f}
        dst = {'src/pkg/__init__.py': '', 'src/pkg/m/__init__.py': f}
        self.assertEqual(await self._surface(src, dst), [])

    async def test_added(self) -> None:
        self.assertEqual(
            await self._surface(
                {'src/m.py': 'def f() -> None: ...\n'},
                {'src/m.py': 'def f() -> None: ...\ndef g() -> None: ...\n'},
            ),
            ['def   m.g'],
        )

    async def test_modified(self) -> None:
        src = {
            'src/m.py': (
                'def f(a: int) -> int:\n    return a\n'
                '\n'
                'def g() -> None:\n    pass\n'
            )
        }
        dst = {
            'src/m.py': (
                'def f(a: str) -> int:\n    return 1\n'
                '\n'
                'def g() -> None:\n    return None\n'
            )
        }
        # g's body changed, which is not its signature.
        self.assertEqual(await self._surface(src, dst), ['def   m.f'])

    async def test_type_parameter_bound_and_default(self) -> None:
        src = {'src/m.py': 'type Box[T: int = int, *Ts, **P] = T\n'}
        dst = {'src/m.py': 'type Box[T: str = str, *Ts, **P] = T\n'}
        self.assertEqual(await self._surface(src, dst), ['type  m.Box'])
        self.assertEqual(await self._surface(src, src), [])

    async def test_class_and_function_type_parameters(self) -> None:
        src = {
            'src/m.py': (
                'class Box[T: int]: ...\ndef f[T: int](x: T) -> T: ...\n'
            )
        }
        dst = {
            'src/m.py': (
                'class Box[T: str]: ...\ndef f[T: str](x: T) -> T: ...\n'
            )
        }
        self.assertEqual(
            await self._surface(src, dst), ['class m.Box', 'def   m.f']
        )

    async def test_a_root_with_a_syntax_error(self) -> None:
        # Unreadable at src, so all of it is added at dst; unreadable at dst,
        # so it adds nothing; other roots are still read.
        good = {'src/m.py': 'def f() -> None: ...\n'}
        bad = {'src/m.py': 'def f(:\n'}
        other = {'src/n.py': 'X = 1\n'}
        self.assertEqual(
            await self._surface(bad | other, good | other), ['def   m.f']
        )
        self.assertEqual(await self._surface(good, bad | other), ['attr  n.X'])
