"""Markdown: the whole file is one range."""

import jev_lint.rules
from jev_lint.languages import base


class Markdown(base.Language):
    """The whole file is one range."""

    name = jev_lint.rules.Language.MARKDOWN
    suffixes = ('.md',)
