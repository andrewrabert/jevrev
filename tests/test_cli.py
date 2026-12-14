import contextlib
import io
import json
import logging
import pathlib
import unittest
from unittest import mock

import pydantic
import pydantic_settings

from jev_lint import (
    cli,
    files,
    git,
    jev,
    rule_sets,
    rules,
    scan,
    settings,
    state,
)
from tests import base


class LogLevelTestCase(unittest.TestCase):
    def test_log_level(self) -> None:
        self.assertEqual(cli.LogLevel.WARN.level, logging.WARNING)
        self.assertEqual(cli.LogLevel.TRACE.level, 5)


def _parse(argv: list[str]) -> cli.Check | cli.Surface:
    """The subcommand CliApp runs for argv, its cli_cmd not run."""
    with (
        mock.patch.object(cli.Check, 'cli_cmd', autospec=True) as check,
        mock.patch.object(cli.Surface, 'cli_cmd', autospec=True) as surface,
    ):
        pydantic_settings.CliApp.run(cli.JevLint, cli_args=argv)
    (command,) = [m.call_args.args[0] for m in (check, surface) if m.called]
    return command


class ParserTestCase(unittest.TestCase):
    def test_parse(self) -> None:
        args = _parse(
            [
                'check',
                'dir',
                '--diff',
                'main...HEAD',
                '--rules',
                'r1',
                '--rules',
                'r2',
                '--base-url',
                'http://jev.example',
                '--timeout',
                'inf',
                '-c',
                '2',
                '--no-cache',
                '-i',
                '*.py',
                '-e',
                'tests/',
                '-o',
                'out.jsonl',
                '--exit-zero',
                '--log-level',
                'debug',
                '--angles',
                'surface',
            ]
        )
        assert isinstance(args, cli.Check)
        self.assertEqual(args.dir, pathlib.Path('dir'))
        self.assertEqual(
            args.change, cli._Range(src='main', dst='HEAD', merge_base=True)
        )
        self.assertEqual(args.rules, [pathlib.Path('r1'), pathlib.Path('r2')])
        self.assertEqual(args.base_url, jev.typesafe_url('http://jev.example'))
        self.assertEqual(args.timeout, float('inf'))
        self.assertEqual(args.concurrency, 2)
        self.assertTrue(args.no_cache)
        self.assertEqual(args.include, ['*.py'])
        self.assertEqual(args.exclude, ['tests/'])
        self.assertEqual(args.output, pathlib.Path('out.jsonl'))
        self.assertEqual(args.log_level, cli.LogLevel.DEBUG)
        self.assertTrue(args.exit_zero)
        self.assertEqual(args.angles, [rules.Angle.SURFACE])

    def test_parse_angles(self) -> None:
        args = _parse(
            ['check', 'dir', '--diff', 'main..', '--angles', 'content,surface']
        )
        assert isinstance(args, cli.Check)
        self.assertEqual(
            args.angles, [rules.Angle.CONTENT, rules.Angle.SURFACE]
        )

    def test_parse_defaults(self) -> None:
        args = _parse(['check', 'dir', '--diff', 'main..'])
        assert isinstance(args, cli.Check)
        self.assertIsNone(args.rules)
        self.assertIsNone(args.api_key)
        self.assertFalse(args.no_cache)
        self.assertFalse(args.exit_zero)
        self.assertEqual(args.include, [])
        self.assertEqual(args.log_level, cli.LogLevel.WARN)
        self.assertEqual(args.angles, list(rules.Angle))

    def test_parse_surface(self) -> None:
        args = _parse(
            [
                'surface',
                'dir',
                '--diff',
                'main..',
                '--language',
                'python',
                '-i',
                '*.py',
            ]
        )
        assert isinstance(args, cli.Surface)
        self.assertEqual(args.dir, pathlib.Path('dir'))
        self.assertEqual(
            args.change, cli._Range(src='main', dst='HEAD', merge_base=False)
        )
        self.assertEqual(args.language, rules.Language.PYTHON)
        self.assertEqual(args.include, ['*.py'])

    def test_parse_surface_without_diff(self) -> None:
        args = _parse(['surface', 'dir', '-l', 'python'])
        assert isinstance(args, cli.Surface)
        self.assertIsNone(args.change)

    def test_surface_needs_a_language_with_a_surface(self) -> None:
        with self.assertRaisesRegex(pydantic.ValidationError, 'no surface'):
            _parse(['surface', 'dir', '--language', 'markdown'])

    def test_check_needs_diff(self) -> None:
        with (
            contextlib.redirect_stderr(io.StringIO()),
            self.assertRaises(SystemExit) as raised,
        ):
            _parse(['check', 'dir'])
        self.assertEqual(raised.exception.code, 2)

    def test_invalid_values(self) -> None:
        for flags, message in (
            (['--diff', 'HEAD'], 'is no range'),
            (['--base-url', 'ftp://jev.example'], 'base_url'),
            (['--base-url', 'relative/path'], 'base_url'),
            (['--timeout', '0'], 'timeout'),
            (['--timeout', 'nan'], 'timeout'),
            (['--timeout', 'x'], 'timeout'),
            (['--api-key', ''], 'api_key'),
            (['--model', ''], 'model'),
            (['--cache', ''], 'at least 1 character'),
            (['-o', ''], 'at least 1 character'),
            (['-c', '0'], r'check\.c\n.*greater than 0'),
            (['--angles', 'nope'], 'angles'),
        ):
            argv = ['check', 'dir', '--diff', 'main..', *flags]
            with (
                self.subTest(flags=flags),
                self.assertRaisesRegex(pydantic.ValidationError, message),
            ):
                _parse(argv)

    def test_help_names_the_settings(self) -> None:
        out = io.StringIO()
        with contextlib.redirect_stdout(out), self.assertRaises(SystemExit):
            _parse(['check', '--help'])
        text = out.getvalue()
        self.assertIn('JEV_LINT_ENV_FILE', text)
        self.assertIn('exit status:', text)
        self.assertIn('--no-cache', text)
        self.assertIn('-i', text)
        self.assertIn('JEV_LINT_CONCURRENCY, else 1]', ' '.join(text.split()))


