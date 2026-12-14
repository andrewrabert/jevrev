# jevrev

A code review CLI that checks code against rule sets.

## crates
- `jevrev` is the CLI: it turns rule sets and code into questions, judges the findings, and prints or posts the review.
- `jevrev-typesafe` is jevrev's edge to the jev System One API: it asks jevrev's questions and returns typed answers, encapsulating the HTTP, wire format, request sizing, concurrency and retries.
- `jevrev-git` is jevrev's edge to git: it resolves revisions and reads commits, files and diffs, encapsulating gix and pack handling.
- `jevrev-github` is jevrev's edge to GitHub: it resolves repositories, commits and pull requests and submits reviews, encapsulating octocrab and the GitHub API.

## dev
- run `just ci` to check your changes.

## CONTEXT.md
@CONTEXT.md
