"""POSIX sh, and the ranges its files are split into."""

import enum
import re
from collections import abc

import tree_sitter
import tree_sitter_bash

import jev_lint.rules
from jev_lint.languages import base

_SYNTAX_PARSER = tree_sitter.Parser(
    tree_sitter.Language(tree_sitter_bash.language())
)


class _SyntaxNode(enum.StrEnum):
    """The types of tree-sitter-bash nodes the ranges depend on."""

    COMMENT = 'comment'
    FUNCTION_DEFINITION = 'function_definition'


class Shell(base.Language):
    """Each function is a range, and so is each run of top-level code between
    functions. Comments directly above a function are part of its range."""

    name = jev_lint.rules.Language.SH
    shebangs = (
        re.compile(r'^#!\S*/sh(\s|$)'),
        re.compile(r'^#!\S*/env\s+(-\S+\s+)*sh(\s|$)'),
    )
    leading_kinds = frozenset({_SyntaxNode.COMMENT})

    @classmethod
    def _units(cls, text: str) -> abc.Iterable[base.Unit]:
        """Each function, and each run of top-level commands between them."""
        root = _SYNTAX_PARSER.parse(
            text.encode(errors='surrogateescape')
        ).root_node
        if root.has_error:
            raise base.ParseError('not valid sh')
        # The shebang is not a comment for the rule sets to judge.
        after_shebang = 1 if text.startswith('#!') else 0

        def unit(first: tree_sitter.Node, last: tree_sitter.Node) -> base.Unit:
            return base.Unit(
                first=max(
                    (cls._leading(first) or [first])[0].start_point[0],
                    after_shebang,
                ),
                last=last.end_point[0],
            )

        units: list[base.Unit] = []
        run: list[tree_sitter.Node] = []
        for node in root.named_children:
            if node.type == _SyntaxNode.COMMENT:
                continue
            if node.type != _SyntaxNode.FUNCTION_DEFINITION:
                run.append(node)
                continue
            if run:
                units.append(unit(run[0], run[-1]))
                run = []
            units.append(unit(node, node))
        if run:
            units.append(unit(run[0], run[-1]))
        return units
