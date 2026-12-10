---
name: nginx-config
description: >
  Use this skill when the work involves nginx, upstream or proxy_pass. It walks through
  location-block and gzip, explains how rate-limit interacts with ssl-certificate, and
  lists the usual mistakes around rewrite. Read it before touching nginx files, and again
  when a review mentions upstream. The steps are short and ordered. Each step names the
  command to run, the output to expect, and what to do when the output differs. Keep
  changes small, run the project's own checks after every step, and report anything
  unexpected instead of working around it. References beside this file hold longer
  examples and are read only when a step points to them.
hook: Write and test reverse proxy configuration for Nginx
---
# Nginx Config

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: nginx status.
3. Make the smallest change that moves toward the goal, then check upstream again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting proxy_pass, changing location-block and gzip in the same step, and skipping the final check.
