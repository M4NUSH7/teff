---
name: rust-lifetimes
description: >
  Use this skill when the work involves rust, lifetime or borrow-checker. It walks through
  trait-object and pin, explains how send-sync interacts with clippy, and lists the usual
  mistakes around cargo-features. Read it before touching rust files, and again when a
  review mentions lifetime. The steps are short and ordered. Each step names the command
  to run, the output to expect, and what to do when the output differs. Keep changes
  small, run the project's own checks after every step, and report anything unexpected
  instead of working around it. References beside this file hold longer examples and are
  read only when a step points to them.
hook: "Fix lifetime and borrow checker errors in Rust"
---
# Rust Lifetimes

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: rust status.
3. Make the smallest change that moves toward the goal, then check lifetime again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting borrow-checker, changing trait-object and pin in the same step, and skipping the final check.
