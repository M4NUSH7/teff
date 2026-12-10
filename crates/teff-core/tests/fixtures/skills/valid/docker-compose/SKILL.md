---
name: docker-compose
description: >
  Use this skill when the work involves container, compose or dockerfile. It walks through
  volumes and healthcheck, explains how entrypoint interacts with bridge-network, and
  lists the usual mistakes around image-layers. Read it before touching container files,
  and again when a review mentions compose. It also covers how to recover when dockerfile
  goes wrong halfway, how to leave volumes in a state the next person can read, and which
  healthcheck settings are safe to change without asking. The steps are short and ordered.
  Each step names the command to run, the output to expect, and what to do when the output
  differs. Keep changes small, run the project's own checks after every step, and report
  anything unexpected instead of working around it. References beside this file hold
  longer examples and are read only when a step points to them.
hook: "Run and debug multi-container setups from compose files"
---
# Docker Compose

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: container status.
3. Make the smallest change that moves toward the goal, then check compose again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting dockerfile, changing volumes and healthcheck in the same step, and skipping the final check.
