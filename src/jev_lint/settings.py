"""jev-lint's settings, read from the environment, then the dotenv file
--env-file or JEV_LINT_ENV_FILE names; a variable the environment sets wins
over the file."""

import importlib.resources
import io
import os
import pathlib
import typing as t

import dotenv.parser
import pydantic
import pydantic_settings

import jev_lint.jev

ENV_FILE = 'JEV_LINT_ENV_FILE'
# The rule sets directory this package ships, used when neither --rules nor
# JEV_LINT_RULES is given.
RULES = pathlib.Path(str(importlib.resources.files('jev_lint') / 'rules'))


def default_cache() -> pathlib.Path:
    """jev-lint/cache.sqlite under XDG_CACHE_HOME, else under ~/.cache."""
    root = os.environ.get('XDG_CACHE_HOME')
    base = pathlib.Path(root) if root else pathlib.Path.home() / '.cache'
    return base / 'jev-lint' / 'cache.sqlite'


class UserError(Exception):
    pass


def path_list(value: str) -> list[pathlib.Path]:
    """The directories of value, in the system's path-list syntax, empty
    entries left out."""
    return [pathlib.Path(entry) for entry in value.split(os.pathsep) if entry]


def _path_list(value: str | list[pathlib.Path]) -> list[pathlib.Path]:
    if isinstance(value, str):
        return path_list(value)
    return value


type _PathList = t.Annotated[
    list[pathlib.Path],
    pydantic_settings.NoDecode,
    pydantic.BeforeValidator(_path_list),
]


type _NonEmptyPathInput = (
    t.Annotated[str, pydantic.StringConstraints(min_length=1)]
    | t.Annotated[pathlib.Path, pydantic.Strict()]
)

type NonEmptyPath = t.Annotated[
    pathlib.Path,
    pydantic.BeforeValidator(
        pydantic.TypeAdapter(_NonEmptyPathInput).validate_python
    ),
]


class Settings(pydantic_settings.BaseSettings):
    model_config = pydantic_settings.SettingsConfigDict(
        env_file_encoding='utf-8', extra='ignore'
    )

    rules: _PathList = pydantic.Field(
        [RULES], validation_alias='JEV_LINT_RULES'
    )
    api_key: jev_lint.jev.ApiKey | None = pydantic.Field(
        None, validation_alias='TYPESAFE_API_KEY'
    )
    base_url: jev_lint.jev.TypesafeUrl = pydantic.Field(
        jev_lint.jev.Client.DEFAULT_BASE_URL,
        validation_alias='TYPESAFE_BASE_URL',
    )
    default_model: jev_lint.jev.Model = pydantic.Field(
        jev_lint.jev.Client.DEFAULT_MODEL,
        validation_alias='TYPESAFE_DEFAULT_MODEL',
    )
    timeout: pydantic.PositiveFloat = pydantic.Field(
        # The SDK's own default of 10 seconds cuts off long states.
        90.0,
        validation_alias='TYPESAFE_TIMEOUT',
    )
    concurrency: pydantic.PositiveInt = pydantic.Field(
        1, validation_alias='JEV_LINT_CONCURRENCY'
    )
    cache: NonEmptyPath = pydantic.Field(
        default_factory=default_cache, validation_alias='JEV_LINT_CACHE'
    )

    @classmethod
    def load(cls, env_file: pathlib.Path | None) -> Settings:
        """The settings, with env_file, else the file JEV_LINT_ENV_FILE
        names, if either is set."""
        if env_file is None and (named := os.environ.get(ENV_FILE)):
            env_file = pathlib.Path(named)
        if env_file is not None:
            _check_env_file(env_file)
        try:
            return cls(_env_file=env_file)
        except pydantic.ValidationError as e:
            raise UserError(f'invalid settings: {e}') from e


def _check_env_file(path: pathlib.Path) -> None:
    """Fail on a missing, unreadable or malformed env file, which
    pydantic-settings would skip or read in part."""
    try:
        text = path.read_text(encoding='utf-8')
    except (OSError, UnicodeDecodeError) as e:
        raise UserError(f'{path}: {e}') from e
    for binding in dotenv.parser.parse_stream(io.StringIO(text)):
        if binding.error:
            raise UserError(
                f'{path}: line {binding.original.line}: not NAME=VALUE'
            )
