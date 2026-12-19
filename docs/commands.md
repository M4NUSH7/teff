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
| `/rename` | the new name of the session, at most 60 characters; without one, a row opens to type it; an empty name removes the name |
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

Commands without arguments refuse one: they change nothing and say so.

### What the `/` list shows

The `/` list shows commands and their children, and nothing else: no settings, skills, agents or models. It is as wide as the prompt and shows 10 rows, then `+N more`. Each row is the name and one line of what it does; when the line is too long, the chosen row's whole line shows under the list.

Type a word that is not a command but the name or a keyword of a setting, and the list gives one row: `/settings` with the tab and `"word" is set there`. `Enter` opens that screen with your word in its search row. The same holds for a skill (`/skills`), an agent (`/agents`) and a model (`/model`).

### `/rename`

`/rename NAME` gives the session a name, up to 60 characters. Without a name it opens one row, `Name`, ready to type. An empty name removes it. The name shows in the foot row, in the title of the terminal and in every list of sessions; it is kept when you resume the session. In the list of `/resume`, `ctrl+r` renames the chosen session. `/name` and `/title` do the same.

### `/resume`

`/resume` opens the earlier sessions, newest first, with their times in your own time zone (`today 14:32`, `yesterday`, `12 Dec`). The one you choose is drawn as it was: your messages, the answers, each tool row with its counts, and a failed tool with its reason. A faint row `resumed, 14:32` stands before what is new. At most 500 blocks are drawn; a row says how many older ones are left out. A change to a file is shown by its counts and not as a diff, because teff does not keep diffs.

### `/handoff` and `/compact`

Both take a few seconds and both show where they are on the working line above the prompt.

- `/handoff` shows `Handing over`, then `1 of 3, reading this session`, `2 of 3, writing the summary` and `3 of 3, saving the file`. When it ends, the conversation says `The notes for the next session are written` and the path of the file under it. Then `/new`, and ask teff to read that file. `ctrl+c` stops it and writes no file. The helper model has 60 seconds: if it is too slow or fails, the file is still written without the summary paragraph, and the result says so.
- `/compact` shows `Compacting` and `the older messages`. When it ends, the conversation says `The context is smaller` and how full it was and is now, in percent, or in tokens when the size of the model's window is not known. `ctrl+c` stops it.

You can type while either runs. Your message waits, like a message sent during an answer.

### Two editors of the roles

`/workflow roles` edits the roles, routing, gate and checks of this project, in `.teff/workflow.toml`. `/workflow-global` (the same screen as `/settings workflow`) edits the same for every project, in `~/.teff/workflow.toml`. A bare `/workflow` opens the waves, not an editor.

## Keys of the full screen

`/help keys` prints this table. The panel of agents, shell commands and sessions has its own keys, in [agents.md](agents.md).

**Writing**

| Key | What it does |
|---|---|
| `enter` | send the message, or run the command picked in the `/` list; in a menu, choose the row |
| `alt+enter` | start a new line in the input |
| `/` | list the commands; keep typing to narrow the list |
| `!` | run a shell command as you, like `!ls`; end it with `&` to run it in the background, like `! npm run dev &` |
| `↑ ↓` | earlier messages; also move through the `/` list and the lines of the input |
| `tab` | complete the command picked in the `/` list; in a menu, the next group or tab |
| `esc` | clear the input, or leave the focused agent |

**Screen**

| Key | What it does |
|---|---|
| `ctrl+p` | open the command palette |
| `ctrl+t` | open the panel of agents, shell commands and sessions |
| `ctrl+f` | find in the conversation |
| `ctrl+y` | copy from the conversation |
| `ctrl+o` | read the whole text of a row |
| `pageup pagedown` | scroll the conversation |
| `PageUp and PageDown` | scroll the conversation by a page |
| `Home and End` | jump to the start or the end of the conversation |
| `mouse wheel` | scroll the conversation |
| `shift + mouse` | select text with the terminal's own selection |

**Control**

| Key | What it does |
|---|---|
| `shift+tab` | switch the permission mode |
| `ctrl+c` | interrupt the turn; press twice to quit |
| `alt+1 to alt+9` | switch to that session |

**In every menu**

| Key | What it does |
|---|---|
| `type` | search the rows |
| `← →` | change a value |
| `ctrl+d` | remove the row, in a menu that lists it |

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

## When something goes wrong

Every problem is a note in the conversation with three parts: what happened in bold, why in dim text, and under it `Next`, the step to take. The words below are the ones on the screen. A word in braces is filled in by teff.

