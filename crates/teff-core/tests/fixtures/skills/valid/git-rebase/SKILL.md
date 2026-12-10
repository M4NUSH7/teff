---
name: git-rebase
description: >
  Use this skill when the work involves rebase, fixup or squash. It walks through reflog
  and cherry-pick, explains how upstream interacts with conflict-markers, and lists the
  usual mistakes around autosquash. Read it before touching rebase files, and again when a
  review mentions fixup. The steps are short and ordered. Each step names the command to
  run, the output to expect, and what to do when the output differs. Keep changes small,
  run the project's own checks after every step, and report anything unexpected instead of
  working around it. References beside this file hold longer examples and are read only
  when a step points to them.
hook: "Rewrite branch history safely with interactive rebase"
command: false
---
# Git Rebase

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: rebase status.
3. Make the smallest change that moves toward the goal, then check fixup again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting squash, changing reflog and cherry-pick in the same step, and skipping the final check.
