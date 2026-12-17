# Commands

The block below is generated from the command table: regenerate it with `teff config commands --md` and do not edit it by hand.

<!-- commands:begin -->

## /new

Start a fresh session

## /resume

Open an earlier session

## /model

Choose the models

## /settings

Change how teff works

Aliases: `/config`

## /compact

Shrink the context now

## /providers

Connect model providers

Aliases: `/login`, `/provider`

| Child | What it does | Runs |
|---|---|---|
| `add` | Add a provider and its API key | the primary |
| `check` | Check that a provider answers | the primary |
| `remove` | Remove a provider and its key | the primary |

## /agents

Running agents and replies

| Child | What it does | Runs |
|---|---|---|
| `reply` | Answer an agent's open message | `/reply` |
| `batch` | Run a file of independent tasks as one batch | `/batch` |
| `direct` | Run a prompt without the planning question | `/direct` |

## /context

What fills the context, and the cost

## /permissions

What teff may do without asking

## /memory

What teff remembers here

| Child | What it does | Runs |
|---|---|---|
| `compile` | Compile decisions and failed turns into memories | `/compile-memory` |
| `keywords` | Edit the project's source-of-truth keywords | `/sot` |

## /skills

Show and hide skills

## /mcp

MCP servers and their tools

| Child | What it does | Runs |
|---|---|---|
| `add` | Add an MCP server | the primary |

## /workflow

Waves, gate, git and branches

| Child | What it does | Runs |
|---|---|---|
| `waves` | The wave plan and each wave's state | `/waves` |
| `gate` | Gate bands, decisions, calibration, routing | `/gate` |
| `git` | Show branch, changes and git policy | `/git` |
| `branches` | List local branches with owner and neverprune | `/branches` |

## /handoff

Write notes for the next session

## /help

Keys, commands and a health check

| Child | What it does | Runs |
|---|---|---|
| `keys` | The keys and what they do | the primary |
| `commands` | The commands and what they do | the primary |
| `health` | Check the installation and project | `/doctor` |

## /quit

End teff

<!-- commands:end -->
