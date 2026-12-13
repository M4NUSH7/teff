<!-- [SOT:docs:user-pages] Workflows and the run kernel. -->
# Workflows

A workflow is the process around the model: who plans, who reviews, which commands check the work and how it is committed. Settings live in `workflow.toml`, globally in `~/.teff/` or per project in `.teff/`. A [preset](agents.md#presets) supplies the starting values.

## Workflow files

A workflow file is a named set of settings you can reuse. It can `extends` a preset or another file, and lives in `.teff/workflows/` or `~/.teff/workflows/`.

```text
teff workflow new mine --from solo
teff workflow check
teff workflow show
teff workflow keys
```

`new` writes a file (`--global` for the user folder). `check` names every problem with file, line, key, value found and value accepted. `show` prints the resolved workflow and where each value comes from. `keys` prints the key reference, or a JSON Schema with `--json`.

Select a file by name with `preset` in `workflow.toml`. Inside a file, keys are written without the `workflow.` prefix, a `[config]` table holds `config.toml` keys, and `[[hooks]]` adds hooks. Tables merge key by key; a list replaces the list below it. In a session, `/workflow` edits the project's settings and `/workflow-global` those of every project.

A `[[stage]]` entry adds your own step after `plan`, `work`, `check` or `verify`: give it an `id` and either a command (`run`) or an agent. A blocking stage that fails gets `max_rounds` tries.

## Checks and review

| Key | Meaning |
|---|---|
| `workflow.checks.typecheck`, `workflow.checks.lint`, `workflow.checks.test` | Your commands; teff runs them itself |
| `workflow.checks.test_at_end` | `affected`, `full` or `off`: tests after a plan's last task |
| `workflow.checks.security.enabled` | Security scan of the review step |
| `workflow.review.when` | `per_task`, `per_wave`, `per_plan` or `off` |
| `workflow.review.independent_model` | The reviewer uses another model than the author |
| `workflow.review.diff_check` | Files changed without a recorded edit: `off`, `warn` or `block` |

```toml
[checks]
typecheck = "cargo check"
test = "cargo test"

[review]
when = "per_task"
```

## Settings profile

`workflow.profile` picks which roles fall back to your lead model (`workflow.roles.default`) and which to your worker model (`workflow.roles.worker`). It never names a model. A role with its own list keeps it, except that `quality` also puts the worker on the lead model.

| Profile | Lead model |
|---|---|
| `economy` | Orchestrator and reviewer |
| `balanced` (default) | Orchestrator, implementor and reviewer |
| `quality` | Every role |

## The run kernel

With `workflow.kernel.enabled` on (off by default), teff drives a request through fixed steps and saves its state at each one.

```text
teff config workflow.kernel.enabled true --project
teff run "add refresh tokens to auth"
```

Each request has a size. It only grows during a run.

| Size | Steps | When |
|---|---|---|
| Small | work, check | Default |
| Medium | work, check, checkpoint | Two or more files changed, or the paths have declared checks |
| Large | plan, work, check, verify, checkpoint | Plan mode, or the chance it needs a plan reaches `workflow.kernel.plan_at` |

- **Plan**: a checklist in `.teff/plans/<session>.md`. A Large run repeats the last four steps for each milestone.
- **Check**: teff runs the declared commands itself and records each result.
- **Verify**: a fresh reviewer reads the diff and returns findings.
- **Checkpoint**: the evidence is checked, the work is committed, the plan is ticked and one fact is kept.

A milestone gets `workflow.kernel.check_rounds` check rounds and `workflow.kernel.verify_rounds` verify rounds. With `workflow.kernel.escalate` on (default), a milestone that keeps failing climbs a ladder, one step per failed round:

1. more reasoning effort for the implementor;
2. one consult with the lead agent, shown the failing output;
3. the next model in the role's list, from the next checkpoint;
4. pause, saying what was tried.

A step that cannot apply, such as a model switch with one model listed, is skipped. Repeating one tool call, or several turns without a write or a new result, gets the run steered back.

## Budget, pause and resume

The session budget is `workflow.budget.session_usd`. At 70 and 85 percent of it the model is told to wrap up; at 100 percent the run pauses. A run also pauses on a failure it cannot get past. Continue the latest unfinished run of the project with:

```text
teff run --resume
```

`teff run` exits 0 when done, 1 when failed and 3 when paused.

## Related

[agents.md](agents.md), [settings.md](settings.md) and [the example files](examples/workflows/).
