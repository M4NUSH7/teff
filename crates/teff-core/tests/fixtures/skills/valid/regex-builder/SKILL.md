---
name: regex-builder
description: >
  Use this skill when the work involves regex, lookahead or capture-group. It walks
  through backreference and quantifier, explains how anchors interacts with alternation,
  and lists the usual mistakes around multiline. Read it before touching regex files, and
  again when a review mentions lookahead. The steps are short and ordered. Each step names
  the command to run, the output to expect, and what to do when the output differs. Keep
  changes small, run the project's own checks after every step, and report anything
  unexpected instead of working around it. References beside this file hold longer
  examples and are read only when a step points to them.
hook: "Build and test regular expressions step by step"
---
# Regex Builder

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: regex status.
3. Make the smallest change that moves toward the goal, then check lookahead again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting capture-group, changing backreference and quantifier in the same step, and skipping the final check.
