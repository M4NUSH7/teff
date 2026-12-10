---
name: postgres-migrations
description: |
  Use this skill when the work involves postgres, migration or ddl. It walks through
  vacuum and index-concurrently, explains how rollback interacts with pg_dump, and lists
  the usual mistakes around constraint. Read it before touching postgres files, and again
  when a review mentions migration. It also covers how to recover when ddl goes wrong
  halfway, how to leave vacuum in a state the next person can read, and which index-
  concurrently settings are safe to change without asking. The steps are short and
  ordered. Each step names the command to run, the output to expect, and what to do when
  the output differs. Keep changes small, run the project's own checks after every step,
  and report anything unexpected instead of working around it. References beside this file
  hold longer examples and are read only when a step points to them.
hook: Write reversible schema migrations for the Postgres database
---
# Postgres Migrations

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: postgres status.
3. Make the smallest change that moves toward the goal, then check migration again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting ddl, changing vacuum and index-concurrently in the same step, and skipping the final check.
