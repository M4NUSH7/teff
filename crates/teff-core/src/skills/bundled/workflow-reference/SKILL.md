---
name: workflow-reference
description: Reference for reading, editing and checking workflow, agent and hook files.
hook: Edit workflow, agent and hook files, then check them
invocation: auto
paths: [".teff/workflows/**", ".teff/agents/**"]
---

# Workflow reference

## Files

- Workflow files: `.teff/workflows/<name>.toml` in the project, `workflows/<name>.toml` in the global folder. A project file wins over a global one of the same name, and both win over a shipped one (`classic`, `docs`, `solo`, `standard`, `strict`).
- A workflow is chosen with `preset = "<name>"` in `.teff/workflow.toml`, or in `/workflow`.
- Agent files: `.teff/agents/{prefix}.{name}.toml`; the global folder has `agents/` with the same names.
- Hooks live in `config.toml`. A workflow file may also carry them.

## Workflow file

- `extends = "<name>"` names the base. A value set here replaces the base's value.
- One table per workflow key group, written without the `workflow` prefix: `[review]` with `when` sets `workflow.review.when`.
- `[config]` holds `config.toml` keys.
- `[[hooks]]` holds hook entries. Use it or hooks under `[config]`, not both.
- `preset` is not a key of a workflow file; use `extends`.

## Stages

An extra stage is a `[[stage]]` entry. It runs after one of the four insertion points: `plan`, `work`, `check`, `verify`.

| Key | Value |
|---|---|
| `workflow.stage.id` | `[a-z][a-z0-9-]{0,31}`, unique, not a built-in stage name or `checkpoint` |
| `workflow.stage.after` | `plan`, `work`, `check` or `verify` |
| `workflow.stage.run` | command to run |
| `workflow.stage.agent` | agent to start; give exactly one of run or agent |
| `workflow.stage.sizes` | list of `small`, `medium`, `large`; empty means all |
| `workflow.stage.gate` | `block` (default) or `advise` |
| `workflow.stage.max_rounds` | 1 to 10, default 3 |
| `workflow.stage.timeout` | `1s` to `1h`, default `10m` |

A blocking agent stage needs an agent that returns a verdict.

## Agent file

The prefix is `orchestrator`, `implementor`, `worker`, `explore`, `reviewer` or `utility`. It sets the base role and the most the agent may do. The name matches `[a-z][a-z0-9-]{1,31}`; a built-in role name takes only its own prefix.

| Key | Value |
|---|---|
| `description` | one line saying what the agent is for |
| `models` | list of `provider/model`, tried in order |
| `effort` | `low`, `medium` or `high` |
| `skills` | list of skills loaded into its prompt |
| `tools` | list of tools it may call |
| `read` | path globs it may read |
| `write` | path globs it may write |
| `exec` | shell commands it may run |
| `network` | `off`, `ask` or a list of hosts |
| `mcp` | list of MCP servers |
| `max_turns` | most model calls in one run |
| `budget_usd` | dollar cap of one run |
| `budget_tokens` | token cap of one run |
| `deviation` | table: `require_reason`, `on_unapproved`, `stop_after`, `main_contract` |
| `prompt` | inline prompt text; not with `prompt_file` |
| `prompt_file` | path of a prompt file; not with `prompt` |
| `returns` | `ranges`, `verdict`, `record` or `text` |
| `slash` | true gives the agent a `/name` command; default false |
| `spawnable` | false stops the lead starting it; default true |
| `may_spawn` | list of agents it may start; only a depth-0 agent spawns |
| `id_prefix` | one letter that starts its display id; default the base initial |

Default `returns`: `ranges` for explore, `verdict` for reviewer, `record` for worker and implementor, `text` for orchestrator and utility. Lists of access are cut to the base role's ceiling.

## Hooks

A `[[hooks]]` entry has `event`, an optional `match` (tool name, or git action on `pre_git`), exactly one of `run` or `agent`, `timeout_ms` (default 5000) and `fail_closed`.

The 13 events: `session_start`, `user_prompt`, `pre_tool`, `post_tool`, `gate_result`, `subagent_start`, `subagent_stop`, `pre_git`, `pre_compact`, `turn_end`, `session_end`, `checkpoint`, `memory_write`.

`pre_tool` and `pre_git` may block or rewrite. An agent hook is allowed only on the five boundary events: `turn_end`, `checkpoint`, `pre_compact`, `session_end`, `subagent_stop`. It never blocks, so it takes no `fail_closed`.

## Edit loop

1. Read the file. For a new one, run `teff workflow new <name> --from <base>`.
2. Make the edit.
3. Run `teff workflow check` and read each line as `file:line key: found, accepted`: where it is, which key, what is there and what is allowed.
4. Fix and run it again until it prints no problem.
5. Run `teff workflow show` to see what is on and off.

`teff workflow check` reads workflow files only. A bad agent file is reported as a warning when agents load. For the full reference use `teff workflow keys` or `help(topic)`. An agent file that widens access needs approval: the user runs `teff agents trust`.

## Limits

- A project file cannot weaken a blocking rule without approval; the looser value is ignored.
- A project agent file cannot widen an agent without approval: `tools`, `exec`, `network`, `write`, `mcp`, `read`, `prompt`, `prompt_file` and a changed prefix are ignored until then.
- A change is applied at the next boundary, never in the middle of a turn.
- Do not edit `.teff/trust` and do not approve anything yourself. Ask the user to approve.