| What happened | Why | What to do |
|---|---|---|
| `Not run: {command}` | `Your rule "{rule}" never allows this.` | `/permissions shows the rule` |
| `Not changed: {path}` | `teff asks for a plan before it changes a file.` | nothing to do; the model was told to write the plan first |
| `Not run: {command}` | `You said no.` | tell teff what to do in its place |
| `{Tool}  {target}  exit {n}` | the last 5 rows of the command's output | read the rows; ask teff to fix it, or run it yourself with `!` |
| `You stopped this answer` | you pressed `ctrl+c` | send a message to go on |
| `Stopped after {2 minutes}: {command}` | `A command may run for {2 minutes}.` | end the command with `&` to run it in the background |
| `Paused until {14:32}` | `{Provider} allows no more requests before then. teff goes on by itself.` | wait, or `/model` to use another model |
| `Paused for {31 s}` (a wait under two minutes) | `{Provider} allows no more requests before then. teff goes on by itself.` | wait, or `/model` to use another model |
| `Paused: this run has used its budget` | `{$5.00} of {$5.00} is spent.` | `/settings budget` to raise it, then send a message |
| `The model sent an empty answer` | `It ended without text and without a tool.` | send the message again, or `/model` to use another one |
| `The connection broke while the answer came in` | `The text above is what arrived. teff tried {3} times.` | check the network, then send "go on" |
| `{Provider} refused the key` | `The key that ends in {4f2a} is not valid ({401}).` | `/providers` to enter a new one |
| `{Provider} has a problem` | `Its server answered {500}. teff tried {3} times.` | try again in a minute, or `/model` to use another model |
| `{Provider} refused the request` | `It said: "{sentence}"` | `/model` to use another model |
| `Your {Provider} allowance is used up` | `It said: "{sentence}"` | `/model` to use another model |
| `The conversation is too long for this model` | `It holds {212k} tokens and the model takes {200k}.` | `/compact` to shrink it, or `/new` to start again |
| `The handoff was not written` | `{why}` and `This session goes on as before.` | `/handoff` to try again |
| `{Label} was not changed` | `{why}` | `{what is allowed}`: the note names the values the setting takes |

A few notes are not faults. A background command that ends says `Background command ended: {command}` with `exit {n} after {2m 4s}`; `ctrl+t` shows its output. A value you set in the file that the screen does not offer shows with a yellow mark and `your own value, set in {file}`; `Left` and `Right` pick a shipped one.

## Shell commands

| You type | What happens |
|---|---|
| `!ls` | runs the command as you; its output is shown to you and goes to the agent with your next message |
| `!!ls` | the same, but the output is hidden from the agent |
| `! npm run dev &` | runs the command in the background and returns the prompt at once |

A command that ends in `&`, after a space and outside quotes, runs in the background. teff itself starts and lists the command: it appears in the Shell tab of the panel (`ctrl+t`) with its state, who started it and how long it has run. A background command ends with a line in the conversation, such as `job 3 ended: exit 0`.

Up to eight background commands run at once. To stop one, open the panel with `ctrl+t`, go to the Shell tab, select it and press `ctrl+d`. Press `Enter` on it to read its output.

## On the command line

These commands run in a terminal, outside a session.

### Projects

```text
teff projects list
teff projects open <name>
teff projects rm <name>
teff projects rm <name> --data
teff projects export <name> --out <dir>
```

`teff projects list` lists the registered projects with name, id, last opened time, whether the folder exists and its path. `teff projects open <name>` opens a session in that project. `teff projects rm <name>` removes the project and its pins from the registry and leaves the repository alone; `--data` also deletes the project's `.teff/state/` folder. `teff projects export <name>` copies `.teff/state/memory.teffdb` and `.teff/state/handoffs/` to an output folder, by default the current folder under the project folder name; `--out` picks another folder, and the project's own folder is refused. An exported copy is not upgraded.

### Running a prompt

```text
teff run <prompt>
teff run --resume
```

`teff run` runs one prompt to completion and prints the transcript; `--resume` continues the latest unfinished kernel run and takes no prompt. Exit code 0 is done, 1 is failed, 2 is bad arguments or a refused setting, 3 is paused by a rate limit or budget, and exit code 4 is blocked: the run ended with at least one denied action and the model's last message did not follow a successful tool call after the last denial. With exit code 4 the last line on stderr names how many actions were denied and the first command.

### Providers and decisions

```text
teff provider list
teff provider decisions
teff provider add <id>
teff provider check <id>
teff provider rm <id>
```

`teff provider list` shows every provider the session can find a key for, with its name, its state and where the key comes from: an environment variable name, `keychain` or `file`. It never prints a key. `teff provider decisions` prints the decision-provider list: one line per provider with its state, the family and the model found, and where the key comes from (the row's own, `/providers`, the environment or the keychain).

### Settings on a run

`teff config <key> <value>` validates the value before writing. A value the key does not accept is refused with the key's name, the range or choices and the file, and the file is not changed. An unknown key names the nearest keys.

`--set key=value` sets one key for a run only and is never written to a file. Every subcommand checks the pairs before it starts; an unknown key or a refused value ends the command with the refusal and exit 2. A merge directive is refused.
