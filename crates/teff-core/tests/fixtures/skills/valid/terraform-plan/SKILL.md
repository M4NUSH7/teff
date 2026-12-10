---
name: terraform-plan
description: >
  Use this skill when the work involves terraform, provider or tfstate. It walks through
  workspace and drift, explains how hcl interacts with backend-lock, and lists the usual
  mistakes around module-registry. Read it before touching terraform files, and again when
  a review mentions provider. The steps are short and ordered. Each step names the command
  to run, the output to expect, and what to do when the output differs. Keep changes
  small, run the project's own checks after every step, and report anything unexpected
  instead of working around it. References beside this file hold longer examples and are
  read only when a step points to them.
hook: Plan and review infrastructure changes before applying them
invocation: user
---
# Terraform Plan

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: terraform status.
3. Make the smallest change that moves toward the goal, then check provider again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting tfstate, changing workspace and drift in the same step, and skipping the final check.
