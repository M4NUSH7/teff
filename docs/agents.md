<!-- [SOT:docs:user-pages] Agents, agent files and presets. -->
# Agents and presets

An agent is a model with a role, a prompt and limits on what it may touch. The lead agent plans and talks to you; it can hand a task to other agents.

## Built-in agents

| Name | What it may do |
|---|---|
| `orchestrator` | Every tool; plans, talks to you and delegates |
| `implementor`, `worker` | Read, search, edit, write and run commands |
| `explore` | Read and search only |
| `reviewer` | Read, search and run commands; no writes |
| `utility` | No tools; titles, summaries and memory text |

Three ready-made files ship inside the program: `scout` (finds where something lives), `verifier` (checks finished work in a fresh context) and `scribe` (writes the reason for a span of work). Copy one and edit the copy; the copy wins by name.

## Agent files

One file holds one agent, named `<base>.<name>.toml`, where `<base>` is one of the six names above. It goes in `~/.teff/agents/` for all projects or `.teff/agents/` for one project. A project file overrides a global file, which overrides a built-in one, key by key. A name is 2 to 32 lower-case letters, digits or hyphens, and starts with a letter.

```toml
# .teff/agents/explore.finder.toml
description = "Finds where something lives."
effort = "low"
max_turns = 4
tools = ["read", "search"]
slash = true
prompt = "Answer the one question you are given with file and line ranges."
```

| Keys | Meaning |
|---|---|
| `description` | Shown in `/agents` |
| `models`, `effort` | Models tried in order; `low`, `medium` or `high` |
| `tools`, `read`, `write`, `exec`, `network`, `mcp` | Access; cut to what the base allows |
| `skills` | Skills preloaded into the prompt; the agent can load only these |
| `max_turns`, `budget_usd`, `budget_tokens` | Limits of one run |
| `deviation` | What happens when the agent leaves its task contract |
| `prompt`, `prompt_file` | Inline text or a file; not both |
| `returns` | `ranges`, `verdict`, `record` or `text` |
| `slash`, `spawnable` | Whether it has a command; whether the lead may start it |
| `may_spawn`, `id_prefix` | Agents it may start; letter of its display id |

An agent can never get more access than its base has. A key the file format does not know is an error that lists the accepted keys.

## Skills per agent

With `skills` set, the agent sees an index of only those skills and can load only those, from `.teff/skills/` or `~/.teff/skills/`. An empty list gives it no skill tool.

## The deviation key

`deviation` overrides the policy for one agent:

```toml
[deviation]
require_reason = "block"   # off, warn or block
on_unapproved = "stop"     # refuse, stop or kill
stop_after = 2             # unapproved deviations before it stops
main_contract = true       # run under its plan task's contract
```

The `strict` preset sets this on the orchestrator: a reason is required and one unapproved deviation ends it.

## Trust

Project agent files come from the repository, so teff does not let them widen access on their own. Until you approve them, the keys `tools`, `exec`, `network`, `write`, `mcp`, `read`, `prompt` and `prompt_file`, and a change of base, are ignored with a warning. Approve after you have read them:

```text
teff agents trust --status
teff agents trust
```

`trust` shows what the files would widen and asks once, at a terminal. A changed file asks again.

Agent files are not covered by `policy.lock`: a locked key does not restrict what a file sets. The base ceiling and the trust step are what limit a file.

## Using agents

Every agent with `slash = true` gets a command: `/<name> <task>` starts it on that task and returns at once. The result reaches the lead on your next turn. An orchestrator agent cannot be a command. `/agents` lists running and queued agents.

## The activity panel

On the full screen, `ctrl+t` opens a panel in the place of the prompt, and `ctrl+t` again closes it. When something is running, the foot row says so, for example `2 subagents · 1 shell  ctrl+t`. The panel has three tabs, and `Tab` and `shift+tab` (or `Right` and `Left`) move between them. It opens on Subagents, or on Shell when only a shell command is running.

| Tab | What it lists |
|---|---|
| Subagents | Every helper agent, running ones first, with what it is doing and how long it has run |
| Shell | Every shell command, yours and the agents', with its state and who started it; the last row opens a terminal |
| Sessions | The sessions of the lead agent |

Inside the panel:

| Key | What it does |
|---|---|
| `Up`, `Down`, `PageUp`, `PageDown` | move through the list; `Up` on the first row closes the panel |
| `Enter` | Subagents: follow that agent. Shell: read the output of that command. Sessions: switch to it |
| `ctrl+d` | interrupt the selected running agent, or stop the selected running shell command |
| `r` | answer the question of the selected agent, in the prompt |
| `y`, `n` | approve or deny what the selected agent asks to do outside its task |
| `Esc` | close the panel, or close the output of a command |

### Talking to a helper agent

Press `Enter` on an agent in the Subagents tab to follow it. The prompt then reads `Message <agent>...` and what you type goes to that agent instead of the lead. `Esc` on an empty prompt leaves the agent and talks to the lead again. An agent that has a question for you shows `?` and the question in its row: press `r` to answer it.

### Interrupting an agent

Select a running agent and press `ctrl+d`. The agent stops and its row shows it as interrupted. `ctrl+c` in the prompt interrupts the lead's turn.

### Switching sessions

In the Sessions tab, `Enter` on a row switches to that session of the lead agent.

### Opening a terminal

In the Shell tab, `Enter` on the last row, `Open a terminal`, gives the screen to a shell started in the project folder. `teff is waiting. Type exit to come back.` is shown. Type `exit` and teff takes the screen back. The same entry is in the command palette (`ctrl+p`).

The inline screen (`general.screen = "inline"`, or a terminal that does not take escape sequences) has no panel, no find, no copy mode and no command palette.

## Old agent tables

Earlier versions wrote agents as `[agents.name]` tables in `workflow.toml`. That form is refused now, with a message that names the key and the line. Move each table into a file by hand:

1. Make the agent file. A table in `~/.teff/workflow.toml` goes to `~/.teff/agents/`, and one in `.teff/workflow.toml` goes to `.teff/agents/`. Name the file `<base>.<name>.toml`. `<base>` is the table's `base` key; for a table named after a built-in, it is that name.
2. Write the table's keys as top-level keys of the file, and leave out `base`. Rename `prompt`, which is a file path, to `prompt_file`. Rename `prompt_text` to `prompt`. A sub-table such as `[agents.scout.deviation]` becomes `[deviation]`.
3. Delete the table from `workflow.toml`. In a table named after a built-in, `mcp` and `models` are role settings, so leave those two keys there.
4. For a project file, run `teff agents trust`.

Before, in `.teff/workflow.toml`:

```toml
[agents.scout]
base = "explore"
description = "Finds where something lives."
max_turns = 4
```

After, in `.teff/agents/explore.scout.toml`:

```toml
description = "Finds where something lives."
max_turns = 4
```

`teff agents migrate` does the same for every table at once.

## Presets

A preset is the starting set of workflow settings. Set it with `preset` in `workflow.toml`; the default is `classic`.

| Preset | In short |
|---|---|
| `classic` | Review after each task, affected tests, commit per task, asks before a push |
| `standard` | Plans run in waves, review per wave, CI checked per wave |
| `solo` | One developer: commit per task, never push |
| `strict` | Full tests, blocking checks, signed commits, decisions off |
| `docs` | Documentation: review per plan, no tests |

```toml
version = 2
preset = "solo"

[roles]
implementor = ["provider/model"]
```

Your own files and keys override the preset. See [workflows.md](workflows.md), [the examples](examples/workflows/) and [settings.md](settings.md).
