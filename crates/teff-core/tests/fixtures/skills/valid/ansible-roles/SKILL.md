---
name: ansible-roles
description: >
  Use this skill when the work involves ansible, playbook or inventory. It walks through
  handlers and idempotent, explains how vault interacts with galaxy, and lists the usual
  mistakes around jinja. Read it before touching ansible files, and again when a review
  mentions playbook. It also covers how to recover when inventory goes wrong halfway, how
  to leave handlers in a state the next person can read, and which idempotent settings are
  safe to change without asking. The steps are short and ordered. Each step names the
  command to run, the output to expect, and what to do when the output differs. Keep
  changes small, run the project's own checks after every step, and report anything
  unexpected instead of working around it. References beside this file hold longer
  examples and are read only when a step points to them.
hook: "Structure Ansible playbooks into reusable roles"
---
# Ansible Roles

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: ansible status.
3. Make the smallest change that moves toward the goal, then check playbook again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting inventory, changing handlers and idempotent in the same step, and skipping the final check.
