---
name: graphql-schema
description: >
  Use this skill when the work involves graphql, resolver or mutation. It walks through
  fragment and dataloader, explains how introspection interacts with federation, and lists
  the usual mistakes around subscription. Read it before touching graphql files, and again
  when a review mentions resolver. It also covers how to recover when mutation goes wrong
  halfway, how to leave fragment in a state the next person can read, and which dataloader
  settings are safe to change without asking. The steps are short and ordered. Each step
  names the command to run, the output to expect, and what to do when the output differs.
  Keep changes small, run the project's own checks after every step, and report anything
  unexpected instead of working around it. References beside this file hold longer
  examples and are read only when a step points to them.
hook: "Evolve a GraphQL schema without breaking clients"
---
# Graphql Schema

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: graphql status.
3. Make the smallest change that moves toward the goal, then check resolver again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting mutation, changing fragment and dataloader in the same step, and skipping the final check.
