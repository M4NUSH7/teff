---
name: accessibility-audit
description: >
  Use this skill when the work involves accessibility, aria or screen-reader. It walks
  through contrast and tab-order, explains how focus-ring interacts with landmark, and
  lists the usual mistakes around alt-text. Read it before touching accessibility files,
  and again when a review mentions aria. The steps are short and ordered. Each step names
  the command to run, the output to expect, and what to do when the output differs. Keep
  changes small, run the project's own checks after every step, and report anything
  unexpected instead of working around it. References beside this file hold longer
  examples and are read only when a step points to them.
hook: "Audit pages for accessibility problems"
---
# Accessibility Audit

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: accessibility status.
3. Make the smallest change that moves toward the goal, then check aria again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting screen-reader, changing contrast and tab-order in the same step, and skipping the final check.
