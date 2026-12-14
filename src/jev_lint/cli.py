"""Run jev over the change between two commits of a git directory and print
each finding as a line of JSON."""

import asyncio
import contextlib
import dataclasses
import enum
import inspect
import json
import logging
import pathlib
import sys
import textwrap
import traceback
import typing as t
from collections import abc

import pydantic
import pydantic_settings

import jev_lint.angles.surface
import jev_lint.git
import jev_lint.jev
import jev_lint.languages
import jev_lint.rule_sets
import jev_lint.rules
import jev_lint.scan
import jev_lint.scan_context
import jev_lint.settings

_JEV_SCAN_TIMEOUT = 600

_EXIT_CLEAN = 0
_EXIT_FINDINGS = 1
_EXIT_ERROR = 2

_TRACE_LEVEL = 5
logging.addLevelName(_TRACE_LEVEL, 'TRACE')
logging.addLevelName(logging.WARNING, 'WARN')

# The variable each setting is read from, by setting name, such as
# JEV_LINT_RULES for rules.
_ENV = {
    name: field.validation_alias
    for name, field in jev_lint.settings.Settings.model_fields.items()
}


class UserError(Exception):
    pass


class LogLevel(enum.StrEnum):
    ERROR = 'error'
    WARN = 'warn'
    INFO = 'info'
    DEBUG = 'debug'
    TRACE = 'trace'

    @property
    def level(self) -> int:
        return {
            LogLevel.ERROR: logging.ERROR,
            LogLevel.WARN: logging.WARNING,
            LogLevel.INFO: logging.INFO,
            LogLevel.DEBUG: logging.DEBUG,
            LogLevel.TRACE: _TRACE_LEVEL,
        }[self]


@dataclasses.dataclass(frozen=True)
class _Range:
    """A change as git diff takes it: A..B, from A to B, or A...B, from
    merge-base(A, B) to B; an empty side is HEAD."""

    src: str
    dst: str
    # Whether the change is from merge-base(src, dst), not src.
    merge_base: bool

    @classmethod
    def parse(cls, value: str) -> _Range:
        for separator, merge_base in (('...', True), ('..', False)):
            if separator in value:
                src, _, dst = value.partition(separator)
                return cls(
                    src=src or 'HEAD', dst=dst or 'HEAD', merge_base=merge_base
                )
        raise ValueError(
            f'{json.dumps(value)} is no range: give A..B or A...B'
        )

    @classmethod
    def validate(cls, value: str) -> str:
        """value, once parse takes it."""
        cls.parse(value)
        return value


# A change as --diff gives it, which _Range.parse takes.
_RangeArgument = t.Annotated[str, pydantic.AfterValidator(_Range.validate)]


def _rules(
    args: Check, settings: jev_lint.settings.Settings
) -> list[pathlib.Path]:
    """--rules, or JEV_LINT_RULES when no --rules is given, or the package's
    own rules when neither is."""
    rules = args.rules
    if rules is None:
        rules = settings.rules
    if not rules:
        raise UserError(f'Give --rules or set {_ENV["rules"]}.')
    return rules


def _jev_client(
    args: Check,
    settings: jev_lint.settings.Settings,
    cache: jev_lint.jev.Cache | None = None,
) -> jev_lint.jev.Client:
    """A client from the TypeSafe flags, each falling back to its setting,
    answering from cache when it is given."""
    api_key = args.api_key or settings.api_key
    if api_key is None:
        raise UserError(f'Give --api-key or set {_ENV["api_key"]}.')
    return jev_lint.jev.Client(
        api_key=api_key,
        base_url=args.base_url or settings.base_url,
        timeout=args.timeout or settings.timeout,
        model=args.model or settings.default_model,
        concurrency=args.concurrency or settings.concurrency,
        cache=cache,
    )


@contextlib.contextmanager
def _open_cache(
    args: Check, settings: jev_lint.settings.Settings
) -> abc.Generator[jev_lint.jev.Cache | None]:
    """The cache in --cache, else JEV_LINT_CACHE, else the default; None with
    --no-cache."""
    if args.no_cache:
        yield None
        return
    with jev_lint.jev.Cache(args.cache or settings.cache) as cache:
        yield cache


def _local_dir(path: pathlib.Path) -> pathlib.Path:
    root = path.resolve()
    if not root.is_dir():
        raise UserError(f'{path} is not a directory')
    return root


