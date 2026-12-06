# jevrev

jevrev is a CLI that reviews code against rules you write and reports each place the code breaks one. It asks jev where the code breaks a rule, has a model confirm or reject each of jev's findings, and prints the confirmed ones.

## Setup

```sh
just install
export TYPESAFE_API_KEY=...
export JEVREV_RULES=~/rules/python:~/rules/prose
```

jevrev asks jev whether code breaks the rules in your rule sets. A rule set is a YAML file of rules, each describing a defect with examples of code that has it and code that doesn't. `JEVREV_RULES` lists directories of rule sets, separated by `:`. Each rule set has a `when:` block that names the files it applies to, so a scan of a whole repo checks each file only against the rule sets that match it. [example_rules](example_rules) holds examples.

A model judges jev's findings, unless `--skip-verify` is given; see [The model that judges the findings](#the-model-that-judges-the-findings). To scan GitHub, jevrev needs a GitHub token. See [GitHub](#github).

## Run a scan

```sh
export JEVREV_VERIFY_MODEL=anthropic/claude-opus-5-5 ANTHROPIC_API_KEY=...
jevrev scan src
```

A scan asks jev about the code, then has a model confirm or reject each of jev's findings, with one sentence why, reading the scanned source as it needs. The model can change nothing but the verdicts. jevrev prints only the confirmed findings, each on one line as `file:lines rule probability state`. The state is what of the file jev was given: `file`, the whole file; `hunk`, one hunk of a change; `hunks`, all of a file's changed hunks; or `language`, one range of the file that a language yields, such as a function. The probability is jev's estimate that the lines break the rule. The text of the rule follows on the next line, and the scan's summary and a count of the verdicts end the output. The summary names every file the scan left out because it is not UTF-8 text. Output is in color when stdout is a terminal. `--format json` prints the whole review instead, every finding with its verdict and reason, and `--format md` the confirmed findings as markdown, grouped by rule, each with its reason.

jevrev exits 0 with no confirmed findings, 1 with confirmed findings, and 2 on any error, so CI or a pre-commit hook can fail on them. `--exit-zero` makes it exit 0 even with confirmed findings.

### The model that judges the findings

