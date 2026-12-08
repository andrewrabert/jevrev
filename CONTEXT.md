# jevrev

jevrev is a code review CLI that checks code against rule sets.

## Language

**Change**:
A comparison between two git commits or tags: its src and its dst.

**Src**:
The source commit of a change; a diff's `a/` prefix.

**Dst**:
The destination commit of a change; a diff's `b/` prefix.

**Decision model**:
The model that answers a rule on a state with a probability; Jev is the decision model.
_Avoid_: jev model, model

**Agent**:
The model that verifies a review's findings: it reads the source and gives each finding a verdict.
_Avoid_: verifier, judge

**Agent model**:
Which model the agent is, named by its vendor and model.
_Avoid_: verify model, judging model
