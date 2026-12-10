---
name: redis-caching
description: >
  Use this skill when the work involves redis, cache-aside or ttl. It walks through
  eviction and pipelining, explains how pubsub interacts with sentinel, and lists the
  usual mistakes around keyspace. Read it before touching redis files, and again when a
  review mentions cache-aside. The steps are short and ordered. Each step names the
  command to run, the output to expect, and what to do when the output differs. Keep
  changes small, run the project's own checks after every step, and report anything
  unexpected instead of working around it. References beside this file hold longer
  examples and are read only when a step points to them.
---
# Redis Caching

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: redis status.
3. Make the smallest change that moves toward the goal, then check cache-aside again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting ttl, changing eviction and pipelining in the same step, and skipping the final check.