async def _commits(
    git: jev_lint.git.Git, repository: jev_lint.git.GitRepository, diff: _Range
) -> tuple[jev_lint.git.GitCommitId, jev_lint.git.GitCommitId]:
    """The src and dst commits of diff."""
    git_src_commit = await git.commit(repository, diff.src)
    git_dst_commit = await git.commit(repository, diff.dst)
    if diff.merge_base:
        git_src_commit = await git.merge_base(
            repository, git_src_commit, git_dst_commit
        )
    return git_src_commit, git_dst_commit


def _write_surface(objects: abc.Sequence[str]) -> None:
    """Print objects one per line."""
    sys.stdout.write(''.join(line + '\n' for line in objects))


async def _surface(args: Surface) -> int:
    """Print the API objects the change of DIR in --diff adds or modifies
    in --language, or without --diff every one in DIR's working tree,
    uncommitted changes included, without asking jev."""
    root = _local_dir(args.dir)
    git = jev_lint.git.Git()
    repository = await git.repository(root)
    change = args.change
    if change is None:
        files = git.working_tree_files(repository)
        objects = await jev_lint.angles.surface.api(
            args.language,
            files,
            jev_lint.scan_context.ScanContext.scope_of(
                await files.paths(), include=args.include, exclude=args.exclude
            ),
        )
        _write_surface(objects)
        return _EXIT_CLEAN
    git_src_commit, git_dst_commit = await _commits(git, repository, change)
    commits = await git.subjects(repository, git_src_commit, git_dst_commit)
    context = await jev_lint.scan_context.ScanContext.create(
        [],
        src=git.commit_files(repository, git_src_commit),
        dst=git.commit_files(repository, git_dst_commit),
        diff=await git.diff(
            repository,
            git_src_commit=git_src_commit,
            git_dst_commit=git_dst_commit,
            context=jev_lint.scan.Scan.DIFF_CONTEXT,
            inter_hunk_context=0,
        ),
        commits=commits,
        include=args.include,
        exclude=args.exclude,
    )
    objects = await jev_lint.angles.surface.Surface(context).objects(
        args.language
    )
    _write_surface(objects)
    return _EXIT_CLEAN


async def _check(args: Check, settings: jev_lint.settings.Settings) -> int:
    """Review the change of DIR in --diff, each resolved to a commit
    before jev runs. Never writes to DIR, its repository or its HEAD."""
    rules = _rules(args, settings)
    _jev_client(args, settings)
    root = _local_dir(args.dir)
    git = jev_lint.git.Git()
    repository = await git.repository(root)
    git_src_commit, git_dst_commit = await _commits(
        git, repository, args.change
    )
    diff = await git.diff(
        repository,
        git_src_commit=git_src_commit,
        git_dst_commit=git_dst_commit,
        context=jev_lint.scan.Scan.DIFF_CONTEXT,
        inter_hunk_context=0,
    )
    try:
        context = await jev_lint.scan_context.ScanContext.create(
            rules,
            src=git.commit_files(repository, git_src_commit),
            dst=git.commit_files(repository, git_dst_commit),
            diff=diff,
            commits=await git.subjects(
                repository, git_src_commit, git_dst_commit
            ),
            include=args.include,
            exclude=args.exclude,
        )
    except jev_lint.rule_sets.UserError as e:
        raise UserError(f'jev-scan: {e}') from e
    with _open_cache(args, settings) as cache:
        found, summary = await _run_jev_scan(
            context,
            client=_jev_client(args, settings, cache),
            angles=args.angles,
        )
    lines = ''.join(f.json_line() + '\n' for f in found)
    if args.output is not None:
        args.output.write_text(lines, encoding='utf-8')
    sys.stdout.write(lines)
    print(summary, file=sys.stderr)
    if found and not args.exit_zero:
        return _EXIT_FINDINGS
    return _EXIT_CLEAN


