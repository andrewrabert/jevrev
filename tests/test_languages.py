import unittest

from jev_lint import languages
from jev_lint.files import LineRange
from jev_lint.languages import just, markdown, python, rust, shell


def _ranges(*pairs: tuple[int, int]) -> list[LineRange]:
    return [LineRange(first=first, last=last) for first, last in pairs]


class DetectTestCase(unittest.TestCase):
    def test_by_suffix_name_and_shebang(self) -> None:
        self.assertEqual(languages.detect('a/b.py', b''), {python.Python})
        self.assertEqual(languages.detect('lib.rs', b''), {rust.Rust})
        self.assertEqual(languages.detect('justfile', b''), {just.Just})
        self.assertEqual(
            languages.detect('README.md', b''), {markdown.Markdown}
        )
        self.assertEqual(
            languages.detect('run', b'#!/usr/bin/env python3\n'),
            {python.Python},
        )
        self.assertEqual(
            languages.detect('build', b'#!/bin/sh -e\necho\n'), {shell.Shell}
        )
        self.assertEqual(languages.detect('data.txt', b'x'), frozenset())


class PythonTestCase(unittest.TestCase):
    def test_states(self) -> None:
        text = '\n'.join(
            [
                'import os',  # 1
                'A = 1',  # 2
                '',  # 3
                'B = 2',  # 4
                '',  # 5
                '',  # 6
                '# The thing.',  # 7
                'def f():',  # 8
                '    pass',  # 9
                '',  # 10
                'class C:',  # 11
                '    x = 1',  # 12
                '',  # 13
                '    @property',  # 14
                '    def m(self):',  # 15
                '        return 1',  # 16
                '',  # 17
                '    def n(self):',  # 18
                '        pass',  # 19
                'class D:',  # 20
                '    pass',  # 21
                'pass',  # 22
            ]
        )
        self.assertEqual(
            python.Python.ranges(text),
            _ranges(
                (1, 1),
                (2, 4),
                (5, 6),
                (7, 9),
                (10, 10),
                (11, 13),
                (14, 16),
                (17, 17),
                (18, 19),
                (20, 21),
                (22, 22),
            ),
        )

    def test_invalid(self) -> None:
        with self.assertRaises(languages.ParseError):
            python.Python.ranges('def (:\n')


class RustTestCase(unittest.TestCase):
    def test_states(self) -> None:
        text = '\n'.join(
            [
                'use std::fmt;',  # 1
                'const A: u8 = 1;',  # 2
                'static B: u8 = 2;',  # 3
                '/// Docs.',  # 4
                '#[derive(Debug)]',  # 5
                'struct S;',  # 6
                'mod m {',  # 7
                '    fn inner() {}',  # 8
                '}',  # 9
                'impl S {',  # 10
                '    fn a(&self) {}',  # 11
                '}',  # 12
                'trait T {',  # 13
                '    fn b(&self);',  # 14
                '}',  # 15
                'impl fmt::Debug for S {}',  # 16
            ]
        )
        self.assertEqual(
            rust.Rust.ranges(text),
            _ranges(
                (1, 1),
                (2, 3),
                (4, 6),
                (7, 7),
                (8, 8),
                (9, 10),
                (11, 11),
                (12, 13),
                (14, 14),
                (15, 15),
                (16, 16),
            ),
        )

    def test_items_on_one_line(self) -> None:
        self.assertEqual(
            rust.Rust.ranges('fn a() {} fn b() {}\nfn c() {}\n'),
            _ranges((1, 1), (2, 2)),
        )

    def test_invalid(self) -> None:
        with self.assertRaises(languages.ParseError):
            rust.Rust.ranges('fn (\n')


class ShellTestCase(unittest.TestCase):
    def test_states(self) -> None:
        text = '\n'.join(
            [
                '#!/bin/sh',  # 1
                'set -eu',  # 2
                'x=1',  # 3
                '# Says hi.',  # 4
                'hi() {',  # 5
                '    echo hi',  # 6
                '}',  # 7
                'hi',  # 8
            ]
        )
        self.assertEqual(
            shell.Shell.ranges(text), _ranges((1, 1), (2, 3), (4, 7), (8, 8))
        )

    def test_invalid(self) -> None:
        with self.assertRaises(languages.ParseError):
            shell.Shell.ranges('if then fi (\n')


class WholeFileTestCase(unittest.TestCase):
    def test_one_range(self) -> None:
        self.assertEqual(just.Just.ranges('a:\n    echo\n'), _ranges((1, 2)))