class CliTestCase(base.TempDirMixin, unittest.TestCase):
    def _cli(self, argv: list[str]) -> tuple[int | str | None, str, str]:
        stdout, stderr = io.StringIO(), io.StringIO()
        with (
            mock.patch('sys.argv', ['jev-lint', *argv]),
            contextlib.redirect_stdout(stdout),
            contextlib.redirect_stderr(stderr),
            self.assertRaises(SystemExit) as raised,
        ):
            cli.cli()
        return raised.exception.code, stdout.getvalue(), stderr.getvalue()

    def test_surface(self) -> None:
        root = self.make_dir()
        base.GitRepo(root).commit({'a.py': 'def f() -> None: ...\n'})
        status, _, _ = self._cli(['surface', str(root), '-l', 'python'])
        self.assertEqual(status, 0)

    def test_surface_diff(self) -> None:
        root = self.make_dir()
        repo = base.GitRepo(root)
        repo.commit({'src/a.py': 'x = 1\n'}, message='Start')
        repo.commit(
            {'src/a.py': 'x = 1\ndef f() -> None: ...\n'}, message='Add f'
        )
        status, stdout, _ = self._cli(
            ['surface', str(root), '-l', 'python', '--diff', 'HEAD~1..']
        )
        self.assertEqual(status, 0)
        self.assertEqual(stdout, 'def   a.f\n')

    def test_check_error(self) -> None:
        root = self.make_dir()
        status, _, stderr = self._cli(
            ['check', str(root / 'missing'), '--diff', 'main..']
        )
        self.assertEqual(status, 2)
        self.assertIn('error: ', stderr)

    def test_an_invalid_value(self) -> None:
        status, _, stderr = self._cli(['check', '.', '--diff', 'HEAD'])
        self.assertEqual(status, 2)
        self.assertIn('is no range', stderr)

    def test_surface_keeps_to_the_scope(self) -> None:
        root = self.make_dir()
        base.GitRepo(root)
        self.write(
            root,
            {
                'src/a.py': 'from b import g\ndef f() -> None: ...\n',
                'src/b.py': 'def g() -> None: ...\n',
            },
        )
        status, stdout, _ = self._cli(
            ['surface', str(root), '-l', 'python', '-e', 'src/b.py']
        )
        self.assertEqual(status, 0)
        self.assertEqual(stdout, 'def   a.f\n')

    def test_surface_reads_no_settings(self) -> None:
        root = self.make_dir()
        base.GitRepo(root)
        self.write(root, {'src/a.py': 'def f() -> None: ...\n'})
        with mock.patch.dict('os.environ', {'TYPESAFE_TIMEOUT': 'x'}):
            status, stdout, _ = self._cli(
                ['surface', str(root), '-l', 'python']
            )
        self.assertEqual(status, 0)
        self.assertEqual(stdout, 'def   a.f\n')

    def test_no_command(self) -> None:
        status, _, stderr = self._cli([])
        self.assertEqual(status, 2)
        self.assertIn('subcommand is required', stderr)

    def test_help(self) -> None:
        status, stdout, _ = self._cli(['--help'])
        self.assertIn(status, (0, None))
        self.assertIn('check', stdout)
        self.assertIn('docs', stdout)

    def test_docs_lists_the_topics(self) -> None:
        status, stdout, _ = self._cli(['docs'])
        self.assertEqual(status, 0)
        for topic in cli.Topic:
            self.assertIn(f'  {topic} ', stdout)

    def test_docs_topics(self) -> None:
        expected = {
            cli.Topic.STATES: ['hunks', 'angles:'],
            cli.Topic.RULE_SETS: ['JEV_LINT_RULES', '"error_threshold"'],
            cli.Topic.LANGUAGES: ['*.py', 'justfile', 'ranges'],
        }
        for topic, texts in expected.items():
            with self.subTest(topic=topic):
                status, stdout, _ = self._cli(['docs', str(topic)])
                self.assertEqual(status, 0)
                for text in texts:
                    self.assertIn(text, stdout)

    def test_docs_of_an_unknown_topic(self) -> None:
        status, _, stderr = self._cli(['docs', 'nothing'])
        self.assertEqual(status, 2)
        self.assertIn('error: ', stderr)


