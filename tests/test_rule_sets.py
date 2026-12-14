import unittest

from jev_lint import rule_sets
from tests import base

_EMPTY_RULES = """\
error_threshold: 0.5
when:
  - language: [python]
rules: []
"""


class LoadTestCase(base.TempDirMixin, unittest.TestCase):
    def test_yaml(self) -> None:
        (python,) = rule_sets.RuleSet.load([self.rules_dir()], ['a.py'])
        self.assertEqual(python.path.name, 'python.yaml')
        self.assertEqual(
            [rule.flags for rule in python.parsed.rules],
            ['calls to print', 'bare except clauses'],
        )

    def test_json(self) -> None:
        rules = self.rules_dir(
            {
                'r.yaml': '{"error_threshold": 0.5, "when": [{}], '
                '"rules": [{"flags": "x", "bad": ["y"]}]}'
            }
        )
        (found,) = rule_sets.RuleSet.load([rules], ['a.py'])
        self.assertEqual(found.parsed.rules[0].bad, ('y',))

    def test_a_set_without_when_reviews_nothing(self) -> None:
        rules = self.rules_dir({'r.yaml': 'error_threshold: 0.5\nrules: []\n'})
        self.assertEqual(rule_sets.RuleSet.load([rules], ['a.py']), ())

    def test_a_set_without_rules_reviews_nothing(self) -> None:
        # Loaded, it would make a state of no questions for a.py.
        rules = self.rules_dir({'empty.yaml': _EMPTY_RULES})
        self.assertEqual(rule_sets.RuleSet.load([rules], ['a.py']), ())

    def test_unreadable(self) -> None:
        rules = self.make_dir()
        (rules / 'r.yaml').mkdir()
        with self.assertRaisesRegex(rule_sets.UserError, 'rule set'):
            rule_sets.RuleSet.load([rules], ['a.py'])

    def test_not_yaml(self) -> None:
        rules = self.rules_dir({'r.yaml': 'a: [b\n'})
        with self.assertRaisesRegex(rule_sets.UserError, 'rule set'):
            rule_sets.RuleSet.load([rules], ['a.py'])

    def test_not_a_rule_set(self) -> None:
        rules = self.rules_dir({'r.yaml': 'rules: []\n'})
        with self.assertRaisesRegex(rule_sets.UserError, 'rule set'):
            rule_sets.RuleSet.load([rules], ['a.py'])

    def test_not_a_directory(self) -> None:
        missing = self.make_dir() / 'missing'
        with self.assertRaisesRegex(rule_sets.UserError, 'not a directory'):
            rule_sets.RuleSet.load([missing], ['a.py'])


class QuestionsTestCase(base.TempDirMixin, unittest.TestCase):
    def _questions(
        self, sets: dict[str, str]
    ) -> tuple[rule_sets.Question, ...]:
        loaded = rule_sets.RuleSet.load([self.rules_dir(sets)], ['a.py'])
        return rule_sets.Question.of_rule_sets(loaded, 'Judge it.')

    def test_queries(self) -> None:
        first, second = self._questions({'python.yaml': base.PYTHON_RULES})
        query = first.query()
        self.assertEqual(query.instructions.task, 'Judge it.')
        self.assertEqual(query.instructions.flags, 'calls to print')
        assert query.criteria is not None
        self.assertEqual(query.criteria.true, 'print(x)')
        self.assertEqual(query.criteria.false, 'log.info(x)')
        self.assertIsNone(second.query().criteria)
        self.assertEqual((first.index, second.index), (0, 1))

    def test_a_rule_two_sets_ask_word_for_word_is_asked_once(self) -> None:
        questions = self._questions(
            {'a.yaml': base.PYTHON_RULES, 'b.yaml': base.PYTHON_RULES}
        )
        self.assertEqual(
            [(q.rule_set.path.name, q.index) for q in questions],
            [('a.yaml', 0), ('a.yaml', 1)],
        )

    def test_a_set_without_rules_asks_nothing(self) -> None:
        self.assertEqual(self._questions({'empty.yaml': _EMPTY_RULES}), ())
