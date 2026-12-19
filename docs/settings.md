# Settings reference

Every key teff reads, with its type, default and the file it lives in. The two tables are generated from the schema registry in the binary and a test keeps them equal to it: do not edit a row by hand.

Regenerate with `teff config schema --md` and paste each table between its markers.

- `workflow.toml` (version 2): preset, agents, routing, checks, waves, git, repo, CI, deviation and budget.
- `config.toml`: machine settings, providers, permissions, context, memory, hooks, MCP servers and the `[harness]` controls.

Each file can live globally in `~/.teff/` and per project in `.teff/`. Layers, lowest first: built-in defaults, chosen preset, global file, project file, session. The `file` column of each row names the file the key belongs to.

## The settings screen

`/settings` (also `/config`) opens one screen with seven tabs: six groups and a Changed tab. Move between tabs with `Tab` and `shift+tab`.

| Tab | What it holds |
|---|---|
| Essentials | The few settings most people change: lead and worker model, effort, model mix, process, commit, run budget, memory, decisions, output style |
| Models | The model of each role, effort, model mix, how many subagents run at once, decisions |
| Work | Process, planning, waves, reviews, security scan and the test, lint and type check commands |
| Git | Whether teff uses git, commit, push, base branch, branches, unsaved changes, merging finished work |
| Context | Memory, notes per turn, compacting, the prompt cache, shell output shortening and trimming |
| Screen | Output style, which screen runs, clearing on start, update check |
| Changed | Every setting that differs from its default |

Every other setting is found by typing. The search row at the top of the screen takes whatever you type and lists the settings that match, from every tab. `Esc` clears the text.

### Toggles and sliders

A setting with two states is a toggle. `Enter`, `Space`, `Left` and `Right` flip it, and the new value is saved at once.