async def _run_jev_scan(
    context: jev_lint.scan_context.ScanContext,
    client: jev_lint.jev.Client,
    angles: abc.Collection[jev_lint.rules.Angle] = tuple(jev_lint.rules.Angle),
) -> tuple[list[jev_lint.scan.Finding], str]:
    """Run jev-scan on context's states of angles: its findings, and its
    summary line. Fails if any jev request fails."""
    try:
        async with asyncio.timeout(_JEV_SCAN_TIMEOUT):
            scan = await jev_lint.scan.Scan.collect(context, angles)
            result = await scan.review(client)
    except TimeoutError:
        raise UserError(
            f'jev-scan ran longer than {_JEV_SCAN_TIMEOUT} seconds'
        ) from None
    except ExceptionGroup as group:
        raise UserError(
            f'jev-scan: {group.message}:\n'
            + '\n'.join(map(str, group.exceptions))
        ) from group
    return result.findings, result.summary()


_HELP_EPILOG = f"""\
fields of each line:
  file         the finding's file, as a path from the top of DIR's
               repository, or null for a surface state
  start, end   the finding's first and last lines, at B of --diff; null on
               a surface
  rule         the rule's id: its rule set's file name and its position in
               it, from 1, such as text.yaml#1
  probability  how likely jev judges the rule broken, from 0 to 1, rounded
               to 2 places
  flags        what the rule flags, as its rule set states it
  bad          the rule's bad examples, of code that breaks it, joined by
               spaces
  good         the rule's good examples, of code that follows it, joined by
               spaces
  state        the kind of state jev judged, one of file, hunk, hunks,
               language or surface, which `jev-lint docs states` describes

stderr holds log lines, each written as LEVEL message, and then a summary \
line such as "12 states reviewed, 3 findings". check skips a request that is \
too large for jev's context window and logs a warning that names the rule and \
the state. A scan fails after it runs {_JEV_SCAN_TIMEOUT // 60} minutes, or \
when any request to jev fails.

exit status:
  0  no findings, or --exit-zero
  1  findings
  2  any error, with a line on stderr that starts "error: " and no
     findings on stdout

environment:
  Every [env: NAME] a flag shows is read when the flag is not given.
  --env-file or {jev_lint.settings.ENV_FILE} names a dotenv file of \
those variables; a
  variable the environment sets wins over the file. A missing, unreadable or
  malformed file is an error."""


_DIFF_HELP = (
    'The change, as git diff takes it. A..B is the change from commit A to '
    'B, and A...B is the change from merge-base(A, B) to B. Each side is a '
    'revision that git rev-parse resolves to a commit, and an empty side is '
    'HEAD. The files at B are the ones scanned'
)


class _GitDirectoryCommand(pydantic.BaseModel):
    """A command on a directory in a git repository: the directory, the
    files of it to scan, the log level and the env file."""

    dir: pydantic_settings.CliPositionalArg[pathlib.Path] = pydantic.Field(
        description='Directory in a git repository. It only names the '
        'repository, and every path that jev-lint prints or matches is from '
        "the repository's top"
    )
    env_file: pathlib.Path | None = pydantic.Field(
        None,
        description='Dotenv file of the variables the flags read [env: '
        f'{jev_lint.settings.ENV_FILE}]',
    )
    log_level: LogLevel = pydantic.Field(
        LogLevel.WARN,
        description='Least severe level of the log written to stderr: '
        + ', '.join(LogLevel),
    )
    include: list[str] = pydantic.Field(
        default_factory=list,
        validation_alias=pydantic.AliasChoices('i', 'include'),
        description='Scan only the files that PATTERN matches. PATTERN is in '
        "gitignore syntax and matches paths from the top of DIR's "
        'repository. Repeat for more patterns, any of which may match',
    )
    exclude: list[str] = pydantic.Field(
        default_factory=list,
        validation_alias=pydantic.AliasChoices('e', 'exclude'),
        description='Leave out the files that PATTERN matches, in the same '
        'syntax as --include. Repeat for more patterns. --exclude wins over '
        '--include',
    )

    def configure(self) -> None:
        """Log to stderr at --log-level."""
        logging.basicConfig(
            stream=sys.stderr,
            level=self.log_level.level,
            format='%(levelname)s %(message)s',
        )


