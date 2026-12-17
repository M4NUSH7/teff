# Commands

The block below is generated from the command table: regenerate it with `teff config commands --md` and do not edit it by hand.

<!-- commands:begin -->

## /new

Start a fresh session

## /resume

Open an earlier session

## /rename

Give this session a name

Aliases: `/name`, `/title`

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

## What can follow each command

Type `/` to list the commands and keep typing to narrow the list. Words after a command name pick one of its children or are its argument. `/help NAME` shows one command. Children marked listed show in the `/` list; the others run when typed.

| Command | What can follow it |
|---|---|
| `/new` | nothing |
| `/resume` | nothing; opens the earlier sessions |
| `/rename` | the new name of the session |
| `/model` | `main`, `orchestrator`, `implementor`, `worker`, `reviewer`, `utility` or `decision`, to choose that role's model |
| `/settings` | a tab name (`essentials`, `models`, `work`, `git`, `context`, `screen`, `changed`), a key or any words to search; the older screens `harness`, `output`, `workflow`, `cache` and `hooks` |
| `/compact` | nothing |
| `/providers` | `add`, `check`, `remove`, `decisions` |
| `/agents` | `list`, `orchestrator`, `stop`, `reply`, `batch`, `direct` |
| `/context` | `usage`, `budget`, `stats` |
| `/permissions` | `mode`, `rules`, `manual`, `auto`, `yolo` |
| `/memory` | `show`, `compile`, `sot`, `keywords`, and the actions on one memory in [memory.md](memory.md), such as `search` and `delete` |
| `/skills` | `browse`, `hide`, `show` |
| `/mcp` | `add`, `remove`, `list` |
| `/workflow` | `waves`, `gate`, `git`, `branches`, `neverprune`, `roles` |
| `/handoff` | nothing |
| `/help` | `keys`, `commands`, `health`, or a command name |
| `/quit` | nothing |

### Two editors of the roles

`/workflow roles` edits the roles, routing, gate and checks of this project, in `.teff/workflow.toml`. `/workflow-global` (the same screen as `/settings workflow`) edits the same for every project, in `~/.teff/workflow.toml`. A bare `/workflow` opens the waves, not an editor.

### Old names that still work

Every command name of earlier versions still runs, so scripts and habits keep working. The ones that moved:

| Old name | Now |
|---|---|
| `/clear` | `/new` |
| `/exit` | `/quit` |
| `/config` | `/settings` |
| `/login`, `/provider` | `/providers` |
| `/agent-config` and `/agent-config-<role>` | `/model` and `/model <role>` |
| `/harness`, `/cache`, `/hooks` | `/settings harness`, `/settings cache`, `/settings hooks` |
| `/output-style` | `/settings output` |
| `/usage` | `/context usage` |
| `/waves`, `/gate`, `/git`, `/branches` | `/workflow waves`, `/workflow gate`, `/workflow git`, `/workflow branches` |
| `/reply`, `/batch`, `/direct` | `/agents reply`, `/agents batch`, `/agents direct` |
| `/compile-memory`, `/sot` | `/memory compile`, `/memory keywords` |
| `/doctor` | `/help health` |

## Keys of the full screen

`/help keys` prints this table. The panel of agents, shell commands and sessions has its own keys, in [agents.md](agents.md).

| Key | What it does |
|---|---|
| `Enter` | send the message, or run the command picked in the `/` list |
| `Tab` | complete the command picked in the `/` list |
| `Up and Down` | move through the `/` list and the lines of the input |
| `Esc` | clear the input, or leave the focused agent |
| `shift+tab` | switch the permission mode |
| `!` | run a shell command as you, like `!ls` |
| `ctrl+c` | interrupt the turn; press twice to quit |
| `ctrl+d` | quit when the input is empty |
| `alt+enter` | start a new line in the input |
| `ctrl+t` | open the panel of agents, shell commands and sessions |
| `ctrl+p` | open the command palette |
| `ctrl+f` | find in the conversation |
| `ctrl+y` | copy from the conversation |
| `ctrl+o` | read the whole text of a row |
| `PageUp and PageDown` | scroll the conversation by a page |
| `Home and End` | jump to the start or the end of the conversation |
| `mouse wheel` | scroll the conversation |
| `shift + mouse` | select text with the terminal's own selection |
| `/` | list the commands; keep typing to narrow the list |
| `! ... &` | run a shell command in the background, like `! npm run dev &` |

The foot row under the prompt shows the folder and branch on the left. On the right it shows `/ commands` and, while something runs, how many subagents and shell commands are running with `ctrl+t` to open them.

```text
┃ Ask anything... "Fix the failing tests"
╹
~/work/app:main                      2 subagents · 1 shell  ctrl+t  / commands
```

### Keys in every menu

Every menu (settings, models, sessions, the command palette) uses the same keys:

| Key | What it does |
|---|---|
| `Up`, `Down`, `PageUp`, `PageDown`, `Home`, `End` | move through the rows |
| `Enter` | choose the row; on a toggle or slider, save it |
| `Esc` | clear the search text if there is any, otherwise close the menu |
| `Tab`, `shift+tab` | next and previous tab, in a menu that has tabs |
| any text | search the rows |
| `ctrl+u` | clear the search text |
| `Left`, `Right`, `Space` | move a slider or flip a toggle on the selected row |
| `y`, `n` | answer a yes or no question |

The keys a menu adds are listed in its foot row.

## Shell commands

| You type | What happens |
|---|---|
| `!ls` | runs the command as you; its output is shown to you and goes to the agent with your next message |
| `!!ls` | the same, but the output is hidden from the agent |
| `! npm run dev &` | runs the command in the background and returns the prompt at once |

A command that ends in `&`, after a space and outside quotes, runs in the background. teff itself starts and lists the command: it appears in the Shell tab of the panel (`ctrl+t`) with its state, who started it and how long it has run. A background command ends with a line in the conversation, such as `job 3 ended: exit 0`.

Up to eight background commands run at once. To stop one, open the panel with `ctrl+t`, go to the Shell tab, select it and press `ctrl+d`. Press `Enter` on it to read its output.