A setting with a few ordered values is a slider, drawn as a row of stops with a dot on the current one. `Left` and `Right` move along it; nothing is saved yet. `Enter` saves the stop, and `Esc` puts an unsaved move back. A stop marked with a diamond is the recommended one, and the line under the slider names it while you are not on it. A slider never opens a field to type in. A value that is not on any stop shows as `custom`; see [Your own value](#your-own-value).

A setting with fixed options that is neither opens a picker on `Enter`. A text or number setting opens a field to type in.

### Where a change is written

A change is written to `config.toml` or `workflow.toml`, whichever file the key belongs to (the `file` column of the tables below). The file is edited in place: its comments, order and layout stay as they were.

`ctrl+g` chooses where the change goes: for you (`~/.teff/`, every project) or for this project (`.teff/`). The footer names the current choice, `saved for you` or `saved for this project`. Unless you pin it, a setting is written to the layer that already sets it, and to your own file when no layer does. The pin lasts until the screen closes.

### Settings only a file sets

The screen does not edit these. Change them in the file itself:

- `workflow.version`
- the extra stages, `workflow.stage.*`
- hooks, `hooks.*`
- the per-role effort keys, `workflow.effort.*`, which the Effort slider writes together; a single role's value is set in the file
- text, model and model-list settings that belong to the file tier

The tables below list every key with its file.

### Your own value

The screen offers the stops that teff ships. Any other value in the range of the setting can be written in the file, and the screen shows it as it is, with a yellow mark and the line `your own value, set in` and the name of the file. No stop is chosen then. `Left` and `Right` pick a shipped stop; the file keeps your value until you do.

### The cache lifetime

`cache.ttl` takes any value from 1 minute to 24 hours. The screen offers `5m` and `1h`. Providers do not all accept the same lifetimes. When a provider does not accept the one you set, teff uses the next longer one that provider accepts, or its longest. It says so once in the conversation and on the row, and it leaves your file alone. A longer lifetime can cost more to write into the cache.

### Keep RTK current

RTK is the program that shortens the output of shell commands for teff. teff installs RTK 1.4.0 and, with `harness.rtk_update` on (the default), keeps it current for every project on the machine. The setting reads `Keep RTK current` on the screen.

- What is downloaded: a newer release of RTK, only the build of the Apache-2.0 edition for your machine, and only from the same major version as the one teff ships. A new major version comes with a teff release.
- From where: `rtk-ai/rtk` on GitHub, the releases of the upstream project (`https://api.github.com/repos/rtk-ai/rtk/releases/latest`). Nothing about you is sent.
- How often: when teff starts an interactive session and the last check is more than 24 hours old (1 hour after a failed check). It runs in the background and the session never waits for it. A run with `--print` never checks.
- What is checked: the download must match the checksum that GitHub publishes for it and the checksums file of the release. The new program is first tried in a separate folder: it must report its version and rewrite `git status`. If it does not, it is thrown away and not tried again. The swap happens at the next start, and the old program stays as `rtk.prev` so teff can go back.
- It is silent when it works and when you are offline. `/help health` shows the version, whose RTK it is, and the time of the last check.

To switch it off, do one of these:

- Set `rtk_update = false` under `[harness]` in `config.toml`, or turn off `Keep RTK current` in `/settings`.
- Set the environment variable `TEFF_NO_RTK_UPDATE` to any value but `0`.
- Set `rtk = false` under `[harness]` to stop using RTK at all.

An `rtk` that is installed by you is never changed and never removed. teff only takes over an `rtk` that it installed itself, or one that is exactly a build teff shipped before. `/help health` says `installed by you, not updated` for yours. A version of yours that is newer than the one teff ships is not a fault.

### History, reasons and decisions

These keys live in `config.toml`:

| Key | Default | Range | Tier | Effect |
|---|---|---|---|---|
| `index.history.on` | `start, commit, merge, checkout, push, idle` | event names | advanced | Events that start reading the commit history; an empty list never reads it |
| `history.reasons.model` | `decision` | `decision`, `off` | advanced | Who explains a commit with no recorded reason |
| `history.reasons.backfill` | `false` | `true`, `false` | advanced | Also explain commits made before asking started |
| `history.reasons.backfill_tokens` | `20000` | 0 to 10000000 | file | Most tokens spent explaining older commits |
| `judge.decide_per_turn` | `3` | 0 to 20 | file | Most decide calls the model makes in one turn; 0 removes the tool |

`judge.source` names the primary decision source. `auto` (default) picks per use and falls back when the primary is unavailable. `google` or `jev` names one source and is exclusive: when it is unreachable or has no key, the fixed rules answer and the other source is not asked.

Project data lives in the project's `.teff/state/` folder; the teff home keeps the registry, trust pins, permission modes and rules, the shared parse cache, and the worktrees folder that `${library}` names.

## workflow.toml

<!-- schema:begin -->
| key | type | default | range | file | lockable | template | doc |
|---|---|---|---|---|---|---|---|
| workflow.version | int | 1 | 1-2 | workflow.toml | no | no | File format: 1 is read only from workflow.json, above 2 is refused |
| workflow.preset | enum | "classic" | classic\|standard\|solo\|strict\|docs | workflow.toml | no | no | Built-in preset under the files; the highest layer that sets it wins |
| workflow.policy.default_enforce | enum | "warn" | off\|warn\|block | workflow.toml | yes (off<warn<block) | no | Enforcement for rules that do not set one |
| workflow.policy.lock | string[] | [] |  | workflow.toml | no | no | Keys a project or session may only tighten; read from the global file only |
| workflow.merge.append | string[] | [] |  | workflow.toml | no | no | Dotted array keys whose values in this file are appended to the lower result |
| workflow.merge.remove | table |  |  | workflow.toml | no | no | Table of dotted array key to the values removed from the lower result |
| workflow.merge.replace | string[] | [] |  | workflow.toml | no | no | Dotted table keys this file replaces instead of merging |
| workflow.vars.* | string |  |  | workflow.toml | no | yes | User variable, used as ${vars.<name>}; the value is a template |
| workflow.mcp.* | string[] |  |  | workflow.toml | no | no | Server names a role may see, per role |
| workflow.profile | enum | "balanced" | economy\|balanced\|quality | workflow.toml | no | no | Which roles use the lead model and which the worker model; never a model name |
| workflow.roles.orchestrator | model[] | [] | provider/model | workflow.toml | no | no | Models of the orchestrator, first to last |
| workflow.roles.implementor | model[] | [] | provider/model | workflow.toml | no | no | Models of the implementor |
| workflow.roles.worker | model[] | [] | provider/model | workflow.toml | no | no | Models of the worker |
| workflow.roles.reviewer | model[] | [] | provider/model | workflow.toml | no | no | Models of the reviewer |
| workflow.roles.utility | model[] | [] | provider/model | workflow.toml | no | no | Models of the utility agent |
| workflow.roles.judge | model[] | [] | provider/model | workflow.toml | no | no | Remote decisions providers for the typed judge; never falls back to default |
| workflow.roles.default | model[] | [] | provider/model | workflow.toml | no | no | Models of every role without a list of its own |
| workflow.effort.orchestrator | enum | "high" | low\|medium\|high\|none | workflow.toml | no | no | Reasoning effort of the orchestrator |
| workflow.effort.implementor | enum | "medium" | low\|medium\|high\|none | workflow.toml | no | no | Reasoning effort of the implementor |
| workflow.effort.worker | enum | "low" | low\|medium\|high\|none | workflow.toml | no | no | Reasoning effort of the worker |
| workflow.effort.reviewer | enum | "high" | low\|medium\|high\|none | workflow.toml | no | no | Reasoning effort of the reviewer |
| workflow.effort.utility | enum | "low" | low\|medium\|high\|none | workflow.toml | no | no | Reasoning effort of the utility agent |
| workflow.output.narration | enum | "strip" | strip\|keep | workflow.toml | no | no | Whether narration between tool calls is dropped from history |
| workflow.output.narration_chars | int | 600 | 0-100000 | workflow.toml | no | no | Characters of narration kept when it is stripped |
| workflow.output.max_output.orchestrator | int | 8192 | 0-1000000 | workflow.toml | no | no | Output token cap of the orchestrator; 0 = none |
| workflow.output.max_output.implementor | int | 0 | 0-1000000 | workflow.toml | no | no | Output token cap of the implementor; 0 = none |
| workflow.output.max_output.worker | int | 8192 | 0-1000000 | workflow.toml | no | no | Output token cap of the worker; 0 = none |
| workflow.output.max_output.reviewer | int | 4096 | 0-1000000 | workflow.toml | no | no | Output token cap of the reviewer; 0 = none |
| workflow.output.max_output.utility | int | 1024 | 0-1000000 | workflow.toml | no | no | Output token cap of the utility agent; 0 = none |
| workflow.output.continue_max | int | 3 | 0-10 | workflow.toml | yes (lower) | no | Continuations after a reply is cut at its cap |
| workflow.routing.worker_min_confidence | float | 0.85 | 0-1 | workflow.toml | yes (higher) | no | Lowest judge confidence at which the worker takes a task |
| workflow.routing.worker_max_difficulty | float | 0.5 | 0-1 | workflow.toml | yes (lower) | no | Highest difficulty the worker takes |
| workflow.gate.pass | float | 0.85 | 0-1 | workflow.toml | yes (higher) | no | Score at which the gate passes |
| workflow.gate.fill | float | 0.75 | 0-1 | workflow.toml | yes (higher) | no | Score at which the gate asks for a fill instead of failing |
| workflow.gate.max_fill_rounds | int | 2 | 0-10 | workflow.toml | no | no | Fill rounds before the gate fails |
| workflow.gate.max_replans | int | 2 | 0-10 | workflow.toml | no | no | Replans before the gate fails |
| workflow.gate.on_missing_plan | enum | "direct" | direct\|fail | workflow.toml | no | no | What the gate does when a turn has no plan |
| workflow.review.when | enum | "per_task" | per_task\|per_wave\|per_plan\|off | workflow.toml | no | no | When the reviewer runs |
| workflow.review.independent_model | bool | true | true\|false | workflow.toml | yes (true) | no | The reviewer uses a model other than the author's |
| workflow.review.diff_check | enum | "warn" | off\|warn\|block | workflow.toml | yes (off<warn<block) | no | Files the diff shows changed without a recorded edit |
| workflow.review.diff_ignore | glob[] | ["**/*.lock", "**/package-lock.json", "**/pnpm-lock.yaml", "**/go.sum", "**/target/**"] |  | workflow.toml | no | no | Globs the diff check leaves out |
| workflow.checks.typecheck | string |  |  | workflow.toml | no | yes | Typecheck command of the hard gate |
| workflow.checks.test | string |  |  | workflow.toml | no | yes | Test command of the hard gate |
| workflow.checks.lint | string |  |  | workflow.toml | no | yes | Lint command of the hard gate |
| workflow.checks.test_at_end | enum | "affected" | affected\|full\|off | workflow.toml | no | no | Tests the review gate runs after a plan's last task |
| workflow.checks.security.enabled | bool | true | true\|false | workflow.toml | yes (true) | no | Run the review gate's security scan |
| workflow.checks.security.disable | string[] | [] |  | workflow.toml | yes (subset) | no | Built-in rule ids to leave out |
| workflow.checks.security.external | bool | true | true\|false | workflow.toml | yes (true) | no | Run installed external scanners |
| workflow.checks.security.opengrep_rules | string[] | [] |  | workflow.toml | no | no | Rule paths handed to the external scanner, which runs only when any are set |
| workflow.git.enabled | bool | true | true\|false | workflow.toml | no | no | Branches, commits and pushes by teff |
| workflow.git.base | string | "main" |  | workflow.toml | no | no | Base branch |
| workflow.git.branch.feature | string | "feat/{slug}" |  | workflow.toml | no | no | Branch name for a feature; {slug} is filled in, not a template |
| workflow.git.branch.fix | string | "fix/{slug}" |  | workflow.toml | no | no | Branch name for a fix; {slug} is filled in, not a template |
| workflow.git.branch.refactor | string | "refactor/{slug}" |  | workflow.toml | no | no | Branch name for a refactor; {slug} is filled in, not a template |
| workflow.git.branch.* | string |  |  | workflow.toml | no | no | Branch name for another kind; {slug} is filled in, not a template |
| workflow.git.on_base | string[] | ["docs", "chore"] |  | workflow.toml | no | no | Kinds committed on the base branch |
| workflow.git.commit | enum | "per_task" | per_task\|per_plan\|manual | workflow.toml | no | no | When teff commits |
| workflow.git.push | enum | "ask" | never\|ask\|auto | workflow.toml | no | no | Whether teff pushes |
| workflow.git.protect | string[] | ["main"] |  | workflow.toml | no | no | Branches never committed to directly |
| workflow.git.dirty_tree | enum | "ask" | ask\|stash\|continue | workflow.toml | no | no | What to do with uncommitted changes before a branch switch |
| workflow.git.push_kinds.unit | bool | false | true\|false | workflow.toml | no | no | Push unit branches |
| workflow.git.push_kinds.base | bool | false | true\|false | workflow.toml | no | no | Push wave base branches |
| workflow.git.push_kinds.integ | bool | false | true\|false | workflow.toml | no | no | Push integration branches |
| workflow.git.push_kinds.main | bool | true | true\|false | workflow.toml | no | no | Push the main branch |
| workflow.git.push_kinds.tags | bool | true | true\|false | workflow.toml | no | no | Push tags |
| workflow.git.kinds.unit | glob[] | ["feat/*", "fix/*", "refactor/*", "docs/*", "chore/*", "u/*"] |  | workflow.toml | no | no | Branch globs of the unit kind |
| workflow.git.kinds.base | glob[] | ["wave/*"] |  | workflow.toml | no | no | Branch globs of the base kind |
| workflow.git.kinds.integ | glob[] | ["integ/*"] |  | workflow.toml | no | no | Branch globs of the integration kind |
| workflow.git.prune.unit | enum | "after_wave_merge" | after_wave_merge\|after_main_merge\|never | workflow.toml | no | no | When unit branches are pruned |
| workflow.git.prune.base | enum | "after_main_merge" | after_wave_merge\|after_main_merge\|never | workflow.toml | no | no | When base branches are pruned |
| workflow.git.prune.integ | enum | "after_main_merge" | after_wave_merge\|after_main_merge\|never | workflow.toml | no | no | When integration branches are pruned |
| workflow.git.protect_default | bool | false | true\|false | workflow.toml | yes (true) | no | Protect the repository's default branch as well |
| workflow.agents.message_timeout_s | int | 120 | 0-3600 | workflow.toml | no | no | Seconds a blocking message waits for an answer; 0 applies the default at once |
| workflow.agents.max_messages_per_agent | int | 12 | 1-100 | workflow.toml | yes (lower) | no | Messages one agent may post in a session |
| workflow.agents.max_deviations_per_agent | int | 6 | 0-50 | workflow.toml | yes (lower) | no | Deviations one agent may raise in a session |
| workflow.agents.deviation_judge | bool | true | true\|false | workflow.toml | no | no | Ask the judge before escalating a deviation |
| workflow.agents.deviation_auto_allow | enum | "remote" | remote\|any\|never | workflow.toml | no | no | Which judge tier may allow a deviation alone |
| workflow.agents.audit | bool | true | true\|false | workflow.toml | yes (true) | no | Record agent messages in the audit trail |
| workflow.agents.digest_max | int | 5 | 1-20 | workflow.toml | no | no | Open messages listed in the orchestrator digest |
| workflow.budget.session_usd | float | 5.0 | 0-10000 | workflow.toml | yes (lower) | no | Spend at which a session stops |
| workflow.budget.unpriced | enum | "warn" | warn\|block | workflow.toml | yes (off<warn<block) | no | A model call with no catalogue price and no reported cost |
| workflow.waves.enabled | bool | false | true\|false | workflow.toml | no | no | Run a plan with enough tasks as ordered waves |
| workflow.waves.min_tasks | int | 4 | 1-1000 | workflow.toml | no | no | Fewest plan tasks that run in waves; a smaller plan runs task by task |
| workflow.waves.min_units | int | 3 | 1-1000 | workflow.toml | no | no | Fewest tasks a wave should hold |
| workflow.waves.max_units | int | 8 | 1-1000 | workflow.toml | no | no | Most tasks a wave holds; a larger layer splits |
| workflow.waves.enforce | enum | "warn" | off\|warn\|block | workflow.toml | yes (off<warn<block) | no | A wave below min_units: off ignores it, warn reports it, block refuses the plan |
| workflow.waves.gate | template[] | ["${cfg.checks.typecheck}", "${cfg.checks.lint}"] |  | workflow.toml | no | yes | Commands the wave gate runs once per wave; empty entries are skipped |
| workflow.waves.tests | enum | "affected" | affected\|full\|off | workflow.toml | no | no | Tests the wave gate runs after its commands |
| workflow.waves.specs | enum | "off" | write\|off | workflow.toml | no | no | Write the spec folders of each unit under specs_dir |
| workflow.waves.specs_dir | string | ".bld" |  | workflow.toml | no | no | Folder of the written specs |
| workflow.waves.adr_dir | string | "docs/decisions" |  | workflow.toml | no | no | Folder of the decision records drafted from the plan |
| workflow.git.mode | enum | "simple" | simple\|waves | workflow.toml | no | no | Git flow: one branch per plan, or an integration branch per wave when the plan runs in waves |
| workflow.git.isolation | enum | "shared" | shared\|worktree | workflow.toml | no | no | Whether units share the working tree or each gets a worktree |
| workflow.git.worktree_dir | string | "${library}/worktrees" |  | workflow.toml | no | yes | Directory of unit worktrees; a template |
| workflow.git.integ_branch | string | "integ/${plan.id}-${wave.id}" |  | workflow.toml | no | yes | Integration branch of a wave; a template |
| workflow.git.unit_branch | string | "u/${wave.id}/${unit.id}" |  | workflow.toml | no | yes | Branch of a unit; a template |
| workflow.git.wave_tag | string | "wave-${plan.id}-${wave.id}" |  | workflow.toml | no | yes | Tag set after a wave ships; a template, empty for no tag |
| workflow.git.ship | enum | "merge-no-ff" | merge-no-ff\|squash\|pr\|off | workflow.toml | no | no | How a finished wave reaches the base branch |
| workflow.git.ship_requires | string[] | ["gate", "review", "ci"] |  | workflow.toml | no | no | Steps that must pass (or warn) before a wave ships: gate, review, ci |
| workflow.git.sign_commits | bool | false | true\|false | workflow.toml | yes (true) | no | Sign commits and merges (-S) |
| workflow.repo.provider | enum | "auto" | auto\|github\|gitlab\|bitbucket\|command\|none | workflow.toml | no | no | Repository host or command provider |
| workflow.repo.slug | string | "" |  | workflow.toml | no | no | Repository path; empty derives it from origin |
| workflow.repo.api_url | string | "" |  | workflow.toml | no | no | REST API base URL; empty uses the host default |
| workflow.repo.token_env | string | "" |  | workflow.toml | no | no | Environment variable containing the repository token |
| workflow.repo.pr_title | string | "chore(wave): ${plan.id} ${wave.id}" |  | workflow.toml | no | yes | Pull or merge request title template |
| workflow.repo.pr_body | string | "" |  | workflow.toml | no | yes | Request body template; empty lists the wave units |
| workflow.repo.pr_draft | bool | false | true\|false | workflow.toml | no | no | Open requests as drafts |
| workflow.repo.command.open_pr | string | "" |  | workflow.toml | no | yes | Command whose first stdout line is a request URL or id |
| workflow.repo.command.pr_status | string | "" |  | workflow.toml | no | yes | Command whose first stdout line is open, merged or closed |
| workflow.ci.provider | enum | "auto" | auto\|github-actions\|gitlab-ci\|bitbucket-pipelines\|jenkins\|command\|none | workflow.toml | no | no | CI system; auto reads the CI files in the project |
| workflow.ci.when | enum | "off" | per_wave\|per_plan\|off | workflow.toml | no | no | When a CI run is checked: each wave, each plan, or never |
| workflow.ci.trigger | enum | "push" | push\|dispatch | workflow.toml | no | no | push waits for the run of the pushed commit; dispatch starts one |
| workflow.ci.workflow | string | "" |  | workflow.toml | no | no | Actions workflow file a dispatch starts |
| workflow.ci.timeout | duration | "60m" | 60000-86400000 ms | workflow.toml | no | no | How long to wait for a run to finish |
| workflow.ci.poll | duration | "30s" | 10000-86400000 ms | workflow.toml | no | no | Time between status checks, at least 10s |
| workflow.ci.enforce | enum | "warn" | warn\|block | workflow.toml | yes (off<warn<block) | no | warn reports a red or timed-out run; block fails the wave |
| workflow.ci.token_env | string | "" |  | workflow.toml | no | no | Environment variable holding the CI token; empty uses the provider's usual one |
| workflow.ci.jenkins.url | string | "" |  | workflow.toml | no | no | Jenkins base URL |
| workflow.ci.jenkins.job | string | "" |  | workflow.toml | no | no | Jenkins job to run; folders as a/b |
| workflow.ci.jenkins.user_env | string | "JENKINS_USER" |  | workflow.toml | no | no | Environment variable holding the Jenkins user |
| workflow.ci.jenkins.token_env | string | "JENKINS_TOKEN" |  | workflow.toml | no | no | Environment variable holding the Jenkins API token |
| workflow.ci.command.run | string | "" |  | workflow.toml | no | yes | Command whose exit code is the CI result |
| workflow.ci.command.trigger | string | "" |  | workflow.toml | no | yes | Command that starts a run and prints its id |
| workflow.ci.command.status | string | "" |  | workflow.toml | no | yes | Command that checks a run: exit 0 passed, 1 failed, 2 pending |
| workflow.kernel.enabled | bool | false | true\|false | workflow.toml | no | no | Run requests through the kernel: size, plan file, check, verify, checkpoint |
| workflow.kernel.plan_at | float | 0.65 | 0-1 | workflow.toml | no | no | P(needs a plan) from which a request is sized Large and planned into a file |
| workflow.kernel.check_rounds | int | 3 | 1-20 | workflow.toml | no | no | Most check rounds of a milestone before the run pauses |
| workflow.kernel.verify_rounds | int | 3 | 1-20 | workflow.toml | no | no | Most verify rounds of a milestone before the run pauses |
| workflow.kernel.loop_repeat | int | 3 | 2-20 | workflow.toml | no | no | The same tool call this many times in a row counts as a loop |
| workflow.kernel.loop_idle_turns | int | 4 | 2-50 | workflow.toml | no | no | Turns without a write or a new result before the run is steered |
| workflow.kernel.window_assumed | int | 64000 | 1000-10000000 | workflow.toml | no | no | Context window in tokens assumed for a model whose catalogue entry has none |
| workflow.kernel.keepalive | bool | true | true\|false | workflow.toml | no | no | Ping a short prompt cache while the run waits so it does not expire |
| workflow.kernel.keepalive_max | int | 6 | 0-100 | workflow.toml | no | no | Most keepalive pings in one wait |
| workflow.kernel.idle_compact | bool | true | true\|false | workflow.toml | no | no | Compact the history while idle, just before the cache expires |
| workflow.kernel.idle_min_use | float | 0.3 | 0-1 | workflow.toml | no | no | Share of the window in use from which idle compaction runs |
| workflow.kernel.parallel_reads | int | 8 | 1-64 | workflow.toml | no | no | Most read-only tool calls run at once |
| workflow.kernel.evidence_blob_kib | int | 64 | 1-4096 | workflow.toml | no | no | KiB of the end of a command's output kept in an evidence row |
| workflow.kernel.escalate | enum | "on" | on\|off | workflow.toml | no | no | Climb the escalation ladder when a milestone keeps failing: more effort, a consult, a model switch, a pause |
| workflow.stage.id | string |  |  | workflow.toml | no | no | Name of the extra stage |
| workflow.stage.after | enum |  | plan\|work\|check\|verify | workflow.toml | no | no | Built-in point the stage follows |
| workflow.stage.run | string |  |  | workflow.toml | no | no | Command the stage runs |
| workflow.stage.agent | string |  |  | workflow.toml | no | no | Agent the stage starts instead of a command |
| workflow.stage.sizes | enum |  | small\|medium\|large | workflow.toml | no | no | Run sizes the stage applies to; empty means all |
| workflow.stage.gate | enum | "block" | block\|advise | workflow.toml | no | no | Whether a failing stage blocks the run or only advises |
| workflow.stage.max_rounds | int | 3 | 1-10 | workflow.toml | no | no | Rounds a failing blocking stage gets |
| workflow.stage.timeout | duration | "10m" | 1000-3600000 ms | workflow.toml | no | no | Time a stage command may take |
<!-- schema:end -->

## config.toml

<!-- schema:begin -->
| key | type | default | range | file | lockable | template | doc |
|---|---|---|---|---|---|---|---|
| general.output_style | enum | "efficient" | efficient\|descriptive | config.toml | no | no | How terse the replies are |
| general.update_check | bool | true | true\|false | config.toml | no | no | Check for a newer release at start |
| general.clear_on_start | bool | true | true\|false | config.toml | no | no | Clear the screen before the welcome box |
| general.clear_scrollback | bool | true | true\|false | config.toml | no | no | Also erase the scrollback at launch; false keeps the earlier history |
| general.resize_settle_ms | int | 400 | 0-2000 | config.toml | no | no | Milliseconds the size must be still before one redraw; 0 redraws at once |
| general.screen | enum | "full" | full\|inline | config.toml | no | no | Which screen the session runs on: full frame or inline |
| index.enabled | bool | true | true\|false | config.toml | no | no | Build the code index (symbols and call graph) for the project |
| index.max_files | int | 20000 | 0-1000000 | config.toml | no | no | A folder without git above this many files is not indexed; 0 = no limit |
| index.nav_tools | bool | false | true\|false | config.toml | no | no | Several operations in one code call, and reading a symbol by name |
| index.candidates | int | 0 | 0-10 | config.toml | no | no | Most candidate files listed at the start of a request; 0 lists none |
| index.exclude | string[] | [] |  | config.toml | no | no | Extra globs the code index skips; a leading ! brings back a default exclusion |
| index.languages | string[] | [] |  | config.toml | no | no | Languages the code index covers; empty covers every supported language |
| index.when | enum | "start" | start\|touch | config.toml | no | no | When the code index is built: at session start, or on the first file the model uses |
| index.typed_ids | bool | false | true\|false | config.toml | no | no | Print symbol ids with a sym: prefix |
| index.history.on | string[] | ["start", "commit", "merge", "checkout", "push", "idle"] |  | config.toml | no | no | Events that start reading the commit history; empty never reads it |
| history.reasons.model | enum | "decision" | decision\|off | config.toml | no | no | Who explains a commit with no recorded reason: the decision model, or off |
| history.reasons.backfill | bool | false | true\|false | config.toml | no | no | Also explain commits made before asking started |
| history.reasons.backfill_tokens | int | 20000 | 0-10000000 | config.toml | no | no | Most tokens spent explaining those older commits |
| subagents.max | int | 3 | 1-16 | config.toml | yes (lower) | no | Most subagents running at once |
| orchestrators.ttl | duration | "30m" | 60000-86400000 ms | config.toml | yes (lower) | no | How long a stopped orchestrator session stays reachable |
| providers.*.base_url | string |  |  | config.toml | no | no | Endpoint of a custom provider |
| providers.*.format | enum |  | chat_completions\|responses\|messages\|gemini\|decisions | config.toml | no | no | Wire format of a custom provider |
| providers.*.key_env | string |  |  | config.toml | no | no | Name of the environment variable that holds the key |
| providers.*.window | string |  |  | config.toml | no | no | Plan window used when no reset header arrives |
| providers.*.rpm | int |  | 1-10000 | config.toml | no | no | Requests per minute; unset disables pacing |
| providers.*.key_failover | bool | false | true\|false | config.toml | no | no | Switch to the next stored key of this provider when the active one is rate limited |
| providers.*.decisions_path | string |  |  | config.toml | no | no | Path of the decisions endpoint for the typed judge |
| providers.*.headers.* | string |  |  | config.toml | no | no | Extra request header; a credential header is masked when shown |
| providers.*.models.*.price_input | float |  | 0-10000 | config.toml | no | no | Price per million input tokens |
| providers.*.models.*.image_input | bool |  | true\|false | config.toml | no | no | The model accepts images |
| providers.*.models.*.price_output | float |  | 0-10000 | config.toml | no | no | Price per million output tokens |
| providers.*.models.*.price_cache_read | float |  | 0-10000 | config.toml | no | no | Price per million cached input tokens read |
| providers.*.models.*.price_cache_write | float |  | 0-10000 | config.toml | no | no | Price per million input tokens written to the cache |
| providers.*.models.*.context_window | int |  | 1-100000000 | config.toml | no | no | Context window in tokens |
| judge.mode | enum | "auto" | auto\|remote\|off | config.toml | yes (remote<auto<off) | no | Decision layer: auto or remote (a configured source answers), off |
| judge.source | enum | "auto" | auto\|google\|jev | config.toml | no | no | Which source answers: auto picks per use, or google, or jev |
| judge.provider | enum | "auto" | auto\|vercel\|cloudflare-ai-gateway\|tokenrouter\|openrouter\|google\|typesafe\|opencode-go\|opencode | config.toml | no | no | The one decision provider to use; auto takes the family's own provider, then the list order |
| judge.redact | string[] | [] |  | config.toml | no | no | Regular expressions removed from cards before they leave |
| judge.timeout_ms | int | 2000 | 500-30000 | config.toml | no | no | Milliseconds one decision request may take |
| judge.batch_timeout_ms | int | 10000 | 1000-120000 | config.toml | no | no | Milliseconds one batch request may take |
| judge.cooldown_s | int | 60 | 0-3600 | config.toml | no | no | Seconds of pause after a source fails |
| judge.concurrency | int | 8 | 1-32 | config.toml | no | no | Requests of one call sent at once |
| judge.decide_per_turn | int | 3 | 0-20 | config.toml | no | no | Most decide calls the model makes in one turn; 0 removes the tool |
| judge.context_tokens | int | 1500 | 200-4000 | config.toml | no | no | Size of the harness context block |
| judge.unsure_low | float | 0.3 | 0-1 | config.toml | no | no | A yes/no answer with P(true) at or below this is no |
| judge.unsure_high | float | 0.9 | 0-1 | config.toml | no | no | A yes/no answer with P(true) at or above this is yes |
| judge.google.unsure_low | float |  | 0-1 | config.toml | no | no | The no bound for Gemini Decision answers; unset uses judge.unsure_low |
| judge.google.unsure_high | float |  | 0-1 | config.toml | no | no | The yes bound for Gemini Decision answers; unset uses judge.unsure_high |
| judge.jev.unsure_low | float |  | 0-1 | config.toml | no | no | The no bound for Jev answers; unset uses judge.unsure_low |
| judge.jev.unsure_high | float |  | 0-1 | config.toml | no | no | The yes bound for Jev answers; unset uses judge.unsure_high |
| judge.cascade | bool | true | true\|false | config.toml | no | no | An unsure judge answer goes to the reviewer model for that question |
| context.compact_at | float | 0.6 | 0-1 | config.toml | no | no | Share of the context window at which history is compacted |
| context.compact_hard | float | 0.9 | 0-1 | config.toml | no | no | Share of the context window at which the kernel compacts hard from the log |
| context.memory_budget | int | 1500 | 0-100000 | config.toml | no | no | Tokens of memory injected per turn |
| context.shell_output_max | int | 4000 | 200-1000000 | config.toml | no | no | Characters of shell output kept; the rest goes to blobs |
| context.stub_after_turns | int | 10 | 2-100 | config.toml | no | no | Turns after which a long tool result is stubbed by rule |
| plan.enforce | bool | true | true\|false | config.toml | yes (true) | no | Require a plan before the first change of each turn |
| plan.steps_at | float | 0.12 | 0-1 | config.toml | yes (lower) | no | Rule score from which numbered steps are required |
| plan.judge_wait_ms | int | 1500 | 0-10000 | config.toml | no | no | Milliseconds the depth question may take; 0 selects the rule alone |
| plan.roles.orchestrator | bool | true | true\|false | config.toml | yes (true) | no | The orchestrator plans first |
| plan.roles.implementor | bool | true | true\|false | config.toml | yes (true) | no | The implementor plans first |
| plan.roles.worker | bool | true | true\|false | config.toml | yes (true) | no | The worker plans first |
| plan.roles.reviewer | bool | false | true\|false | config.toml | yes (true) | no | The reviewer plans first |
| plan.roles.utility | bool | false | true\|false | config.toml | yes (true) | no | The utility agent plans first |
| permissions.mode | enum | "manual" | manual\|auto | config.toml | no | no | manual asks per the lists below; yolo is set per project with /mode |
| permissions.deny | string[] | ["shell(rm -rf *)", "shell(git push --force*)"] |  | config.toml | no | no | Patterns always refused; global and project lists are joined |
| permissions.ask | string[] | ["shell(*)", "write(*)", "edit(*)"] |  | config.toml | yes (superset) | no | Patterns that ask first |
| permissions.allow | string[] | ["read(*)", "search(*)", "shell(git status)", "shell(git diff*)"] |  | config.toml | yes (subset) | no | Patterns allowed without asking |
| routing.difficulty.files | float | 0.25 | 0-1 | config.toml | no | no | Weight of the number of files |
| routing.difficulty.lines | float | 0.2 | 0-1 | config.toml | no | no | Weight of the number of lines |
| routing.difficulty.importers | float | 0.2 | 0-1 | config.toml | no | no | Weight of the number of importers |
| routing.difficulty.new_dependency | float | 0.15 | 0-1 | config.toml | no | no | Weight of a new dependency |
| routing.difficulty.risk_path | float | 0.1 | 0-1 | config.toml | no | no | Weight of a risky path |
| routing.difficulty.prior_failure | float | 0.1 | 0-1 | config.toml | no | no | Weight of a prior failure |
| routing.difficulty.risk_patterns | glob[] | ["**/auth/**", "**/crypto/**", "**/migrations/**", "**/*.env*"] |  | config.toml | no | no | Globs of risky paths |
| mcp.servers.*.enabled | bool | false | true\|false | config.toml | no | no | Off until enabled |
| mcp.servers.*.command | string |  |  | config.toml | no | no | Command that starts a stdio server |
| mcp.servers.*.args | string[] | [] |  | config.toml | no | no | Arguments of the command |
| mcp.servers.*.url | string |  |  | config.toml | no | no | Endpoint of an HTTP server |
| mcp.servers.*.headers.* | string |  |  | config.toml | no | no | Request header; a credential header is masked when shown |
| mcp.servers.*.env.* | string |  |  | config.toml | no | no | Environment variable passed to the server |
| mcp.servers.*.default | enum | "ask" | allow\|ask\|deny | config.toml | no | no | What a tool not listed below gets |
| mcp.servers.*.allow | string[] | [] |  | config.toml | yes (subset) | no | Tool names allowed without asking |
| mcp.servers.*.ask | string[] | [] |  | config.toml | yes (superset) | no | Tool names that ask first |
| mcp.servers.*.deny | string[] | [] |  | config.toml | no | no | Tool names always refused |
| mcp.servers.*.trust_hints | bool | false | true\|false | config.toml | yes (false) | no | Trust the server's read-only and destructive tool hints; off treats every tool as mutating |
| hooks.event | enum |  | session_start\|user_prompt\|pre_tool\|post_tool\|gate_result\|subagent_start\|subagent_stop\|pre_git\|pre_compact\|turn_end\|session_end\|checkpoint\|memory_write | config.toml | no | no | Event the hook runs on |
| hooks.match | string |  |  | config.toml | no | no | Tool or command pattern the hook applies to |
| hooks.run | string |  |  | config.toml | no | no | Command to run |
| hooks.agent | string |  |  | config.toml | no | no | Agent to start instead of a command; boundary events only |
| hooks.timeout_ms | duration | 5000 | 1-600000 ms | config.toml | no | no | Milliseconds before the hook is stopped |
| hooks.fail_closed | bool | false | true\|false | config.toml | yes (true) | no | On pre_tool and pre_git, a timeout, crash or bad exit denies instead of allowing |
| cache.enabled | bool |  | true\|false | config.toml | no | no | Use prompt caching; unset falls through to the provider default |
| cache.ttl | duration |  | 60000-86400000 ms | config.toml | no | no | How long a cached prefix lives |
| cache.breakpoints | enum |  | auto\|tools\|tools+system\|off | config.toml | no | no | Where cache breakpoints are placed |
| cache.min_prefix_tokens | int |  | 0-1000000 | config.toml | no | no | Smallest prefix worth caching, in tokens |
| memory.unfiltered_max | int | 5 | 0-20 | config.toml | no | no | Memories injected unfiltered when no judge answers |
| memory.recall.weights.line | float | 1.0 | 0-100 | config.toml | no | no | bm25 weight of a recall row's one-line summary |
| memory.recall.weights.body | float | 0.5 | 0-100 | config.toml | no | no | bm25 weight of a recall row's body |
| memory.recall.weights.keys_path | float | 2.0 | 0-100 | config.toml | no | no | bm25 weight of the path keys |
| memory.recall.weights.keys_symbol | float | 2.0 | 0-100 | config.toml | no | no | bm25 weight of the symbol keys |
| memory.recall.weights.keys_tag | float | 1.5 | 0-100 | config.toml | no | no | bm25 weight of the SOT tag keys |
| memory.sources.markdown | string[] | ["TEFF.md", "docs/**/*.md"] |  | config.toml | no | no | Globs under the project root indexed as markdown recall sources |
| memory.recall.weights.keys_meta | float | 1.0 | 0-100 | config.toml | no | no | bm25 weight of the role, run and kind keys |
| memory.compile.idle_minutes | int | 10 | 0-1440 | config.toml | no | no | Compile memory after this many idle minutes; 0 is off |
| memory.compile.every_turns | int | 0 | 0-10000 | config.toml | no | no | Compile memory every this many turns; 0 is off |
| memory.compile.session_end | bool | true | true\|false | config.toml | no | no | Compile memory when the session ends |
| memory.compile.before_compaction | bool | true | true\|false | config.toml | no | no | Compile memory before the context is compacted |
| memory.archive.enabled | bool | true | true\|false | config.toml | no | no | Move raw memory files older than after_days into a zip |
| memory.archive.after_days | int | 30 | 1-3650 | config.toml | no | no | Age in days after which raw memory files are archived |
| memory.archive.roots | string[] | [] |  | config.toml | no | no | Globs of raw memory files to archive; empty is the library's handoff and transcript export folders |
| memory.archive.db_rows | bool | false | true\|false | config.toml | no | no | Also archive raw turn, message and tool rows older than after_days |
| memory.archive.out | string | "" |  | config.toml | no | no | Folder of the archive zips; empty is <library>/archive/ |
| memory.archive.compiled | string | "" |  | config.toml | no | no | Folder of the compiled files; empty is <out>/compiled/ |
| memory.archive.tracked | bool | false | true\|false | config.toml | no | no | Allow archiving files git tracks clean in HEAD |
| memory.recall.floor | float | 1.0 | 0-100 | config.toml | no | no | Lowest bm25 score a recalled note needs to count as a match |
| memory.support_check | bool | false | true\|false | config.toml | no | no | Check an answer's claims against the notes recalled in the turn |
| memory.failures.days | int | 30 | 1-365 | config.toml | no | no | Days a failure stays in the failures view |
| memory.mode | enum | "auto" | auto\|on_request\|off | config.toml | no | no | Whether the model gets the memory tool: auto, on_request or off |
| memory.sieve.pass_at | float | 0.3 | 0.01-0.99 | config.toml | no | no | Lowest probability of yes at which the sieve keeps a record |
| memory.sieve.shape | enum | "instructions" | instructions\|input | config.toml | no | no | Where the sieve puts a record: its own field or inside the question input |
| memory.exhaustive_max_cards | int | 1000 | 0-100000 | config.toml | no | no | Stores of at most this many records are read whole by memory ask |
| memory.compile.at_checkpoint | bool | true | true\|false | config.toml | no | no | Write memory from the span at each checkpoint |
| harness.rtk | bool | true | true\|false | config.toml | no | no | Rewrite shell commands to reduce output |
| harness.rtk_update | bool | true | true\|false | config.toml | no | no | Check once a day for a newer RTK and install it |
| harness.cut | bool | true | true\|false | config.toml | no | no | Shape long tool and shell output within hard caps |
| harness.read_trim | bool | true | true\|false | config.toml | no | no | Outline and point to unchanged file reads |
| harness.search_shape | bool | true | true\|false | config.toml | no | no | Collapse search results |
| harness.stubs | bool | true | true\|false | config.toml | no | no | Replace stale tool results with blob references |
| harness.compaction | bool | true | true\|false | config.toml | no | no | Compact history before rotating the session |
| harness.memory_inject | bool | true | true\|false | config.toml | no | no | Retrieve memories into the turn context |
| harness.prompt.output_rules | bool | true | true\|false | config.toml | no | no | Include output style rules in the system prompt |
| harness.prompt.instructions | bool | true | true\|false | config.toml | no | no | Include project and global instruction files |
| harness.prompt.sot | bool | true | true\|false | config.toml | no | no | Include source-of-truth vocabulary |
| harness.prompt.skills_index | bool | true | true\|false | config.toml | no | no | Include the enabled skill index |
| harness.prompt.memory | bool | true | true\|false | config.toml | no | no | Include retrieved memories in the prompt |
| harness.prompt.turn_state | bool | true | true\|false | config.toml | no | no | Include agent and clock turn state |
<!-- schema:end -->
