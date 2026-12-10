---
name: snapshot-testing
description: >
  Use this skill when the work involves snapshot, golden-file or insta. It walks through
  approval and flaky-test, explains how fixture-update interacts with serialization, and
  lists the usual mistakes around normalizer. Read it before touching snapshot files, and
  again when a review mentions golden-file. The steps are short and ordered. Each step
  names the command to run, the output to expect, and what to do when the output differs.
  Keep changes small, run the project's own checks after every step, and report anything
  unexpected instead of working around it. References beside this file hold longer
  examples and are read only when a step points to them.
hook: Add snapshot tests and review their diffs
---
# Snapshot Testing

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: snapshot status.
3. Make the smallest change that moves toward the goal, then check golden-file again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting insta, changing approval and flaky-test in the same step, and skipping the final check.
