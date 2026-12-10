---
name: sqlite-fts
description: >
  Use this skill when the work involves sqlite, fts5 or bm25. It walks through tokenizer
  and virtual-table, explains how wal-mode interacts with snippet, and lists the usual
  mistakes around rowid. Read it before touching sqlite files, and again when a review
  mentions fts5. It also covers how to recover when bm25 goes wrong halfway, how to leave
  tokenizer in a state the next person can read, and which virtual-table settings are safe
  to change without asking. The steps are short and ordered. Each step names the command
  to run, the output to expect, and what to do when the output differs. Keep changes
  small, run the project's own checks after every step, and report anything unexpected
  instead of working around it. References beside this file hold longer examples and are
  read only when a step points to them.
hook: Use SQLite full text search tables correctly
---
# Sqlite Fts

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: sqlite status.
3. Make the smallest change that moves toward the goal, then check fts5 again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting bm25, changing tokenizer and virtual-table in the same step, and skipping the final check.
