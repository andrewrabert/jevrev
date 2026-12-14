"""Python, and the ranges its files are split into."""

import enum
import re
from collections import abc

import tree_sitter
import tree_sitter_python

import jev_lint.rules
from jev_lint.languages import base

_SYNTAX_PARSER = tree_sitter.Parser(
    tree_sitter.Language(tree_sitter_python.language())
)


class _SyntaxNode(enum.StrEnum):
    """The types of tree-sitter-python nodes the ranges depend on."""

    COMMENT = 'comment'
    IMPORT_STATEMENT = 'import_statement'
    IMPORT_FROM_STATEMENT = 'import_from_statement'
    FUTURE_IMPORT_STATEMENT = 'future_import_statement'
    PASS_STATEMENT = 'pass_statement'  # noqa: S105
    EXPRESSION_STATEMENT = 'expression_statement'
    ASSIGNMENT = 'assignment'
    CLASS_DEFINITION = 'class_definition'
    FUNCTION_DEFINITION = 'function_definition'


class _SyntaxField(enum.StrEnum):
    BODY = 'body'
    # A decorated definition's definition, under its decorators.
    DEFINITION = 'definition'


# Statements with nothing for the rule set to judge.
_SKIPPED = frozenset(
    {
        _SyntaxNode.COMMENT,
        _SyntaxNode.IMPORT_STATEMENT,
        _SyntaxNode.IMPORT_FROM_STATEMENT,
        _SyntaxNode.FUTURE_IMPORT_STATEMENT,
        _SyntaxNode.PASS_STATEMENT,
    }
)


class Python(base.Language):
    """Each top-level statement is a range, apart from a class with methods.
    That class's head, the lines above its first method, is one range, and
    each method is a range. Adjacent assignments, with at most one blank line
    between them, are one range. Comments directly above a statement are
    part of its range. Lines outside these ranges, such as imports, form
    ranges between them."""

    name = jev_lint.rules.Language.PYTHON
    suffixes = ('.py',)
    shebangs = (
        re.compile(r'^#!\S*/python[\d.]*(\s|$)'),
        re.compile(r'^#!\S*/env\s+(-\S+\s+)*python[\d.]*(\s|$)'),
        # Up to the first "uv" with no backtracking, then "run" after it.
        re.compile(r'^#!/usr/bin/env(?:[^u\n]|u(?!v))*+uv.*run'),
    )
    leading_kinds = frozenset({_SyntaxNode.COMMENT})

    @classmethod
    def _units(cls, text: str) -> abc.Iterable[base.Unit]:
        root = _SYNTAX_PARSER.parse(
            text.encode(errors='surrogateescape')
        ).root_node
        if root.has_error:
            raise base.ParseError('not valid Python')
        return list(cls._statement_units(root.named_children))

    @classmethod
    def _statement_units(
        cls, nodes: abc.Iterable[tree_sitter.Node]
    ) -> abc.Iterator[base.Unit]:
        """Each statement of nodes as a unit, and each method of a class apart
        from its head."""
        for node in nodes:
            if node.type in _SKIPPED:
                continue
            above = cls._leading(node)
            first = (above[0] if above else node).start_point[0]
            definition = (
                node.child_by_field_name(_SyntaxField.DEFINITION) or node
            )
            if methods := cls._methods(definition):
                head_end = (cls._leading(methods[0]) or [methods[0]])[
                    0
                ].start_point[0]
                yield base.Unit(first=first, last=head_end - 1)
                yield from cls._statement_units(methods)
                continue
            unit = (
                base.MergeableUnit
                if cls._is_assignment(definition)
                else base.Unit
            )
            yield unit(first=first, last=node.end_point[0])

    @staticmethod
    def _is_assignment(node: tree_sitter.Node) -> bool:
        return (
            node.type == _SyntaxNode.EXPRESSION_STATEMENT
            and bool(node.named_children)
            and node.named_children[0].type == _SyntaxNode.ASSIGNMENT
        )

    @staticmethod
    def _methods(definition: tree_sitter.Node) -> list[tree_sitter.Node]:
        """The methods of definition when it is a class; else none."""
        body = definition.child_by_field_name(_SyntaxField.BODY)
        if definition.type != _SyntaxNode.CLASS_DEFINITION or body is None:
            return []
        return [
            c
            for c in body.named_children
            if (c.child_by_field_name(_SyntaxField.DEFINITION) or c).type
            == _SyntaxNode.FUNCTION_DEFINITION
        ]
