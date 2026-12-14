"""What a scan reviews: the change, the paths it targets, and the rule sets
that can apply."""

import dataclasses
import pathlib
from collections import abc

import pathspec

import jev_lint.files
import jev_lint.git
import jev_lint.rule_sets


@dataclasses.dataclass(frozen=True)
class ScanContext:
    # The version the change is from.
    src: jev_lint.files.Files
    # The reviewed version, the change's.
    dst: jev_lint.files.Files
    diff: jev_lint.git.GitDiff
    # The subject of each of the change's commits, merges left out, oldest
    # first.
    commits: tuple[str, ...]
    # The paths of dst the scan targets.
    scope: frozenset[jev_lint.files.SourcePath]
    # Every rule set that can apply to dst, sorted by path.
    rule_sets: tuple[jev_lint.rule_sets.RuleSet, ...]

    @classmethod
    async def create(
        cls,
        rules: abc.Iterable[pathlib.Path],
        src: jev_lint.files.Files,
        dst: jev_lint.files.Files,
        diff: jev_lint.git.GitDiff,
        commits: abc.Iterable[str] = (),
        include: abc.Sequence[str] = (),
        exclude: abc.Sequence[str] = (),
    ) -> ScanContext:
        """The context of the change from src to dst, whose commits' subjects
        are commits, with the rule sets under each directory of rules. Its
        scope is the paths of dst an `include` pattern matches, or every one
        when there are none, and none an
        `exclude` pattern matches; both are gitignore patterns relative to
        dst. A rule set's `exists` still sees every path."""
        paths = await dst.paths()
        return cls(
            src=src,
            dst=dst,
            diff=diff,
            commits=tuple(commits),
            scope=cls.scope_of(paths, include=include, exclude=exclude),
            rule_sets=jev_lint.rule_sets.RuleSet.load(rules, paths),
        )

    @staticmethod
    def scope_of(
        paths: abc.Iterable[jev_lint.files.SourcePath],
        include: abc.Sequence[str] = (),
        exclude: abc.Sequence[str] = (),
    ) -> frozenset[jev_lint.files.SourcePath]:
        """The paths an `include` pattern matches, or every one when there
        are none, and none an `exclude` pattern matches; both are gitignore
        patterns relative to the source of paths."""
        included = pathspec.GitIgnoreSpec.from_lines(include)
        excluded = pathspec.GitIgnoreSpec.from_lines(exclude)
        return frozenset(
            path
            for path in paths
            if (not include or included.match_file(path))
            and not excluded.match_file(path)
        )
