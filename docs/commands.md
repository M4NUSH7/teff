# Commands

The block below is generated from the command table: regenerate it with `teff config commands --md` and do not edit it by hand.

<!-- commands:begin -->

## /model

Choose the main and role models

| Child | What it does | Runs |
|---|---|---|
| `main` | The model every role uses unless it sets its own | the primary |
| `orchestrator` | The model that plans and talks to you | the primary |
| `implementor` | The model that writes the code | the primary |
| `worker` | The model for small delegated tasks | the primary |
| `reviewer` | The model that reviews and judges the work | the primary |
| `utility` | The model for titles, summaries and memory | the primary |
| `decision` | How decisions are judged: source, mode and consent | the primary |

## /settings

Search and change settings

Aliases: `/config`

| Child | What it does | Runs |
|---|---|---|
| `models` | Models and their effort | the primary |
| `harness` | What teff adds around the model, one toggle each | the primary |
| `output` | Output style and how much teff prints | the primary |
| `workflow` | Roles, routing, gate and checks | the primary |
| `cache` | Prompt caching per agent type | the primary |
| `hooks` | Hooks and their last result | the primary |

## /session

Start, resume, compact or end a session

| Child | What it does | Runs |
|---|---|---|
| `new` | Start a fresh session | `/new` |
| `resume` | Reopen an earlier session | `/resume` |
| `compact` | Compact the context now | `/compact` |
| `handoff` | Write a handoff document | `/handoff` |
| `quit` | End the session | `/quit` |

## /context

What fills the context window and what it costs

| Child | What it does | Runs |
|---|---|---|
| `usage` | What fills the context window | the primary |
| `budget` | Show spend, output caps and cache health | `/budget` |
| `stats` | Spend, cache, calls and speed by scope and window | `/stats` |

## /agents

Running agents, orchestrators and replies

| Child | What it does | Runs |
|---|---|---|
| `list` | Running and queued agents | the primary |
| `orchestrator` | List or switch orchestrator sessions | `/orchestrator` |
| `stop` | Remove an orchestrator session | `/orchestrator-kill` |
| `reply` | Answer an agent's open message | `/reply` |
| `batch` | Run a file of independent tasks as one batch | `/batch` |
| `direct` | Run a prompt without the planning question | `/direct` |

## /workflow

Waves, gates, git rules and branches

| Child | What it does | Runs |
|---|---|---|
| `waves` | The wave plan and each wave's state | `/waves` |
| `gate` | Gate bands, decisions, calibration, routing | `/gate` |
| `git` | Show branch, changes and git policy | `/git` |
| `branches` | List local branches with owner and neverprune | `/branches` |
| `neverprune` | Keep a branch from pruning: true or false | `/neverprune` |

## /memory

What teff remembers about this project

| Child | What it does | Runs |
|---|---|---|
| `show` | Browse the project's compiled memories | the primary |
| `compile` | Compile decisions and failed turns into memories | `/compile-memory` |
| `sot` | Edit the project's source-of-truth keywords | `/sot` |

## /skills

Browse, hide and show skills

| Child | What it does | Runs |
|---|---|---|
| `browse` | List every skill | the primary |
| `hide` | Hide a skill from the next session | the primary |
| `show` | Show a hidden skill again | the primary |

## /mcp

MCP servers and their tools

| Child | What it does | Runs |
|---|---|---|
| `add` | Add an MCP server | the primary |
| `remove` | Remove an MCP server | the primary |
| `list` | List servers and toggle their tools | the primary |

## /providers

Providers, API keys and the decision source

Aliases: `/login`, `/provider`

| Child | What it does | Runs |
|---|---|---|
| `add` | Add a provider and its API key | the primary |
| `check` | Check that a provider answers | the primary |
| `remove` | Remove a provider and its key | the primary |
| `decisions` | Choose the typed-decision source and its key | `/providers-decisions` |
| `wipe-credentials` | Delete every stored key and custom provider | `/wipe-credentials` |

## /permissions

What teff may do without asking

| Child | What it does | Runs |
|---|---|---|
| `mode` | Show or set the permission mode | `/mode` |
| `rules` | List and edit learned approvals | the primary |

## /help

Commands, keys and health checks

| Child | What it does | Runs |
|---|---|---|
| `keys` | The keys and what they do | the primary |
| `doctor` | Check the installation and project | `/doctor` |

<!-- commands:end -->
