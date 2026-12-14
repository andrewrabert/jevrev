import unittest

import pydantic

from jev_lint import files


class LineRangeTestCase(unittest.TestCase):
    def test_rejects_last_before_first(self) -> None:
        with self.assertRaises(pydantic.ValidationError):
            files.LineRange(first=3, last=2)

    def test_is_the_set_of_its_lines(self) -> None:
        lines = files.LineRange(first=2, last=4)
        self.assertEqual(len(lines), 3)
        self.assertEqual(list(lines), [2, 3, 4])
        self.assertIn(3, lines)
        self.assertNotIn(5, lines)
        self.assertNotIn('3', lines)

    def test_intersection_with_a_range(self) -> None:
        lines = files.LineRange(first=2, last=6)
        self.assertEqual(
            lines & files.LineRange(first=5, last=9),
            files.LineRange(first=5, last=6),
        )
        self.assertIsNone(lines & files.LineRange(first=7, last=9))

    def test_intersection_with_a_set(self) -> None:
        lines = files.LineRange(first=2, last=4)
        self.assertEqual(lines & {1, 3, 4}, frozenset({3, 4}))

    def test_other_set_operations_are_sets(self) -> None:
        lines = files.LineRange(first=1, last=2)
        self.assertEqual(lines | {5}, frozenset({1, 2, 5}))
