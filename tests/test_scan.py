import pathlib
import re
import unittest

import pydantic

from jev_lint import files, git, rule_sets, scan, scan_context, state
from jev_lint import rules as rules_
from jev_lint.jev import client
from tests import base

_MARKDOWN_RULES = """\
error_threshold: 0.5
when:
  - language: [markdown]
    exists: ['/README.md']
  - matches: ['*.dat']
rules:
  - flags: calls to print
"""

_UNUSED_RULES = """\
error_threshold: 0.5
when:
  - exists: ['/nowhere']
rules:
  - flags: never asked
"""

_NO_WHEN_RULES = """\
error_threshold: 0.5
rules:
  - flags: never asked
"""

_SURFACE_RULES = """\
error_threshold: 0.5
when:
  - angle: [surface]
    language: [python]
    matches: ['/src/**']
rules:
  - flags: modules named for what kind of code they hold
"""

_PYTHON = 'import os\n\n\ndef f():\n    print(1)\n\n\nX = 1\n'


class ScanTestCase(base.JevMixin, unittest.IsolatedAsyncioTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.rules = self.rules_dir(
            {
                'python.yaml': base.PYTHON_RULES,
                'markdown.yaml': _MARKDOWN_RULES,
                'unused.yaml': _UNUSED_RULES,
                'nested/no-when.yaml': _NO_WHEN_RULES,
            }
        )
        self.client = client.Client(
            api_key=pydantic.SecretStr('key'),
            base_url=self.base_url,
            timeout=10.0,
            model='jev-test',
            concurrency=8,
        )

    async def _collect(
        self,
        dst: dict[str, object],
        src: dict[str, object] | None = None,
        rules: list[pathlib.Path] | None = None,
        angles: tuple[rules_.Angle, ...] = tuple(rules_.Angle),
        **kwargs: object,
    ) -> scan.Scan:
        """The scan of the change from a commit of src, empty when it is None,
        to a commit of dst."""
        repo = base.GitRepo(self.make_dir())
        src_commit = repo.commit(src or {})
        dst_commit = repo.commit(dst)
        git_ = git.Git()
        repository = await git_.repository(repo.path)
        context = await scan_context.ScanContext.create(
            rules or [self.rules],
            src=git_.commit_files(repository, src_commit),
            dst=git_.commit_files(repository, dst_commit),
            diff=await git_.diff(
                repository,
                git_src_commit=src_commit,
                git_dst_commit=dst_commit,
                context=scan.Scan.DIFF_CONTEXT,
                inter_hunk_context=0,
            ),
            **kwargs,
        )
        return await scan.Scan.collect(context, angles)

    def _states(self, collected: scan.Scan) -> list[tuple[str, str, int, int]]:
        return [
            (s.file, str(s.kind), s.lines.first, s.lines.last)
            for s in (sq.state for sq in collected.state_questions)
            if isinstance(s, state.FileLinesState)
        ]

    async def test_collect(self) -> None:
        collected = await self._collect(
            {
                'a.py': _PYTHON,
                'README.md': '# Hi\n',
                'bad.dat': b'\xff\xfe',
                'note.dat': 'note\n',
                'other.txt': 'other\n',
                'broken.py': 'def (:\n',
                'excluded/b.py': 'y = 1\n',
            },
            include=['*.py', '*.md', '*.dat'],
            exclude=['excluded/'],
        )
        self.assertEqual(
            self._states(collected),
            [
                ('README.md', 'file', 1, 1),
                ('README.md', 'hunk', 1, 1),
                ('README.md', 'hunks', 1, 1),
                ('README.md', 'language', 1, 1),
                ('a.py', 'file', 1, 8),
                ('a.py', 'hunk', 1, 8),
                ('a.py', 'hunks', 1, 8),
                ('a.py', 'language', 1, 3),
                ('a.py', 'language', 4, 5),
                ('a.py', 'language', 8, 8),
                ('broken.py', 'file', 1, 1),
                ('broken.py', 'hunk', 1, 1),
                ('broken.py', 'hunks', 1, 1),
                ('note.dat', 'file', 1, 1),
                ('note.dat', 'hunk', 1, 1),
                ('note.dat', 'hunks', 1, 1),
            ],
        )
        readme = collected.state_questions[0]
        self.assertEqual(
            {q.rule_set.path.name for q in readme.questions}, {'markdown.yaml'}
        )

    async def test_collect_a_change(self) -> None:
        src = 'def f():\n    return 1\n\n\ndef g():\n    return 2\n'
        dst = 'def f():\n    return 1\n\n\ndef g():\n    return 3\n'
        rust_src = 'fn a() {}\n\n#[cfg(test)]\nmod t {}\n'
        rust_dst = 'fn a() { b() }\n\n#[cfg(test)]\nmod t { fn x() {} }\n'
        # Past the hunk's context, a line that is not UTF-8 is in no hunk, so
        # the diff keeps the file, but the scan cannot read it as text.
        latin1 = b'y = "\xe9"\n' + b'x = 1\n' * 30
        repo = base.GitRepo(self.make_dir())
        submodule = repo.commit({'x': 'x'})
        collected = await self._collect(
            {
                'a.py': dst,
                'was-broken.py': dst,
                'lib.rs': rust_dst,
                'empty.py': '',
                'latin1.py': latin1 + b'z = 1\n',
                # No rule set selects it.
                'other.txt': 'changed\n',
                # A submodule's diff names its directory, which is no file.
                'sub': base.Gitlink(submodule),
            },
            src={
                'a.py': src,
                'was-broken.py': 'def (:\n',
                'lib.rs': rust_src,
                'empty.py': 'x = 1\n',
                'latin1.py': latin1,
                'other.txt': 'other\n',
            },
            rules=[
                self.rules_dir(
                    {
                        'python.yaml': base.PYTHON_RULES,
                        'rust.yaml': base.PYTHON_RULES.replace(
                            'python', 'rust'
                        ),
                    }
                )
            ],
        )
        self.assertEqual(
            self._states(collected),
            [
                ('a.py', 'file', 1, 6),
                ('a.py', 'hunk', 1, 6),
                ('a.py', 'hunks', 1, 6),
                ('a.py', 'language', 5, 6),
                ('empty.py', 'file', 1, 1),
                ('empty.py', 'hunk', 1, 1),
                ('empty.py', 'hunks', 1, 1),
                ('lib.rs', 'file', 1, 4),
                ('lib.rs', 'hunk', 1, 4),
                ('lib.rs', 'hunks', 1, 4),
                ('lib.rs', 'language', 1, 1),
                ('was-broken.py', 'file', 1, 6),
                ('was-broken.py', 'hunk', 1, 6),
                ('was-broken.py', 'hunks', 1, 6),
                ('was-broken.py', 'language', 1, 2),
                ('was-broken.py', 'language', 5, 6),
            ],
        )

    async def test_rule_sets_not_in_a_directory(self) -> None:
        missing = self.make_dir() / 'missing'
        with self.assertRaisesRegex(rule_sets.UserError, 'is not a directory'):
            await self._collect({}, rules=[missing])

    async def test_an_invalid_rule_set(self) -> None:
        rules = self.rules_dir({'bad.yaml': 'rules: [\n'})
        with self.assertRaisesRegex(rule_sets.UserError, 'rule set'):
            await self._collect({}, rules=[rules])

    async def test_collect_a_surface(self) -> None:
        rules = self.rules_dir({'surface.yaml': _SURFACE_RULES})
        dst: dict[str, object] = {
            'src/pkg/__init__.py': '',
            'src/pkg/utils.py': 'def f():\n    pass\n',
            'tests/test_pkg.py': 'def test():\n    pass\n',
        }
        collected = await self._collect(dst, rules=[rules])
        (surface,) = collected.state_questions
        assert isinstance(surface.state, state.SurfaceState)
        self.assertEqual(
            surface.state.objects, ('mod   pkg.utils', 'def   pkg.utils.f')
        )
        # A set whose patterns match no changed file of the language does not
        # select its surface.
        collected = await self._collect(
            {'tests/test_pkg.py': 'def test():\n    pass\n'}, rules=[rules]
        )
        self.assertEqual(collected.state_questions, [])

    async def test_collect_a_surface_of_the_scope(self) -> None:
        rules = self.rules_dir({'surface.yaml': _SURFACE_RULES})
        dst: dict[str, object] = {
            'src/pkg/__init__.py': '',
            'src/pkg/utils.py': 'def f():\n    pass\n',
            'src/pkg/left_out.py': 'def g():\n    pass\n',
        }
        collected = await self._collect(
            dst, rules=[rules], exclude=['left_out.py']
        )
        (surface,) = collected.state_questions
        assert isinstance(surface.state, state.SurfaceState)
        self.assertEqual(
            surface.state.objects, ('mod   pkg.utils', 'def   pkg.utils.f')
        )

    async def test_collect_only_the_angles_given(self) -> None:
        rules = self.rules_dir({'surface.yaml': _SURFACE_RULES})
        dst: dict[str, object] = {
            'src/pkg/__init__.py': '',
            'src/pkg/utils.py': 'def f():\n    pass\n',
        }
        collected = await self._collect(
            dst, rules=[rules], angles=(rules_.Angle.CONTENT,)
        )
        self.assertEqual(collected.state_questions, [])
        collected = await self._collect(
            dst, rules=[rules], angles=(rules_.Angle.SURFACE,)
        )
        (surface,) = collected.state_questions
        self.assertIsInstance(surface.state, state.SurfaceState)

    async def test_review(self) -> None:
        # Each request names "bare except clauses" q1 and "calls to print" q2.
        self.stub_jev({'q1': 0.2, 'q2': 0.9})
        rules = self.rules_dir(
            {'python.yaml': base.PYTHON_RULES, 'same.yaml': base.PYTHON_RULES}
        )
        collected = await self._collect({'a.py': 'print(1)\n'}, rules=[rules])
        result = await collected.review(self.client)
        # The whole-file and all-hunks findings repeat the hunk's and the
        # range's, and the second set's rule repeats the first's.
        self.assertEqual(
            [
                (
                    f.question.rule_set.path.name,
                    f.question.index,
                    f.state.kind,
                    f.probability,
                )
                for f in result.findings
            ],
            [
                ('python.yaml', 0, state.StateKind.HUNK, 0.9),
                ('python.yaml', 0, state.StateKind.LANGUAGE, 0.9),
            ],
        )
        finding = result.findings[0]
        self.assertEqual(finding.file, 'a.py')
        self.assertEqual(finding.question.rule.flags, 'calls to print')
        self.assertEqual(result.summary(), '4 states reviewed, 2 findings')
        # One request per state, each asking both rules once.
        self.assertEqual(len(self.jev_requests()), 4)

    async def test_review_a_surface(self) -> None:
        self.stub_jev({'q1': 0.9})
        collected = await self._collect(
            {'src/utils.py': 'def f():\n    pass\n'},
            rules=[self.rules_dir({'surface.yaml': _SURFACE_RULES})],
        )
        result = await collected.review(self.client)
        (finding,) = result.findings
        self.assertIsNone(finding.file)
        self.assertIsNone(finding.lines)
        self.assertEqual(finding.state.kind, state.StateKind.SURFACE)
        (sent,) = self.jev_requests()
        self.assertEqual(sent.state, 'def   utils.f')

    async def test_review_with_a_failed_request(self) -> None:
        self.stub_jev({'q1': 0.1, 'q2': 0.1})
        self.stub_jev(
            status=400, body={'detail': 'no'}, contains='b.py', priority=1
        )
        collected = await self._collect({'a.py': 'x = 1\n', 'b.py': 'y = 2\n'})
        with self.assertRaisesRegex(
            ExceptionGroup, '^asking jev about 4 states failed'
        ) as raised:
            await collected.review(self.client)
        # b.py's file, hunk, hunks and language states, as every request
        # runs to its end.
        failed = raised.exception.exceptions
        self.assertTrue(all(isinstance(e, scan.AskFailed) for e in failed))
        self.assertTrue(str(failed[0]).startswith('b.py:1-1 file: '))

    async def test_review_when_every_request_fails(self) -> None:
        self.stub_jev(status=400, body={'detail': 'no'})
        collected = await self._collect({'a.py': 'x = 1\n'})
        with self.assertRaisesRegex(ExceptionGroup, 'states failed'):
            await collected.review(self.client)

    async def test_review_skips_a_request_too_large_for_jev(self) -> None:
        self.stub_jev({'q1': 0.9, 'q2': 0.1})
        collected = await self._collect(
            {'a.py': 'x = 1\n# ' + 'y' * 200_000 + '\n', 'b.py': 'print(1)\n'}
        )
        with self.assertLogs(scan.__name__, 'WARNING') as logs:
            result = await collected.review(self.client)
        skipped: set[str] = set()
        for message in logs.output:
            match = re.search(
                r'python\.yaml#\d: (a\.py:\d+-\d+ \S+): skipped: .*fit',
                message,
            )
            assert match is not None, message
            skipped.add(match[1])
        # a.py's range for x = 1 fits, so only its larger states are skipped.
        found = {
            (f.file, f.state.kind, f.lines.first, f.lines.last)
            for f in result.findings
            if f.lines is not None
        }
        self.assertIn(('a.py', state.StateKind.LANGUAGE, 1, 1), found)
        self.assertIn('b.py', {f.file for f in result.findings})
        # Only the states jev answered count as reviewed.
        self.assertTrue(skipped)
        self.assertEqual(
            result.summary(),
            f'{len(collected.state_questions) - len(skipped)} states '
            f'reviewed, {len(result.findings)} findings',
        )

    async def test_review_when_every_sent_request_fails(self) -> None:
        self.stub_jev(status=400, body={'detail': 'no'})
        collected = await self._collect(
            {'a.py': '# ' + 'y' * 200_000 + '\n', 'b.py': 'y = 2\n'}
        )
        with (
            self.assertLogs(scan.__name__, 'WARNING') as logs,
            self.assertRaisesRegex(ExceptionGroup, 'states failed'),
        ):
            await collected.review(self.client)
        for message in logs.output:
            self.assertRegex(message, r'python\.yaml#\d: a\.py:.*skipped')

    async def test_review_when_every_request_is_too_large(self) -> None:
        collected = await self._collect({'a.py': '# ' + 'y' * 200_000 + '\n'})
        with self.assertLogs(scan.__name__, 'WARNING'):
            result = await collected.review(self.client)
        self.assertEqual(result.findings, [])
        self.assertEqual(self.jev_requests(), [])
        self.assertEqual(result.summary(), '0 states reviewed, 0 findings')

    async def test_review_reads_no_rule_set_again(self) -> None:
        self.stub_jev({'q1': 0.1, 'q2': 0.1})
        rules = self.rules_dir({'python.yaml': base.PYTHON_RULES})
        collected = await self._collect({'a.py': 'x = 1\n'}, rules=[rules])
        # The scan holds the rule sets it collected with.
        (rules / 'python.yaml').unlink()
        result = await collected.review(self.client)
        self.assertEqual(result.findings, [])
        self.assertTrue(self.jev_requests())

    def test_a_state_needs_a_question(self) -> None:
        file = state.FileState(
            file='a', lines=files.LineRange(first=1, last=1), text='a\n'
        )
        with self.assertRaises(ValueError):
            state.StateQuestions(state=file, questions=())
