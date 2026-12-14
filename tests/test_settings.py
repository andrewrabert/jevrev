import math
import os
import pathlib
import unittest
from unittest import mock

from jev_lint import jev, settings
from tests import base


class SettingsTestCase(base.TempDirMixin, unittest.TestCase):
    def setUp(self) -> None:
        super().setUp()
        patcher = mock.patch.dict(os.environ, {}, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_defaults(self) -> None:
        os.environ['HOME'] = '/home/me'
        loaded = settings.Settings.load(None)
        self.assertEqual(loaded.rules, [settings.RULES])
        self.assertIsNone(loaded.api_key)
        self.assertEqual(loaded.base_url, jev.Client.DEFAULT_BASE_URL)
        self.assertEqual(loaded.default_model, jev.Client.DEFAULT_MODEL)
        self.assertEqual(loaded.timeout, 90.0)
        self.assertEqual(loaded.concurrency, 1)
        self.assertEqual(
            loaded.cache, pathlib.Path('/home/me/.cache/jev-lint/cache.sqlite')
        )

    def test_from_the_environment(self) -> None:
        os.environ |= {
            'JEV_LINT_RULES': f'/a{os.pathsep}{os.pathsep}/b',
            'TYPESAFE_API_KEY': 'key',
            'TYPESAFE_BASE_URL': 'http://jev.example',
            'TYPESAFE_TIMEOUT': 'inf',
            'JEV_LINT_CONCURRENCY': '2',
            'XDG_CACHE_HOME': '/xdg',
        }
        loaded = settings.Settings.load(None)
        self.assertEqual(
            loaded.rules, [pathlib.Path('/a'), pathlib.Path('/b')]
        )
        assert loaded.api_key is not None
        self.assertEqual(loaded.api_key.get_secret_value(), 'key')
        self.assertEqual(
            loaded.base_url, jev.typesafe_url('http://jev.example')
        )
        self.assertTrue(math.isinf(loaded.timeout))
        self.assertEqual(loaded.concurrency, 2)
        self.assertEqual(
            loaded.cache, pathlib.Path('/xdg/jev-lint/cache.sqlite')
        )

    def test_the_environment_wins_over_the_env_file(self) -> None:
        env_file = self.make_dir() / 'env'
        env_file.write_text(
            'TYPESAFE_DEFAULT_MODEL=from-file\nJEV_LINT_CONCURRENCY=3\n'
        )
        os.environ['JEV_LINT_ENV_FILE'] = str(env_file)
        os.environ['JEV_LINT_CONCURRENCY'] = '4'
        loaded = settings.Settings.load(None)
        self.assertEqual(loaded.default_model, 'from-file')
        self.assertEqual(loaded.concurrency, 4)

    def test_missing_env_file(self) -> None:
        missing = self.make_dir() / 'missing'
        with self.assertRaises(settings.UserError):
            settings.Settings.load(missing)

    def test_malformed_env_file(self) -> None:
        env_file = self.make_dir() / 'env'
        env_file.write_text('A=1\nnot a binding\n')
        with self.assertRaisesRegex(settings.UserError, 'line 2'):
            settings.Settings.load(env_file)

    def test_invalid_settings(self) -> None:
        os.environ['JEV_LINT_CONCURRENCY'] = '0'
        with self.assertRaisesRegex(settings.UserError, 'invalid settings'):
            settings.Settings.load(None)

    def test_base_url_is_kept_as_given(self) -> None:
        os.environ['TYPESAFE_BASE_URL'] = 'http://jev.example'
        self.assertEqual(
            str(settings.Settings.load(None).base_url), 'http://jev.example'
        )
        self.assertEqual(
            str(settings.Settings.model_fields['base_url'].default),
            'https://api.typesafe.ai',
        )

    def test_a_relative_base_url(self) -> None:
        for value in ('api.typesafe.ai', 'ftp://api.typesafe.ai'):
            os.environ['TYPESAFE_BASE_URL'] = value
            with self.assertRaisesRegex(
                settings.UserError, 'TYPESAFE_BASE_URL'
            ):
                settings.Settings.load(None)

    def test_empty_cache_path(self) -> None:
        os.environ['JEV_LINT_CACHE'] = ''
        with self.assertRaises(settings.UserError):
            settings.Settings.load(None)

    def test_rules_as_a_list(self) -> None:
        loaded = settings.Settings(JEV_LINT_RULES=[pathlib.Path('/r')])
        self.assertEqual(loaded.rules, [pathlib.Path('/r')])
