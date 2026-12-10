---
name: prometheus-alerts
description: >
  Use this skill when the work involves prometheus, promql or alertmanager. It walks
  through exporter and histogram, explains how scrape interacts with recording-rule, and
  lists the usual mistakes around cardinality. Read it before touching prometheus files,
  and again when a review mentions promql. It also covers how to recover when alertmanager
  goes wrong halfway, how to leave exporter in a state the next person can read, and which
  histogram settings are safe to change without asking. The steps are short and ordered.
  Each step names the command to run, the output to expect, and what to do when the output
  differs. Keep changes small, run the project's own checks after every step, and report
  anything unexpected instead of working around it. References beside this file hold
  longer examples and are read only when a step points to them.
hook: "Define metrics and alert rules for Prometheus"
---
# Prometheus Alerts

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: prometheus status.
3. Make the smallest change that moves toward the goal, then check promql again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting alertmanager, changing exporter and histogram in the same step, and skipping the final check.
