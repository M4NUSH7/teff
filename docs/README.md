# teff documentation

| Document | What it covers |
|---|---|
| [`../README.md`](../README.md) | Install, first run, commands, configuration layers |
| [`providers.md`](providers.md) | Adding providers, where keys are kept, named keys and failover |
| [`decisions.md`](decisions.md) | Typed decisions and what leaves your machine |
| [`agents.md`](agents.md) | Agents, agent files, trust and presets |
| [`workflows.md`](workflows.md) | Workflow files, checks and review, and the run kernel |
| [`memory.md`](memory.md) | What is remembered, where, and how to delete it |
| [`code.md`](code.md) | What the agent can ask about the code and its history |
| [`settings.md`](settings.md) | Every key of `workflow.toml` and `config.toml`: type, default, range. Generated from the binary and checked by a test |
| [`commands.md`](commands.md) | Every slash command and its children. Generated from the binary |
| [`examples/workflows/`](examples/workflows/) | Complete workflow files for common setups. The test suite loads each one |
| [`adr/`](adr/) | Architecture decision records that describe product behaviour |
| [`history/README.md`](history/README.md) | How teff evolved, release by release |

## The first screen

teff opens on a full screen. Before the first message it shows the logo and, in the middle, the prompt, with the foot row under it: the name of the session if it has one, the folder and branch, and `/ commands`. A small window gets a small logo, and a very small one none. After the first message the logo goes, the conversation fills the screen above and the prompt stays below it, with the foot row under the prompt. Type `/` for the commands, `ctrl+t` for the panel of agents and shell commands, and `/settings` for the controls. The pages that describe it are [`commands.md`](commands.md) (commands, keys and shell forms), [`settings.md`](settings.md) (the settings screen and where a change is written) and [`agents.md`](agents.md) (the panel). A terminal that cannot take escape sequences, or `general.screen = "inline"`, gets the inline screen instead; it has no panel, find, copy mode or command palette.

These documents describe the product. They never name an agent tool, and they name a provider or a model only as data. How teff itself is built is not documented here: see `CONTRIBUTING.md`.
