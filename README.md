# jev-lint

A CLI that runs jev over the change between two commits of a git directory and prints each finding as a line of JSON.

## Installation

```bash
uv tool install git+https://github.com/andrewrabert/jevrev@python
```

## Development

```shell
just setup       # sync the dependencies
just lint        # ruff format + ruff check --fix
just test        # coverage run + report
```

## Configuration

`jev-lint` is configured through environment variables (or the env file `JEV_LINT_ENV_FILE` names).

| Variable | Description | Default |
|---|---|---|
| `TYPESAFE_API_KEY` | API key for authenticating with Jev. **Required.** | — |
| `TYPESAFE_BASE_URL` | API root. | `https://api.typesafe.ai` |
| `TYPESAFE_DEFAULT_MODEL` | Jev model. | `jev-latest` |
| `TYPESAFE_TIMEOUT` | Seconds per request to Jev. | `90` |
| `JEV_LINT_RULES` | Directories of jev rule sets, separated by `:` as in `PATH`; replaces the packaged rules. | `src/jev_lint/rules/` |
| `JEV_LINT_CONCURRENCY` | Most jev requests a scan has in flight at once. | `1` |
| `JEV_LINT_CACHE` | Database file of the jev response cache; `--no-cache` turns it off. | `$XDG_CACHE_HOME/jev-lint/cache.sqlite`, else `~/.cache/jev-lint/cache.sqlite` |
| `JEV_LINT_ENV_FILE` | Path to a dotenv file to load settings from; a variable the environment sets wins over the file. | — |

Export settings in your shell profile (e.g. `~/.zshrc`):

```bash
export TYPESAFE_API_KEY=<your-app-token>
export TYPESAFE_BASE_URL=https://api.typesafe.ai
```

Or place them in a file and set `JEV_LINT_ENV_FILE=/path/to/env`:

```
TYPESAFE_API_KEY=<your-app-token>
TYPESAFE_BASE_URL=https://api.typesafe.ai
```

## `jev-lint`

```sh
jev-lint check DIR --diff RANGE [--angles ANGLE,...] [-o FILE]
jev-lint surface DIR [--diff RANGE] --language LANGUAGE
jev-lint docs [TOPIC]
```

`jev-lint docs` lists the reference topics, such as `states`, `rule-sets` and `languages`, and `jev-lint docs TOPIC` prints one.

`check` prints each finding of the change `--diff` gives, as git diff takes it (`A..B` or `A...B`), as a line of JSON, and its summary to stderr. `--angles` runs only the angles it lists, separated by commas, such as `--angles surface`; without it, every angle runs. Run `jev-lint check --help` for every option, the fields of each line, and the exit statuses.

`surface` prints only the change's surface in `--language`, the API objects it adds or modifies, one per line, without asking jev. Without `--diff`, it prints every API object of DIR's working tree, uncommitted changes included.

## jev

`jev-lint check DIR --diff A..B` judges the change of DIR from A to B from two angles. Its content angle judges it per hunk, per changed file's hunks, per whole file, and per item of a known language, reading each file at B. Its surface angle judges, once per language, the API objects the change adds or modifies, private ones included, one to a line. For Python, the objects are every definition under `src/` that griffe reads, each as its kind keyword (`def`, `class`, `attr`, `mod` or `type`), padded so the paths align, and its dotted path at B. Each module or class is followed by its members, grouped by kind (`mod`, `type`, `attr`, `class`, `def`) and in source order within a kind. Other languages have no surface yet.

The rule sets are every `*.yaml`, at any depth, under `src/jev_lint/rules/`, which ships in the `jev-lint` package, or under the directories `JEV_LINT_RULES` lists instead, separated by `:` as in `PATH`; `jev-lint` reads `JEV_LINT_RULES` from the environment or the env file `JEV_LINT_ENV_FILE` names. A set says what it covers under `description:`, holds its rules under `rules:`, and picks its files under `when:`:

```yaml
description: Python service standards.
error_threshold: 0.75   # an answer at or above this is a finding
when:
  - angle: [content]             # content, surface, or both; default [content]
    language: [python]           # the file's detected language: rust, python, sh, just or markdown
    matches: ["/src/"]           # gitignore(5) patterns, matched against the path from the top of the repo
    exists: ["/pyproject.toml"]  # gitignore(5) patterns that must each match a path of the repo
rules:
  - flags: ...         # the code the rule flags
    good: [...]        # code that follows the rule
    bad: [...]         # code that breaks it
```

An entry of `when` matches a file when every key it gives does, and the set reviews a file when any entry matches it. A set without `when` reviews nothing. An entry with `angle: [surface]` matches a language's surface when it names the language or no language, and its `matches` match one of the language's changed files or it gives none. A finding on a surface has no file or lines. A file's sets apply in path order, and a rule two sets both ask, word for word, is reported once, from the first. Each finding names its rule by set and position, such as `text.yaml#1`.
