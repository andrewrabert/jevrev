# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

jev-lint is a CLI that runs jev over the change between two commits of a git directory and prints each finding as a line of JSON. It is strictly used as a CLI.

## Development Commands

Run development commands locally through the @justfile recipes: `just setup`, `just lint` and `just test`.

## Domain Glossary

- **change**: a comparison between two git commits/tags
  - **src**: the source commit, a diff's *a/* prefix
  - **dst**: the destination commit, a diff's *b/* prefix
- **angle**: what of a change a rule set judges, named in its `when.angle`
  - **content**: the code of each file the change touches
  - **surface**: the angle that judges a change's surface
- **surface**: the API objects a change adds or modifies in one language, each as its kind keyword and dotted path, such as `def pkg.mod.f`
- **rule set**: a YAML file of rules under a rules directory
  - **when**: the entries that select what the set reviews, each by angle, language, `matches` patterns on a file's path, and `exists` patterns some path of the source must match
  - **error threshold**: the probability at or above which an answer is a finding
- **rule**: what a rule set flags, with good and bad examples; its id is its rule set's file name and its position from 1, such as `text.yaml#1`
- **state**: what jev is asked about, one of:
  - **file**: a whole file of the change, at dst
  - **hunk**: one hunk of a file's diff
  - **hunks**: all of a file's changed hunks together
  - **language**: one range of a file that a language yields, that the change touches
  - **surface**: a change's surface in one language
- **question**: a rule as jev is asked it about a state, true when the state is what the rule flags; a rule two sets ask word for word is asked once
- **finding**: a question jev answers at or above its rule set's error threshold
- **check**: asking jev every question of each rule set that selects a state of a change, and printing each finding as a line of JSON; the `jev-lint check` subcommand
- **language**: what a file is written in, detected by its name, suffix or shebang, and named in a rule set's `when.language`; each language splits a file into the line ranges that are judged
