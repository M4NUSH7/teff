---
name: oauth-tokens
description: >
  Use this skill when the work involves oauth, refresh-token or pkce. It walks through
  redirect-uri and scopes, explains how consent interacts with authorization-code, and
  lists the usual mistakes around revocation. Read it before touching oauth files, and
  again when a review mentions refresh-token. The steps are short and ordered. Each step
  names the command to run, the output to expect, and what to do when the output differs.
  Keep changes small, run the project's own checks after every step, and report anything
  unexpected instead of working around it. References beside this file hold longer
  examples and are read only when a step points to them.
hook: Handle OAuth authorization flows and token refresh
---
# Oauth Tokens

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: oauth status.
3. Make the smallest change that moves toward the goal, then check refresh-token again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting pkce, changing redirect-uri and scopes in the same step, and skipping the final check.