def _args(**overrides: object) -> cli.Check:
    return cli.Check.model_validate(
        {
            'dir': pathlib.Path('.'),
            'diff': 'HEAD~1..HEAD',
            'no_cache': True,
            **overrides,
        }
    )


class HelpersTestCase(base.TempDirMixin, unittest.TestCase):
    def test_rules(self) -> None:
        unset = settings.Settings()
        self.assertEqual(
            cli._rules(_args(rules=[pathlib.Path('r')]), unset),
            [pathlib.Path('r')],
        )
        configured = settings.Settings(JEV_LINT_RULES=[pathlib.Path('s')])
        self.assertEqual(cli._rules(_args(), configured), [pathlib.Path('s')])
        args = _args(rules=[])
        with self.assertRaisesRegex(cli.UserError, '--rules'):
            cli._rules(args, unset)

    def test_jev_client(self) -> None:
        configured = settings.Settings(
            TYPESAFE_API_KEY='from-settings',
            TYPESAFE_BASE_URL='http://settings.example',
            TYPESAFE_TIMEOUT=30,
        )
        client = cli._jev_client(_args(), configured)
        self.assertEqual(client.api_key.get_secret_value(), 'from-settings')
        self.assertEqual(
            client.base_url, jev.typesafe_url('http://settings.example')
        )
        self.assertEqual(client.timeout, 30)
        client = cli._jev_client(
            _args(
                api_key=pydantic.SecretStr('from-flag'),
                base_url=jev.typesafe_url('http://flag.example'),
                timeout=5.0,
            ),
            configured,
        )
        self.assertEqual(client.api_key.get_secret_value(), 'from-flag')
        self.assertEqual(
            client.base_url, jev.typesafe_url('http://flag.example')
        )
        self.assertEqual(client.timeout, 5.0)
        unset = settings.Settings.model_construct(
            **(configured.model_dump() | {'api_key': None})
        )
        args = _args()
        with self.assertRaisesRegex(cli.UserError, '--api-key'):
            cli._jev_client(args, unset)

    def test_open_cache(self) -> None:
        unset = settings.Settings()
        with cli._open_cache(_args(no_cache=True), unset) as cache:
            self.assertIsNone(cache)
        path = self.make_dir() / 'cache.sqlite'
        with cli._open_cache(
            _args(no_cache=False, cache=path), unset
        ) as cache:
            self.assertIsInstance(cache, jev.Cache)
        self.assertTrue(path.exists())

    def test_local_dir(self) -> None:
        root = self.make_dir()
        self.assertEqual(cli._local_dir(root), root)
        with self.assertRaisesRegex(cli.UserError, 'is not a directory'):
            cli._local_dir(root / 'missing')

    def test_finding_json_line(self) -> None:
        (rule_set,) = rule_sets.RuleSet.load([self.rules_dir()], ['a.py'])
        finding = scan.Finding(
            state=state.HunkState(
                file='a.py',
                lines=files.LineRange(first=2, last=3),
                hunk=state.DiffHunk(header='@@ -2,2 +2,2 @@', lines=[]),
            ),
            question=rule_sets.Question(rule_set=rule_set, index=0, task='t'),
            probability=0.9,
        )
        self.assertEqual(
            json.loads(finding.json_line()),
            {
                'bad': 'print(x)',
                'end': 3,
                'file': 'a.py',
                'flags': 'calls to print',
                'good': 'log.info(x)',
                'probability': 0.9,
                'rule': 'python.yaml#1',
                'start': 2,
                'state': 'hunk',
            },
        )


