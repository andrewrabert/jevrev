import unittest

from jev_lint import state
from jev_lint.files import LineRange
from jev_lint.rules import Language


class RenderTestCase(unittest.TestCase):
    def test_file(self) -> None:
        rendered = state.FileState(
            file='a.py',
            lines=LineRange(first=1, last=2),
            text='x = 1\ny = 2\n',
        ).model_dump(mode='json')
        self.assertEqual(rendered, 'a.py:1-2\nx = 1\ny = 2\n')

    def test_language(self) -> None:
        language = state.LanguageState(
            file='a.py', lines=LineRange(first=3, last=3), text='z = 3'
        )
        self.assertEqual(language.kind, state.StateKind.LANGUAGE)
        self.assertEqual(language.model_dump(mode='json'), 'a.py:3-3\nz = 3')

    def test_hunk_leaves_out_its_header(self) -> None:
        rendered = state.HunkState(
            file='a.py',
            lines=LineRange(first=1, last=1),
            hunk=state.DiffHunk(header='@@ -1 +1 @@', lines=['-a', '+b']),
        ).model_dump(mode='json')
        self.assertTrue(rendered.endswith('+++ b/a.py\n-a\n+b'))

    def test_hunks(self) -> None:
        rendered = state.HunksState(
            file='a.py',
            lines=LineRange(first=1, last=9),
            hunks=[
                state.DiffHunk(header='@@ -1 +1 @@', lines=['+b']),
                state.DiffHunk(header='@@ -9 +9 @@', lines=['+c']),
            ],
        ).model_dump(mode='json')
        self.assertTrue(rendered.endswith('@@ -1 +1 @@\n+b\n@@ -9 +9 @@\n+c'))

    def test_surface(self) -> None:
        rendered = state.SurfaceState(
            language=Language.PYTHON, objects=('class a.C', 'def a.f')
        ).model_dump(mode='json')
        self.assertEqual(rendered, 'class a.C\ndef a.f')
