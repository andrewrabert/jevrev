"""The angles a rule set's `when.angle` can name, each in its own module."""

from jev_lint import rules
from jev_lint.angles.base import Angle
from jev_lint.angles.content import Content
from jev_lint.angles.surface import Surface

__all__ = ['ANGLES', 'Angle']

# Each angle, by its name in a rule set.
ANGLES: dict[rules.Angle, type[Angle]] = {
    rules.Angle.CONTENT: Content,
    rules.Angle.SURFACE: Surface,
}