`--verify-model` or `JEVREV_VERIFY_MODEL` names it as [rig](https://github.com/0xPlaygrounds/rig) does, `VENDOR/MODEL`: such as `anthropic/claude-opus-5-5`, `openai/gpt-5`, `ollama/qwen3:4b`, `llamacpp/qwen3` or `chatgpt/gpt-6.2-sol`. rig connects it, reading its key and base URL from its vendor's own variables, such as `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `OPENAI_BASE_URL`, or `LLAMACPP_API_BASE_URL`; a missing key names the variables it tried. A local server's model need not be in rig's catalog, and needs no key.

`--skip-verify` asks no model: the scan stops once jev has answered, and reports every finding that no verdict rejects, so each of jev's findings in a new scan. Such findings count as confirmed ones do for the exit status, and `--format md` lists them with no reason. It conflicts with `--verify-model`, and wins over `JEVREV_VERIFY_MODEL`.

`chatgpt` reaches the models of a ChatGPT subscription, as Codex reaches them, with `CHATGPT_ACCESS_TOKEN` when it is set, else with the sign-in of `jevrev auth login`. This uses ChatGPT's private Codex backend, which OpenAI does not document for other programs and may change.

```sh
jevrev auth login               # sign in, in the browser, or with --device-code from any device
jevrev auth list                # whether ChatGPT is signed in
jevrev auth logout              # revoke the sign-in and delete it
```

The sign-in is kept in jevrev's directory of the user's configuration directory, such as `~/.config/jevrev/auth/chatgpt.json`, readable by the owner alone, and is refreshed as it is used.

## Sessions

Every scan starts a session and prints its id on stderr, as `session ID`, before it does anything else. A session is a file in jevrev's directory of the user's data directory, such as `~/.local/share/jevrev/sessions/ID.redb`, and keeps each step of the scan as it is taken:

1. The command and its flags, the jev model, and the model that judges the findings. No key is kept.
2. The full text of every rule set, read once from `--rules` or `JEVREV_RULES`.
3. The scanned source as resolved: the commit ids a revision, a diff or a pull request named, and the commits themselves.
4. Each jev answer, as it arrives.
5. The findings, once jev has answered every question.
6. Each verdict and its reason, as the model gives it.

A scan that fails, or is stopped at any point, goes on where it stopped:

```sh
jevrev resume --session ID
```

A resume uses the session's rule sets, source, jev model and `--include` and `--exclude` patterns, and asks jev only the questions it has no answer to. It chooses the model that judges the findings afresh, from `--verify-model` or `JEVREV_VERIFY_MODEL`, or none with `--skip-verify`, as a scan does; the session records the model each run used, but a resume never reuses it. It needs the keys again: `TYPESAFE_API_KEY` while jev has questions left, the model's key, and a GitHub token while a `scan-github` session has not fetched its commits. A `scan` of files on disk reads them again, as they are then.

`jevrev sessions` lists the sessions, oldest first: each one's id, start, stage and command. `jevrev show --session ID` prints a session's findings as a scan does, with `--format`; while findings still wait for a verdict, it shows the verdicts given so far, and for a session last run with `--skip-verify` also the findings without a verdict. A session can be listed and shown while it runs. jevrev never deletes a session; to remove one, delete its file.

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

`scan-git` finds the git repository from the current directory, walking up through its parents as git does; `--repository DIR` finds it from DIR instead. Either way it scans the whole repository, and findings are relative to its top. To scan part of it, use `--include` and `--exclude`, such as `-i /crates/foo/`.

A rule set's `when` selects the files it reviews. Each selected file is reviewed whole. A diff scan also reviews each changed hunk, and all of a changed file's hunks together. Each of the file's languages also yields its ranges, such as each function: every range, or in a diff scan only the ranges the diff touches. A file that a language cannot parse gets no ranges in it. Every rule set that selects a file is asked about all of its states; `when` only selects files.

No scan writes to the code it reads. `scan-git` and `scan-github` read the code they scan as git objects held in memory, neither checking anything out nor running `git`. `scan-git` packs the commits it scans from the git repository; with `--diff REV`, it also packs a snapshot of the files on disk, whose blobs and trees exist only in memory. `scan-github` fetches the commits it scans. Either scan keeps the pack in its session.

`--checkout OUT` on `scan-git` or `scan-github` also writes the tree the scan reviews into OUT, before jev is asked anything: every file, symlink and directory of REV, of B, of the pull request's head, or of the snapshot of the files on disk, regardless of `--include`, `--exclude` and `when`. OUT is not a git repository. It must be an empty directory or not exist yet.

`scan-git --diff REV` takes the files on disk as git does: every tracked file, and the untracked files that the repository's `.gitignore` files, `.git/info/exclude` and the `core.excludesFile` of your git configuration leave in. Every other `scan-git` scan, and every `scan-github` scan, reads committed files only, so no ignore rules apply to it.

## Reference

### Scan flags

| Flag | Environment variable | Purpose |
|---|---|---|
| `--rules DIR` | `JEVREV_RULES` | Directory of rule sets. Repeat for more. Any `--rules` replaces `JEVREV_RULES`. |
| `-i`/`--include PATTERN` | | Scan only files PATTERN matches, in gitignore syntax. Repeat for more. |
| `-e`/`--exclude PATTERN` | | Leave out files PATTERN matches. Repeat for more. Wins over `--include`. |
| `--no-ignore` | | `scan` only. Also scan files that `.ignore` files match, and inside a git repository files that its `.gitignore` files, `.git/info/exclude` or the global excludes file match. `scan` given a single file scans it regardless. |
| `--show-selection` | | Print each file the scan would review and the rule sets that select it, and exit. Starts no session and asks neither jev nor the model, so it needs no keys. Conflicts with `--checkout`. |
| `--exit-zero` | | Exit 0 even with confirmed findings. |
| `-q`/`--quiet` | | Print the findings and nothing else. |
| `--format` | | `text`, the confirmed findings [default]; `json`, the whole review; or `md`, the confirmed findings as markdown. |
| `--api-key` | `TYPESAFE_API_KEY` | TypeSafe API key. Required. |
| `--base-url` | `TYPESAFE_BASE_URL` | TypeSafe API URL. |
| `--model` | `TYPESAFE_DEFAULT_MODEL` | Jev model to ask. |
| `--timeout` | `TYPESAFE_TIMEOUT` | Seconds each connection and read may take, 90 by default. `inf` means no limit. |
| `-c`/`--concurrency N` | `JEVREV_CONCURRENCY` | Most jev requests in flight at once, 8 by default. |
| `--cache` | `JEVREV_CACHE` | A jev response cache shared by every session. Each session keeps its own answers regardless. |
| `--verify-model VENDOR/MODEL` | `JEVREV_VERIFY_MODEL` | The model that judges the findings. Required without `--skip-verify`. See [The model that judges the findings](#the-model-that-judges-the-findings). |
| `--skip-verify` | | Ask no model to judge the findings, and report every finding no verdict rejects. Conflicts with `--verify-model`. |

`resume` takes `--api-key`, `--base-url`, `--timeout`, `--concurrency`, `--cache`, `--exit-zero`, `--quiet`, `--format`, `--verify-model` and `--skip-verify`, and reads the same variables a scan does.

`--env-file` or `JEVREV_ENV_FILE` names a dotenv file of the variables above, and of the model's, such as `ANTHROPIC_API_KEY`. A flag wins over the environment, and a variable set in the environment wins over the file.

### GitHub

`scan-github` fetches the commits it scans from GitHub, each at depth 1 so with none of its history, and holds them in memory; it needs no `git` and no clone. It keeps them in its session, so a resume fetches nothing once they are fetched.

jevrev reaches GitHub on the host `--github-host` or `GITHUB_HOST` names, or `github.com` when neither is set, with the token in `--github-token` or `GITHUB_TOKEN`. A session records its host.

## Development

Development tasks run through [just](https://github.com/casey/just). `just` with no recipe lists them.

| Recipe | Purpose |
|---|---|
| `just ci` | Run the tests, clippy with warnings denied, the `cargo fmt` check, and check that `Cargo.lock` is up to date. Run it before you commit. |
| `just test` | Run the tests. |
| `just check` | Run `cargo check` on all targets. |
| `just clippy` | Run clippy with warnings denied. |
| `just fmt` | Format the code. |
| `just build` | Build jevrev. |
| `just run` | Run jevrev. |
| `just install` | Install jevrev from this checkout with `cargo install`. |
| `just outdated` | Fail if a direct dependency is outdated. Requires `cargo-outdated`. |
