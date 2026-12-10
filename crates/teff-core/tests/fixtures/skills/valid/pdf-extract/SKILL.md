---
name: pdf-extract
description: >
  Use this skill when the work involves pdf, ocr or tesseract. It walks through pdftotext
  and page-layout, explains how scanned interacts with watermark, and lists the usual
  mistakes around form-fields. Read it before touching pdf files, and again when a review
  mentions ocr. The steps are short and ordered. Each step names the command to run, the
  output to expect, and what to do when the output differs. Keep changes small, run the
  project's own checks after every step, and report anything unexpected instead of working
  around it. References beside this file hold longer examples and are read only when a
  step points to them.
hook: "Extract text and tables from PDF documents"
---
# Pdf Extract

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: pdf status.
3. Make the smallest change that moves toward the goal, then check ocr again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting tesseract, changing pdftotext and page-layout in the same step, and skipping the final check.