class Check(_GitDirectoryCommand):
    model_config = pydantic.ConfigDict(
        json_schema_extra={
            'description': 'Run jev over the change of a git directory from '
            'one commit to another, and print each finding as a line of '
            'JSON.\n\n'
            "check reads every file at B, the change's destination commit, "
            "from git's\nobject store and never from the working tree. "
            'Uncommitted changes are not\npart of the change, and check '
            'never writes to the repository. It scans only\nthe files the '
            'change touches. It skips symlinks, submodules, files that '
            'are\nnot UTF-8, and files that no rule set, a YAML file of '
            'rules under --rules,\nselects. `jev-lint docs` lists the '
            'reference topics, which describe the states\njev judges and how '
            'rule sets select files.\n\n'
            f'{_HELP_EPILOG}'
        }
    )

    diff: _RangeArgument = pydantic.Field(description=_DIFF_HELP)
    rules: list[pathlib.Path] | None = pydantic.Field(
        None,
        description='Directory of rule sets. Every *.yaml file under it is a '
        'rule set, and `jev-lint docs rule-sets` describes the format. Repeat '
        f'for more directories. --rules replaces {_ENV["rules"]}, a list '
        "of directories in the system's path-list syntax [env: "
        f"{_ENV['rules']}, else the package's own rules]",
    )
    api_key: jev_lint.jev.ApiKey | None = pydantic.Field(
        None, description=f'TypeSafe API key [env: {_ENV["api_key"]}]'
    )
    base_url: jev_lint.jev.TypesafeUrl | None = pydantic.Field(
        None,
        description='TypeSafe API base URL, an http or https URL '
        f'[env: {_ENV["base_url"]}, else '
        f'{jev_lint.jev.Client.DEFAULT_BASE_URL}]',
    )
    model: jev_lint.jev.Model | None = pydantic.Field(
        None,
        description='Jev model to ask [env: '
        f'{_ENV["default_model"]}, else '
        f'{jev_lint.jev.Client.DEFAULT_MODEL}]',
    )
    timeout: pydantic.PositiveFloat | None = pydantic.Field(
        None,
        description='Seconds each connection and read to the TypeSafe API '
        f'may take; inf for no limit [env: {_ENV["timeout"]}, else '
        f'{jev_lint.settings.Settings.model_fields["timeout"].default:g}]',
    )
    concurrency: pydantic.PositiveInt | None = pydantic.Field(
        None,
        validation_alias=pydantic.AliasChoices('c', 'concurrency'),
        description='Most jev requests in flight at once [env: '
        f'{_ENV["concurrency"]}, else '
        f'{jev_lint.settings.Settings.model_fields["concurrency"].default}]',
    )
    cache: jev_lint.settings.NonEmptyPath | None = pydantic.Field(
        None,
        description="SQLite file of jev's answers, created as needed. Each "
        'answer is stored under its base URL, model, state and rule. A later '
        'scan that asks the same rule about the same state reads the stored '
        f'answer instead of asking jev [env: {_ENV["cache"]}, else '
        '$XDG_CACHE_HOME/jev-lint/cache.sqlite, or '
        '~/.cache/jev-lint/cache.sqlite]',
    )
    no_cache: pydantic_settings.CliToggleFlag[bool] = pydantic.Field(
        False, description='Neither read nor write the cache'
    )
    output: jev_lint.settings.NonEmptyPath | None = pydantic.Field(
        None,
        validation_alias=pydantic.AliasChoices('o', 'output'),
        description="Also write the findings' JSON lines to FILE, "
        'replacing it',
    )
    exit_zero: pydantic_settings.CliToggleFlag[bool] = pydantic.Field(
        False, description='Exit 0 even when the scan has findings'
    )
    angles: t.Annotated[
        list[jev_lint.rules.Angle], pydantic.Field(min_length=1)
    ] = pydantic.Field(
        default_factory=lambda: list(jev_lint.rules.Angle),
        description='The angles to run, separated by commas: '
        + ', '.join(jev_lint.rules.Angle)
        + '; repeat for more [default: every angle]',
    )

    @property
    def change(self) -> _Range:
        return _Range.parse(self.diff)

    async def cli_cmd(self) -> None:
        self.configure()
        sys.exit(
            await _check(self, jev_lint.settings.Settings.load(self.env_file))
        )


def _surface_language(
    value: jev_lint.rules.Language,
) -> jev_lint.rules.Language:
    if value not in jev_lint.angles.surface.Surface.languages:
        raise ValueError(f'{value} has no surface')
    return value


