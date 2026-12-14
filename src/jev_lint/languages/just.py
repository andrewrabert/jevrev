"""just: the whole justfile is one range."""

import jev_lint.rules
from jev_lint.languages import base


class Just(base.Language):
    """The whole file is one range."""

    name = jev_lint.rules.Language.JUST
    suffixes = ('.just',)
    file_names = ('justfile', 'Justfile', '.justfile')
