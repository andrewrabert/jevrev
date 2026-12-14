# jevrev

jevrev reviews code against rules you write. It asks jev, a decision model, where the code breaks a rule. Each place jev reports is a finding. An agent, a second model that reads the source, then confirms or rejects each finding, and jevrev prints the confirmed ones.

> [!NOTE]
> jevrev is in active development. It is a rewrite of jev-lint, a Python CLI on the [`python`](https://github.com/andrewrabert/jevrev/tree/python) branch.

## Setup

```sh
just install
export TYPESAFE_API_KEY=...
export JEVREV_RULES=~/rules/python:~/rules/prose
```

`TYPESAFE_API_KEY` is the key of the TypeSafe API, which serves jev.

`JEVREV_RULES` lists directories of rule sets, separated by `:`. jevrev reads each directory and every directory below it. A rule set is a YAML file of rules, and each rule describes a defect with examples of code that has it and code that doesn't. A rule set's `when:` block names the files it applies to. See [example_rules](example_rules).

Scans also need an [agent model](#choose-the-agent-model), and `scan-github` needs a [GitHub token](#github).

## Run a scan

```sh
export JEVREV_AGENT_MODEL=anthropic/claude-opus-5-5 ANTHROPIC_API_KEY=...
jevrev scan src
```

jevrev asks jev about the code. The agent then reads whatever source it needs and gives each finding a verdict, confirmed or rejected, with a one-sentence reason. The agent can change only the verdicts.

jevrev prints each confirmed finding as `file:lines rule probability state`, with the rule's text on the next line. The probability is jev's estimate that the lines break the rule. The state is what jev was given:

| State | What jev was given |
|---|---|
| `file` | The whole file |
| `hunk` | One hunk of a change |
| `hunks` | All of a file's changed hunks |
| `language` | One range of the file, such as a function, parsed in one of the file's languages |

A summary and a count of verdicts end the output. The summary lists files skipped because they are not UTF-8 text.

jevrev exits 0 with no confirmed findings, 1 with confirmed findings, and 2 on error.

### Choose the agent model

`--agent-model` or `JEVREV_AGENT_MODEL` names the agent model as [rig](https://github.com/0xPlaygrounds/rig) does, `VENDOR/MODEL`, such as `anthropic/claude-opus-5-5`, `openai/gpt-5`, `ollama/qwen3:4b`, `llamacpp/qwen3` or `chatgpt/gpt-6.2-sol`. rig reads the key and base URL from the vendor's variables, such as `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENAI_BASE_URL` or `LLAMACPP_API_BASE_URL`, and a missing-key error names the variables it tried. A local model needs no key and need not be in rig's catalog.

`--skip-agent` asks no agent. jevrev reports every finding without a rejected verdict and treats them as confirmed for the exit status.

The `chatgpt` vendor uses a ChatGPT subscription through ChatGPT's private Codex backend, as Codex does. OpenAI does not document that backend for other programs and may change it. It authenticates with `CHATGPT_ACCESS_TOKEN` if set, otherwise with the sign-in from `jevrev auth login`:

```sh
jevrev auth login               # sign in, in the browser, or with --device-code from any device
jevrev auth list                # whether ChatGPT is signed in
jevrev auth logout              # revoke the sign-in and delete it
```

The sign-in is stored owner-readable in the user's config directory, such as `~/.config/jevrev/auth/chatgpt.json`, and refreshed as it is used.

## Resume or inspect a scan

Every scan saves its progress to a session and prints `session ID` on stderr before it starts. A session is a file in the user's data directory, such as `~/.local/share/jevrev/sessions/ID.redb`. It holds the command, flags and models (no keys), every rule set's text, the resolved commits, each jev answer, the findings, and each verdict.

```sh
jevrev resume --session ID
```

A resume continues a failed or stopped scan. It reuses the session's rule sets, source, decision model and `--include`/`--exclude` patterns, and asks jev only unanswered questions. It takes the agent model from flags or the environment, as a scan does, never from the session. It needs `TYPESAFE_API_KEY` while jev has questions left, the agent model's key, and a GitHub token until a `scan-github` session has fetched its commits. Resuming a `scan` of files on disk reads the files as they are now.

`jevrev sessions` lists sessions, oldest first, with id, start time, stage and command. `jevrev show --session ID` prints a session's findings like a scan does, including a running session's verdicts so far. jevrev never deletes sessions. Delete the file to remove one.

## Choose what to scan

| To review | Run |
|---|---|
| A file, or a directory's files, on disk | `scan PATH` |
| A git repository's files at a revision | `scan-git --rev REV` |
| The changes from REV to the files on disk, as `git diff REV` shows them | `scan-git --diff REV` |
| The changes from A to B | `scan-git --diff A..B` |
| The changes from merge-base(A, B) to B, as a pull request from B into A shows them | `scan-git --diff A...B` |
| A GitHub repo at the head of its default branch | `scan-github ORG/NAME` |
| A GitHub repo at a revision | `scan-github ORG/NAME --rev REV` |
| A GitHub repo's changes from A, or from merge-base(A, B), to B | `scan-github ORG/NAME --diff A..B` or `A...B` |
| A GitHub pull request's changes | `scan-github ORG/NAME --pr N` |

`scan-git` finds the repository from the current directory, or from `--repository DIR`, as git does. It scans the whole repository, and finding paths are relative to its top. Narrow it with `--include` and `--exclude`, such as `-i /crates/foo/`.

jevrev asks jev about each file that a rule set's `when` selects, in every state: the whole file, each changed hunk and all hunks together in a diff scan, and each language range. A diff scan includes only the ranges the diff touches.

Scans never write to the code they read. `scan-git` and `scan-github` read git objects into memory and never check out or run `git`. `scan-git --diff REV` snapshots the files on disk in memory, reading tracked files and untracked files that git does not ignore. Other git and GitHub scans read committed files only. The session keeps the commits.

`--checkout OUT` writes the scanned tree to OUT before asking jev, unfiltered by `--include`, `--exclude` or `when`. OUT must be empty or not exist, and is not a git repository.

## Reference

### Scan flags

| Flag | Environment variable | Purpose |
|---|---|---|
| `--rules DIR` | `JEVREV_RULES` | Directory of rule sets. Repeat for more. Replaces `JEVREV_RULES`. |
| `-i`/`--include PATTERN` | | Scan only matching files, in gitignore syntax. Repeatable. |
| `-e`/`--exclude PATTERN` | | Skip matching files. Repeatable. Overrides `--include`. |
| `--no-ignore` | | `scan` only. Also scan files that `.ignore`, `.gitignore`, `.git/info/exclude` or the global excludes file match. A single file path is always scanned. |
| `--show-selection` | | Print each file and the rule sets that select it, then exit. Needs no keys. Conflicts with `--checkout`. |
| `--exit-zero` | | Exit 0 even with confirmed findings. |
| `-q`/`--quiet` | | Print only the findings. |
| `--format` | | `text` (default), `json` (every finding with verdict and reason), or `md` (confirmed findings grouped by rule). |
| `--api-key` | `TYPESAFE_API_KEY` | TypeSafe API key. Required while jev has questions left. |
| `--base-url` | `TYPESAFE_BASE_URL` | TypeSafe API URL. |
| `--decision-model` | `TYPESAFE_DEFAULT_MODEL` | Decision model to ask. |
| `--timeout` | `TYPESAFE_TIMEOUT` | Seconds per request, 90 by default. `inf` for no limit. |
| `-c`/`--concurrency N` | `JEVREV_CONCURRENCY` | Maximum concurrent jev requests, 8 by default. |
| `--cache FILE` | `JEVREV_CACHE` | jev response cache shared by all sessions. Created if missing. |
| `--agent-model VENDOR/MODEL` | `JEVREV_AGENT_MODEL` | The agent model. Required without `--skip-agent`. |
| `--skip-agent` | | Ask no agent. Conflicts with `--agent-model`. |

`resume` takes the same flags except `--rules`, `--include`, `--exclude`, `--no-ignore`, `--show-selection` and `--decision-model`.

`--env-file` or `JEVREV_ENV_FILE` names a dotenv file for any of these variables and the agent vendor's. Flags override the environment, which overrides the file.

### GitHub

`scan-github` fetches each commit at depth 1 into memory, with no clone. jevrev connects to `--github-host` or `GITHUB_HOST` (default `github.com`) with the token in `--github-token` or `GITHUB_TOKEN`.

## Development

Run [just](https://github.com/casey/just) with no recipe to list recipes.

| Recipe | Purpose |
|---|---|
| `just ci` | Tests, clippy with warnings denied, `cargo fmt` check, and `Cargo.lock` check. Run before committing. |
| `just test` | Run the tests. |
| `just check` | `cargo check` all targets. |
| `just clippy` | Clippy with warnings denied. |
| `just fmt` | Format the code. |
| `just build` | Build jevrev. |
| `just run` | Run jevrev. |
| `just install` | `cargo install` jevrev from this checkout. |
| `just outdated` | Fail if a direct dependency is outdated. Needs `cargo-outdated`. |
| `just machete` | Fail if a dependency is unused. Needs `cargo-machete`. |