class Surface(_GitDirectoryCommand):
    """Print the API objects that the change --diff gives adds or modifies in
    --language, one per line. These objects are the change's surface, the
    same text that check gives jev as a surface state. Without --diff, print
    every API object in the working tree of DIR's repository, uncommitted
    changes included. surface does not ask jev, and it exits 0.

    Each Python line is a kind keyword (mod, type, attr, class or def),
    padded so the paths align, and then the object's dotted path:

      mod   jev_lint.angles.base
      class jev_lint.angles.base.Angle
      def   jev_lint.angles.base.Angle.__init__

    The API objects are the definitions in the top-level modules and packages
    directly in src/, private ones included. A directory is a package only
    when it has an __init__.py. A name that a module only imports is not an
    API object. Each module or class is followed by its members, grouped by
    kind. Submodules are in name order, and other members are in source
    order.

    A change modifies an object when it changes the object's kind, a
    function's type parameters, parameters or return annotation, a class's
    type parameters or bases, an attribute's annotation, or a type alias's
    type parameters or value. A change to only a body, a docstring or a
    decorator modifies no object."""

    diff: _RangeArgument | None = pydantic.Field(
        None,
        description=_DIFF_HELP + '. Without --diff, surface prints every API '
        "object in the working tree of DIR's repository, uncommitted changes "
        'included',
    )
    language: t.Annotated[
        jev_lint.rules.Language, pydantic.AfterValidator(_surface_language)
    ] = pydantic.Field(
        validation_alias=pydantic.AliasChoices('l', 'language'),
        description='The language whose surface to print: '
        + ', '.join(sorted(jev_lint.angles.surface.Surface.languages)),
    )

    @property
    def change(self) -> _Range | None:
        return None if self.diff is None else _Range.parse(self.diff)

    async def cli_cmd(self) -> None:
        self.configure()
        sys.exit(await _surface(self))


class Topic(enum.StrEnum):
    """A subject of the reference that no command's --help covers."""

    STATES = 'states'
    RULE_SETS = 'rule-sets'
    LANGUAGES = 'languages'

    @property
    def summary(self) -> str:
        match self:
            case Topic.STATES:
                return 'what jev is given, and the angles that give it'
            case Topic.RULE_SETS:
                return (
                    'where rule sets are found, what they select, and their '
                    'schema'
                )
            case Topic.LANGUAGES:
                return "how a file's language is detected, and its ranges"

    def text(self) -> str:
        match self:
            case Topic.STATES:
                return _STATES_HELP
            case Topic.RULE_SETS:
                schema = json.dumps(
                    jev_lint.rules.RuleSet.model_json_schema(), indent=2
                )
                return (
                    f'{_RULE_SETS_HELP}\n'
                    'schema:\n'
                    '  The JSON Schema of a rule set. A key that the schema '
                    'does not list is an\n  error.\n\n'
                    f'{textwrap.indent(schema, "  ")}\n'
                )
            case Topic.LANGUAGES:
                lines = [_LANGUAGES_HELP]
                for language in jev_lint.languages.LANGUAGES:
                    names = [f'*{s}' for s in language.suffixes]
                    names += language.file_names
                    lines.append(language.name)
                    if names:
                        lines.append(f'  files       {", ".join(names)}')
                    lines.extend(
                        f'  first line  {pattern.pattern}'
                        for pattern in language.shebangs
                    )
                    lines.append(
                        textwrap.fill(
                            inspect.getdoc(language) or '',
                            width=79,
                            initial_indent='  ranges      ',
                            subsequent_indent=' ' * 14,
                        )
                    )
                return '\n'.join(lines) + '\n'


_STATES_HELP = f"""\
A state is one piece of a change that jev judges, and the state field of a
finding names its kind. B is the change's destination commit, the B of --diff
A..B. check asks each rule that a rule set selects about each state of a file,
so one rule can have several findings on the same lines.

  file      The whole file at B. Its start and end are line 1 and the file's
            last line.
  hunk      One hunk of the file's diff, with \
{jev_lint.scan.Scan.DIFF_CONTEXT} lines of context. jev
            judges only the added lines. Its start and end span the hunk's
            lines at B, context included.
  hunks     Every hunk of the file's diff. jev judges only the added lines.
            Its start and end are the first hunk's first line and the last
            hunk's last line.
  language  One range of the file at B, such as a definition, that the file's
            language yields and that the change touches. The file must parse
            in its language. `jev-lint docs languages` describes the ranges.
  surface   The API objects that the change adds or modifies in one language,
            as `jev-lint surface` prints them. Its file, start and end are
            null.

check leaves out a file or hunks finding when the same rule has a hunk or
language finding in that file, because that finding names the lines.

angles:
  An angle is what of a change a rule set judges, and a rule set names its
  angles in when.angle. check --angles runs only the angles it lists, and
  without --angles every angle runs.

  content  The code of each file the change touches, as file, hunk, hunks and
           language states.
  surface  The change's surface, as one surface state per language that has a
           surface.
"""

