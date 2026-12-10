---
name: css-grid
description: >
  Use this skill when the work involves css, grid-template or flexbox. It walks through
  media-query and gap, explains how minmax interacts with subgrid, and lists the usual
  mistakes around breakpoint. Read it before touching css files, and again when a review
  mentions grid-template. The steps are short and ordered. Each step names the command to
  run, the output to expect, and what to do when the output differs. Keep changes small,
  run the project's own checks after every step, and report anything unexpected instead of
  working around it. References beside this file hold longer examples and are read only
  when a step points to them.
hook: Lay out pages with CSS grid and responsive rules
---
# Css Grid

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: css status.
3. Make the smallest change that moves toward the goal, then check grid-template again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting flexbox, changing media-query and gap in the same step, and skipping the final check.
