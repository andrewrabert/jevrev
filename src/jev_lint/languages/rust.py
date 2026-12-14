"""Rust, and the ranges its files are split into."""

import enum
from collections import abc

import tree_sitter
import tree_sitter_rust

import jev_lint.rules
from jev_lint.languages import base

_SYNTAX_PARSER = tree_sitter.Parser(
    tree_sitter.Language(tree_sitter_rust.language())
)


class _SyntaxNode(enum.StrEnum):
    """The types of tree-sitter-rust nodes the ranges depend on."""

    LINE_COMMENT = 'line_comment'
    BLOCK_COMMENT = 'block_comment'
    ATTRIBUTE_ITEM = 'attribute_item'
    INNER_ATTRIBUTE_ITEM = 'inner_attribute_item'
    USE_DECLARATION = 'use_declaration'
    EXTERN_CRATE_DECLARATION = 'extern_crate_declaration'
    EMPTY_STATEMENT = 'empty_statement'
    CONST_ITEM = 'const_item'
    STATIC_ITEM = 'static_item'
    MOD_ITEM = 'mod_item'
    IMPL_ITEM = 'impl_item'
    TRAIT_ITEM = 'trait_item'
    FUNCTION_ITEM = 'function_item'
    FUNCTION_SIGNATURE_ITEM = 'function_signature_item'


class _SyntaxField(enum.StrEnum):
    BODY = 'body'


# Siblings that belong to the item after them.
_LEADING = frozenset(
    {
        _SyntaxNode.LINE_COMMENT,
        _SyntaxNode.BLOCK_COMMENT,
        _SyntaxNode.ATTRIBUTE_ITEM,
    }
)

# Items with nothing for the rule set to judge.
_SKIPPED = _LEADING | {
    _SyntaxNode.USE_DECLARATION,
    _SyntaxNode.EXTERN_CRATE_DECLARATION,
    _SyntaxNode.INNER_ATTRIBUTE_ITEM,
    _SyntaxNode.EMPTY_STATEMENT,
}

_MERGEABLE = frozenset({_SyntaxNode.CONST_ITEM, _SyntaxNode.STATIC_ITEM})

_METHODS = frozenset(
    {_SyntaxNode.FUNCTION_ITEM, _SyntaxNode.FUNCTION_SIGNATURE_ITEM}
)


class Rust(base.Language):
    """Each top-level item is a range. Each item of an inline module is a
    range, and so is each method of an impl or trait. Adjacent consts and
    statics, with at most one blank line between them, are one range.
    Comments and attributes directly above an item are part of its range.
    Lines outside these ranges form ranges between them. No range reaches
    the `#[cfg(test)]` line or any line after it."""

    name = jev_lint.rules.Language.RUST
    suffixes = ('.rs',)
    test_marker = '#[cfg(test)]'
    leading_kinds = _LEADING

    @classmethod
    def _units(cls, text: str) -> abc.Iterable[base.Unit]:
        root = _SYNTAX_PARSER.parse(
            text.encode(errors='surrogateescape')
        ).root_node
        if root.has_error:
            raise base.ParseError('not valid Rust')
        return list(cls._item_units(root.named_children))

    @classmethod
    def _item_units(
        cls, nodes: abc.Iterable[tree_sitter.Node]
    ) -> abc.Iterator[base.Unit]:
        """Each item of nodes as a unit, an inline module's items and an
        impl's or trait's methods each apart."""
        for node in nodes:
            if node.type in _SKIPPED:
                continue
            parts = cls._parts(node)
            if parts is not None:
                yield from cls._item_units(parts)
                continue
            above = cls._leading(node)
            unit = base.MergeableUnit if node.type in _MERGEABLE else base.Unit
            yield unit(
                first=(above[0] if above else node).start_point[0],
                last=node.end_point[0],
            )

    @staticmethod
    def _parts(node: tree_sitter.Node) -> list[tree_sitter.Node] | None:
        """The items of node when it is an inline module, or its methods when
        it is an impl or trait that has some; else None, as node is one
        unit."""
        body = node.child_by_field_name(_SyntaxField.BODY)
        if body is None:
            return None
        if node.type == _SyntaxNode.MOD_ITEM:
            return body.named_children
        if node.type in (_SyntaxNode.IMPL_ITEM, _SyntaxNode.TRAIT_ITEM):
            return [
                c for c in body.named_children if c.type in _METHODS
            ] or None
        return None
