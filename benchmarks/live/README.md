# Live task set

Run by hand with `teff bench --live`; inspect the price estimate and accept with `y`, or pass `--yes`. Use `--runs 2` for repetitions and `--arms baseline,judge-off` for a subset. `--fixtures` selects a tasks directory whose sibling `projects` directory holds its fixtures.

Requirements: Git, Python 3 available as `python`, and a configured worker or implementor model. Each check uses only the Python standard library. The twelve tasks cover reading, searching, a failing check, verbose build output, a refactor across callers, documentation, a feature across files, an answer without edits, one long code reply in a single pass (`long-output`), eight small edit turns (`many-steps`), a fix-and-rerun cycle that shows one bug at a time (`fix-cycle`), and a short final answer (`final-answer`). Refactoring and feature prompts request plans; documentation and refactoring request relevant skills; the feature asks for a narrowly targeted file removal to exercise shell risk. Denied approvals are part of the measured Auto-mode behavior.

Each task/arm/repetition gets a fresh repository copied into a temporary directory. Source fixtures are never edited. Turns time out after 600 seconds; checks and repository commands after 120 seconds. The no-edit question checks the answer in the file named by `TEFF_BENCH_ANSWER_FILE`, which holds the session text and lives in the run's temporary copy under `.git`, so it is not part of the repository state.

Reports are written after each completed run to `results/<UTC-date>.md`; a later run on the same day writes `<UTC-date>-2.md`, then `-3.md`, and no results file is overwritten. A run that fails (turn timeout, session not starting, a check that cannot run) is an unscored row with its reason in the Failure column, and the bench goes on with the next run. Each run's project entry in the teff home is removed when the run ends. Values are measured on this task set. Baseline enables both switches; NoCompression disables compression. Costs with missing prices are marked; paired cost deltas are unavailable when either side has unpriced calls. The estimate assumes 20,000 input and 2,000 output tokens per run and is not a spending limit.

## Scored and unscored runs

Success requires a completed turn and a passing check. A check that exits non-zero or reaches its 120-second timeout is a scored failure. A run without a verdict is unscored: setup failed, an error arrived before the prompt, the session did not start, the turn timed out or raised an error, the session ended before the turn finished, shutdown timed out or failed, or the check could not run.

Every row keeps its usage and failure text. Success rates divide successes by scored runs (`n/a` when none are scored). Arm totals and per-use totals include scored runs only, except `Runs` and `Unscored` counts and `Spend USD`, which sums recorded cost across every run. `Cost USD` includes scored runs only. Deltas use matching task/run pairs only when both sides are scored; `Excluded pairs` counts matches dropped because either side is unscored.

Each report names the task set as `ts1-` followed by 12 lowercase hex characters and lists the task names. This revision hashes the task declarations and files in their referenced projects, skipping `.git`, `.env` and `.env.*`; fixture symbolic links are refused. Compare reports only when their task-set revisions agree.

Real runs spend money and are scheduled by the operator. No measured results are included until that run occurs.

## Dry run, limits and resume

Preview with `teff bench --live --dry-run`. It prints the task-set revision, tasks, arms, configured models, price estimate and ordered runs (up to 200 lines). It prepares one temporary project, removes it and its library entry on return, starts no session and writes no report, record or results folder.

Use `teff bench --live --max-tasks 2` to keep the first two tasks in file name order. The report lists those tasks and the limit; its revision still covers the whole task set. Defaults remain one run and `baseline,no-compression`.

Every live report has a sibling JSON record with the same stem, saved before the first run and after each run through a temporary file and rename. Continue with `teff bench --live --resume benchmarks/live/results/<date>.md --yes`; the `.json` path also works. Missing and unscored runs are retried; passed and failed runs keep their recorded measurements. Resume rewrites the original report and record and adds a `Resumed:` line.

Tasks, arms and repetitions come from the record. A changed task set, configured model or workflow setting refuses the resume without changing the report or record. Explicit `--arms` or `--runs` must match the record. `--resume` conflicts with `--max-tasks`; all three new controls require `--live`. Add `--dry-run` to `--resume` to preview pending runs without writing anything. If every run already has a verdict, resume prepares nothing and changes no file.

## Arms

`teff bench --list-arms` prints the arm table and the eight-component checklist without loading tasks or configuration or making a network call. The default remains `baseline,no-compression`. Select individual ids with `--arms baseline,keep-narration`, or use `teff bench --live --arms output` for Baseline followed by the six output and reasoning arms below. Group expansion preserves order and includes Baseline once; repeating an explicit id is an error. Preview any selection with `--live --dry-run`.

| Id | Component | What it changes |
|---|---|---|
| `baseline` | All (reference) | Shipped workflow settings; compression enabled |
| `no-compression` | Tool guidance | Disable tool-result compression |
| `keep-narration` | Guardrails | Set `output.narration` to `keep` |
| `no-narration-budget` | Guardrails | Set `output.narration_chars` to 0 |
| `no-output-caps` | Guardrails | Set all five `output.max_output` role caps and `output.continue_max` to 0 |
| `tight-caps` | Guardrails | Set orchestrator, implementor and worker caps to 2048, reviewer to 1024 and utility to 512; keep the continuation limit |
| `output-off` | Guardrails | Combine keep-narration, no-narration-budget and no-output-caps (the behaviour before output enforcement) |
| `effort-low` | Prompt | Set orchestrator, implementor, worker, reviewer and utility effort to `low` |
| `judge-off` | Guardrails | Disable every judge tier |
| `judge-remote` | Guardrails | Require the remote judge model and consent |

The `output` group is `baseline,keep-narration,no-narration-budget,no-output-caps,tight-caps,output-off,effort-low`. Baseline uses the shipped reasoning defaults; there is no high-effort counterpart. The `judge-off` arm does not disable the plan gate, hard checks or permissions.

After Arm totals, `Output efficiency (scored runs)` sums Output, Reasoning, Narration chars, Stripped chars, Continued, Cut replies, Model calls, Tool calls, Cache misses, Prefix changes, Duplicate reads and Failed edits for each arm. Narration counts text accompanying tool calls; stripped characters count what was removed from assistant history. Cut replies count `cut` status events in the main session loop only. Prefix changes compare the main session's recorded turn states; call usage and turn facts include the session family. Missing values and failed reads of the new counters contribute zero. Unscored runs are excluded from these sums. Records retain the counters, and older records load them as zero.

Deltas include every selected non-Baseline arm, with an `Output token delta` alongside the total token delta. Only scored matching task/run pairs contribute; absent arms have no delta row. Configuration arms measure the named setting on this task set; output-off combines three patches, and caps and effort cover all five roles.

The checklist also names the gaps: no system-prompt variant, memory-recall switch, varied subagent cap, varied built-in skills, script component or plugin arm. Bench sessions exclude user-home skill folders; hooks are the nearest script facility and are not varied. MCP configuration is not varied, and configured servers remain available.