_RULE_SETS_HELP = f"""\
A rule set is a YAML file of rules that jev is asked about. The rule sets are
every *.yaml file, at any depth, under the rules directories. The rules
directories are those --rules gives, else those {_ENV['rules']} lists, else the
package's own, {jev_lint.settings.RULES}.
A {_ENV['rules']} that is set but lists no directory is an error.

example:
  description: Python service standards.
  error_threshold: 0.75
  when:
    - angle: [content]
      language: [python]
      matches: ["/src/"]
      exists: ["/pyproject.toml"]
  rules:
    - flags: ...
      good: [...]
      bad: [...]

when:
  A set reviews a file when any entry of its when matches the file. A set with
  no when, or with no rules, reviews nothing. An entry matches when every key
  it gives matches, and a key it leaves out matches everything. An entry whose
  angle is surface matches a language's surface when it names that language or
  no language, and when one of its matches patterns matches a changed file of
  that language or it has no matches. exists sees every path of the repository
  at B, the change's destination commit, whatever -i and -e say.
  `jev-lint docs languages` lists the languages.

rules:
  A rule's id is its set's file name and its position in the set, counted from
  1, such as text.yaml#1. The id names no directory. When two sets hold rules
  with the same flags, word for word, check asks the rule once and reports it
  from the first set. Sets are ordered by rules directory, in the order the
  directories are given, then by path within a directory.
"""

_LANGUAGES_HELP = """\
jev-lint detects a file's language by the file's name, its suffix or its first
line, and a rule set's when.language names languages. A file is in a language
when its name or suffix is under files, or its first line matches a pattern
under first line. The file's language splits it into the line ranges that
language states hold.
"""


class Docs(pydantic.BaseModel):
    """Print one topic of jev-lint's reference, or list the topics when none
    is given. `jev-lint COMMAND --help` describes each command's options,
    output and exit statuses."""

    topic: pydantic_settings.CliPositionalArg[Topic | None] = pydantic.Field(
        None, description='The topic to print, one of ' + ', '.join(Topic)
    )

    def cli_cmd(self) -> None:
        if self.topic is not None:
            sys.stdout.write(self.topic.text())
            return
        width = max(map(len, Topic))
        sys.stdout.write(
            'topics, each printed by `jev-lint docs TOPIC`:\n'
            + ''.join(
                f'  {topic:<{width}}  {topic.summary}\n' for topic in Topic
            )
        )


class JevLint(pydantic.BaseModel):
    """Run jev over the change of a git directory from one commit to
    another."""

    check: pydantic_settings.CliSubCommand[Check] = pydantic.Field(
        description='Print each finding of the change as a line of JSON'
    )
    surface: pydantic_settings.CliSubCommand[Surface] = pydantic.Field(
        description="Print the change's surface in a language"
    )
    docs: pydantic_settings.CliSubCommand[Docs] = pydantic.Field(
        description='Print a topic of the reference, or list the topics'
    )

    def cli_cmd(self) -> None:
        # Without cli_exit_on_error=False, a missing subcommand is a
        # SystemExit of its message, which exits 1, the status of findings.
        try:
            pydantic_settings.CliApp.run_subcommand(
                self, cli_exit_on_error=False
            )
        except pydantic_settings.SettingsError as e:
            raise UserError(str(e)) from e


def cli() -> t.NoReturn:
    try:
        pydantic_settings.CliApp.run(JevLint)
    except (
        pydantic.ValidationError,
        UserError,
        jev_lint.settings.UserError,
        jev_lint.jev.CacheError,
        jev_lint.git.GitError,
        OSError,
    ) as e:
        print(f'error: {e}', file=sys.stderr)
        sys.exit(_EXIT_ERROR)
    except Exception:  # noqa: BLE001
        traceback.print_exc()
        sys.exit(_EXIT_ERROR)
    sys.exit(_EXIT_CLEAN)


if __name__ == '__main__':
    cli()
