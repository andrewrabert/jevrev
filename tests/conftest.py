import os

import pytest

from jev_lint import settings

_APP_ENVIRONMENT = {
    *(
        field.validation_alias
        for field in settings.Settings.model_fields.values()
    ),
    settings.ENV_FILE,
    'XDG_CACHE_HOME',
}


@pytest.fixture(autouse=True)
def _clear_app_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    """Start each test with none of jev-lint's environment variables set,
    nor any whose name starts with JEV or TYPESAFE."""
    for name in _APP_ENVIRONMENT | {
        name for name in os.environ if name.startswith(('JEV', 'TYPESAFE'))
    }:
        monkeypatch.delenv(name, raising=False)
