"""A file of jev's answers, one per query, keyed by where it was asked, the
model, the state and the query, so jev is asked each query about a state
once."""

import hashlib
import pathlib
import sqlite3

import pydantic

from . import types

# Seconds a write waits for another process's write to the file.
_BUSY_TIMEOUT = 30

_PROBABILITY_VALIDATOR: pydantic.TypeAdapter[types.Probability] = (
    pydantic.TypeAdapter(types.Probability)
)


class CacheError(Exception):
    pass


class _CacheKey(pydantic.BaseModel):
    """Where a query is asked, by which model, about which state; its digest is
    the row its answer is cached in."""

    model_config = pydantic.ConfigDict(frozen=True)

    base_url: types.TypesafeUrl
    model: types.Model
    state: types.State
    # Serialized as `noul`, the name the digests of existing caches hold.
    query: types.Query = pydantic.Field(serialization_alias='noul')

    def digest(self) -> bytes:
        """The key's digest, its state serialized as its subclass."""
        return hashlib.sha256(
            self.model_dump_json(serialize_as_any=True, by_alias=True).encode()
        ).digest()


class Cache:
    """jev's probability for each query, keyed by where it was asked, the
    model, the state and the query, in a SQLite file; a context manager that
    closes the file on exit."""

    def __init__(self, path: pathlib.Path) -> None:
        """Open the cache in the file at path, it and its directories created
        as needed."""
        self.path = path
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            # No implicit transactions: each statement commits on its own.
            self._database = sqlite3.connect(
                path, timeout=_BUSY_TIMEOUT, isolation_level=None
            )
        except (OSError, sqlite3.Error) as e:
            raise CacheError(f'{path}: {e}') from e
        try:
            self._database.execute('PRAGMA journal_mode=WAL')
            self._database.execute(
                'CREATE TABLE IF NOT EXISTS noul_answers '
                '(key BLOB PRIMARY KEY, probability REAL NOT NULL)'
            )
        except sqlite3.Error as e:
            self._database.close()
            raise CacheError(f'{path}: {e}') from e

    def __enter__(self) -> Cache:
        return self

    def __exit__(self, *exc_info: object) -> None:
        self.close()

    def close(self) -> None:
        self._database.close()

    def get(
        self,
        base_url: types.TypesafeUrl,
        model: types.Model,
        state: types.State,
        query: types.Query,
    ) -> types.Probability | None:
        """The probability cached for query about state; None when none is."""
        key = _CacheKey(
            base_url=base_url, model=model, state=state, query=query
        )
        try:
            row = self._database.execute(
                'SELECT probability FROM noul_answers WHERE key = ?',
                (key.digest(),),
            ).fetchone()
        except sqlite3.Error as e:
            raise CacheError(f'{self.path}: {e}') from e
        if row is None:
            return None
        try:
            return _PROBABILITY_VALIDATOR.validate_python(row[0])
        except pydantic.ValidationError:
            return None

    def put(
        self,
        base_url: types.TypesafeUrl,
        model: types.Model,
        state: types.State,
        query: types.Query,
        probability: types.Probability,
    ) -> None:
        key = _CacheKey(
            base_url=base_url, model=model, state=state, query=query
        )
        try:
            self._database.execute(
                'INSERT OR REPLACE INTO noul_answers (key, probability) '
                'VALUES (?, ?)',
                (key.digest(), probability),
            )
        except sqlite3.Error as e:
            raise CacheError(f'{self.path}: {e}') from e
