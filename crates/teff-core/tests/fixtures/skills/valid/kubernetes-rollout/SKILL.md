---
name: kubernetes-rollout
description: >
  Use this skill when the work involves kubernetes, deployment or kubectl. It walks
  through readiness-probe and replicaset, explains how configmap interacts with ingress,
  and lists the usual mistakes around canary. Read it before touching kubernetes files,
  and again when a review mentions deployment. The steps are short and ordered. Each step
  names the command to run, the output to expect, and what to do when the output differs.
  Keep changes small, run the project's own checks after every step, and report anything
  unexpected instead of working around it. References beside this file hold longer
  examples and are read only when a step points to them.
hook: "Roll out and roll back workloads on a cluster"
tags: [infra, rollout]
owner: 'platform team'
---
# Kubernetes Rollout

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: kubernetes status.
3. Make the smallest change that moves toward the goal, then check deployment again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting kubectl, changing readiness-probe and replicaset in the same step, and skipping the final check.