class ScanTestCase(base.JevMixin, unittest.IsolatedAsyncioTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.root = self.make_dir()
        self.repo = base.GitRepo(self.root)
        self.repo.commit({'a.py': 'x = 1\n'})
        self.repo.commit({'a.py': 'x = 1\nprint(x)\n'})
        self.rules = self.rules_dir()

    def _args(self, **overrides: object) -> cli.Check:
        return _args(
            **{
                'dir': self.root,
                'rules': [self.rules],
                'api_key': pydantic.SecretStr('key'),
                'base_url': self.base_url,
                **overrides,
            }
        )

    async def _scan(self, args: cli.Check) -> tuple[int, str, str]:
        stdout, stderr = io.StringIO(), io.StringIO()
        with (
            contextlib.redirect_stdout(stdout),
            contextlib.redirect_stderr(stderr),
        ):
            status = await cli._check(args, settings.Settings())
        return status, stdout.getvalue(), stderr.getvalue()

    async def test_findings(self) -> None:
        self.stub_jev({'q1': 0.95, 'q2': 0.1})
        output = self.make_dir() / 'findings.jsonl'
        cache = self.make_dir() / 'cache.sqlite'
        status, stdout, stderr = await self._scan(
            self._args(output=output, no_cache=False, cache=cache)
        )
        self.assertEqual(status, 1)
        lines = [json.loads(line) for line in stdout.splitlines()]
        self.assertEqual(
            [(f['file'], f['state'], f['start'], f['end']) for f in lines],
            [('a.py', 'hunk', 1, 2), ('a.py', 'language', 2, 2)],
        )
        self.assertEqual(output.read_text(), stdout)
        self.assertIn('2 findings', stderr)
        (sent, *_) = self.jev_requests()
        self.assertEqual(sent.model, jev.Client.DEFAULT_MODEL)

    async def test_exit_zero(self) -> None:
        self.stub_jev({'q1': 0.95, 'q2': 0.1})
        status, stdout, _ = await self._scan(
            self._args(exit_zero=True, model='jev-test', concurrency=1)
        )
        self.assertEqual(status, 0)
        self.assertTrue(stdout)
        self.assertEqual(self.jev_requests()[0].model, 'jev-test')

    async def test_no_findings(self) -> None:
        self.stub_jev({'q1': 0.1, 'q2': 0.1})
        status, stdout, _ = await self._scan(self._args())
        self.assertEqual((status, stdout), (0, ''))

    async def test_a_range_is_not_a_commit(self) -> None:
        args = self._args(diff='nope..HEAD')
        with self.assertRaisesRegex(git.GitError, 'is not a commit'):
            await self._scan(args)

    async def test_failed_requests(self) -> None:
        self.stub_jev({'q1': 0.1, 'q2': 0.1})
        self.stub_jev(
            status=400,
            body={'detail': 'no'},
            contains='+++ b/a.py',
            priority=1,
        )
        args = self._args()
        with self.assertRaisesRegex(cli.UserError, 'states failed'):
            await self._scan(args)

    async def test_a_request_too_large_for_jev(self) -> None:
        self.stub_jev({'q1': 0.95, 'q2': 0.1})
        self.repo.commit(
            {'a.py': 'x = 1\nprint(x)\n', 'big.py': '# ' + 'y' * 200_000}
        )
        with self.assertLogs('jev_lint.scan', 'WARNING') as logs:
            status, stdout, _ = await self._scan(self._args())
        self.assertEqual((status, stdout), (0, ''))
        self.assertRegex(
            logs.output[0], r'python\.yaml#\d: big\.py:1-1 .*skipped'
        )

    async def test_a_skipped_request_and_a_failed_request(self) -> None:
        self.stub_jev(status=400, body={'detail': 'no'})
        self.repo.commit(
            {
                'a.py': 'x = 1\nprint(x)\nprint(2)\n',
                'big.py': '# ' + 'y' * 200_000,
            }
        )
        args = self._args()
        with (
            self.assertLogs('jev_lint.scan', 'WARNING') as logs,
            self.assertRaisesRegex(
                cli.UserError, r'asking jev about \d+ states failed:\n'
            ),
        ):
            await self._scan(args)
        self.assertRegex(
            logs.output[0], r'python\.yaml#\d: big\.py:1-1 .*skipped'
        )

    async def test_every_request_failed(self) -> None:
        self.stub_jev(status=400, body={'detail': 'no'})
        args = self._args()
        with self.assertRaisesRegex(
            cli.UserError, r'^jev-scan: asking jev about \d+ states'
        ):
            await self._scan(args)
