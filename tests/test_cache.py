import sqlite3
import unittest

from jev_lint import jev
from jev_lint.jev import cache
from tests import base

_URL = jev.typesafe_url('http://jev.example')
_STATE = base.TextState(text='state')
_NOUL = jev.Query(
    instructions=jev.Instructions(task='Judge it.', flags='calls to print')
)


class CacheTestCase(base.TempDirMixin, unittest.TestCase):
    def setUp(self) -> None:
        super().setUp()
        self.path = self.make_dir() / 'nested' / 'cache.sqlite'

    def _open(self) -> cache.Cache:
        opened = cache.Cache(self.path)
        self.addCleanup(opened.close)
        return opened

    def _store(self, value: object) -> None:
        key = cache._CacheKey(
            base_url=_URL, model='model', state=_STATE, query=_NOUL
        )
        with sqlite3.connect(self.path, autocommit=True) as db:
            db.execute(
                'INSERT OR REPLACE INTO noul_answers VALUES (?, ?)',
                (key.digest(), value),
            )

    def test_round_trip(self) -> None:
        with cache.Cache(self.path) as stored:
            self.assertIsNone(stored.get(_URL, 'model', _STATE, _NOUL))
            stored.put(_URL, 'model', _STATE, _NOUL, 0.9)
        reopened = self._open()
        self.assertEqual(reopened.get(_URL, 'model', _STATE, _NOUL), 0.9)
        other_url = jev.typesafe_url('http://other.example')
        other_noul = jev.Query(
            instructions=jev.Instructions(task='Judge it.', flags='other')
        )
        for key in (
            (other_url, 'model', _STATE, _NOUL),
            (_URL, 'other', _STATE, _NOUL),
            (_URL, 'model', base.TextState(text='other'), _NOUL),
            (_URL, 'model', _STATE, other_noul),
        ):
            self.assertIsNone(reopened.get(*key), key)

    def test_ignores_a_row_that_is_not_a_probability(self) -> None:
        opened = self._open()
        for value in ('not a number', 2.0, -0.5):
            self._store(value)
            self.assertIsNone(
                opened.get(_URL, 'model', _STATE, _NOUL), str(value)
            )

    def test_unopenable(self) -> None:
        blocker = self.make_dir() / 'file'
        blocker.write_text('')
        with self.assertRaises(cache.CacheError):
            cache.Cache(blocker / 'cache.sqlite')

    def test_not_a_database(self) -> None:
        self.path.parent.mkdir(parents=True)
        self.path.write_bytes(b'x' * 1024)
        with self.assertRaises(cache.CacheError):
            cache.Cache(self.path)

    def test_closed(self) -> None:
        opened = cache.Cache(self.path)
        opened.close()
        with self.assertRaises(cache.CacheError):
            opened.get(_URL, 'model', _STATE, _NOUL)
        with self.assertRaises(cache.CacheError):
            opened.put(_URL, 'model', _STATE, _NOUL, 1.0)
