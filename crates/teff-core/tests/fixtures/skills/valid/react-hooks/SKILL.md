---
name: react-hooks
description: >
  Use this skill when the work involves react, useeffect or usememo. It walks through
  rerender and context-provider, explains how suspense interacts with jsx, and lists the
  usual mistakes around reducer. Read it before touching react files, and again when a
  review mentions useeffect. It also covers how to recover when usememo goes wrong
  halfway, how to leave rerender in a state the next person can read, and which context-
  provider settings are safe to change without asking. The steps are short and ordered.
  Each step names the command to run, the output to expect, and what to do when the output
  differs. Keep changes small, run the project's own checks after every step, and report
  anything unexpected instead of working around it. References beside this file hold
  longer examples and are read only when a step points to them.
hook: "Use React hooks without stale closures or extra renders"
---
# React Hooks

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: react status.
3. Make the smallest change that moves toward the goal, then check useeffect again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting usememo, changing rerender and context-provider in the same step, and skipping the final check.
