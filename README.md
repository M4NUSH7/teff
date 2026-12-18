# teff

teff is a terminal coding assistant with an interactive interface and a headless runner. It keeps sessions, project memory and usage in a global library, with optional settings in each project. Concise tool output and configurable roles help keep context small, optional typed decisions guide routing and checks, and permission modes control changes.

## Benchmarks

See [benchmarks.md](benchmarks.md). The architecture has changed massively since those runs, so they serve as reference only until newer results are published.

## Install

The [release page](https://github.com/M4NUSH7/teff/releases) supplies binaries and installers of v0.3.2 for Windows x64, Linux x64 and arm64, and macOS arm64.

| Path | Command | Needs |
|---|---|---|
| Windows installer | `irm https://github.com/M4NUSH7/teff/releases/latest/download/teff-installer.ps1 \| iex` | Nothing |
| Linux and macOS installer | `curl -LsSf https://github.com/M4NUSH7/teff/releases/latest/download/teff-installer.sh \| sh` | Nothing |
| Prebuilt through cargo | `cargo binstall --git https://github.com/M4NUSH7/teff teff` | Rust and cargo-binstall |
| From source | `cargo install --git https://github.com/M4NUSH7/teff teff` | Rust and a native build toolchain |

Installers put the binary in `~/.teff/bin` and add it to `PATH`. Open a new terminal if the command is not found.

## First run

Run these commands from your project directory:

```text
teff setup
teff provider add <id>
teff doctor
```

Setup creates the global directory and installs the command compressor. No model is downloaded. Setup offers a provider and a default model, and asks before any decision source may receive data; skip the separate provider command if you already added one during setup.

Use a provider ID from the catalogue. `teff provider add <id>` reads the provider's key from its environment variable or asks for it with input hidden and saves it in the OS keychain (or, if the keychain refuses, in a private credentials file, and says so). Keys are never stored in configuration files. For unattended setup, set the provider's key environment variable before adding it. See [providers](docs/providers.md).

Choose a default model when prompted, or use `teff config workflow.roles.default <provider/model>` with an available model. Roles without a list of their own fall back to it. `teff provider check <id>` checks the endpoint and its capabilities; `teff doctor` checks the installation and configuration.

Without network access to the compressor download, use `teff setup --offline <dir>`. That directory must contain the pinned command-compressor archive for your platform.

## Daily use

```text
teff
teff "add refresh tokens to auth"
teff run "add refresh tokens to auth"
teff resume
```

`teff` opens the interactive interface. `teff run` completes a task headlessly and prints the efficient transcript. A typical transcript looks like this:

```text
> add refresh tokens to auth

plan  4 tasks  gate yes 0.88
T1 worker  editing src/auth/refresh.ts
T2 impl    editing src/auth/session.ts
T1 review  (refresh.ts:42 failed typecheck)
T1 impl    editing src/auth/refresh.ts
T1 review  approved
commit     feat: add refresh token rotation
```

Status lines show actions, findings and check failures. Use `/output-style-descriptive` for reasoning and gate evidence, and `/output-style-efficient` to return to concise output. Diffs show old and new code side by side.

Shift+Tab cycles permission modes; `/mode` shows the current mode and `/mode manual`, `/mode auto` or `/mode yolo` sets it. Manual asks before actions, auto applies the gate's decisions, and yolo allows actions inside the project without asking; outside-project deletion and branch deletion remain restricted.

## Configuration and data

`TEFF_HOME` overrides the default `~/.teff` global directory. Two TOML files separate settings from process:

| File | Holds |
|---|---|
| `config.toml` | Machine settings, providers, permissions, decisions, context, memory, hooks, MCP servers and `[harness]` controls |
| `workflow.toml` (version 2) | Preset, roles, routing, checks, waves, git, repo, CI, kernel and budget |

Each file can live globally in `~/.teff/` and per project in `.teff/`. Layers, lowest first: built-in defaults, chosen preset, global file, project file, session (`--set key=value` or TUI toggles). Tables merge deeply, scalars override, and arrays replace except concatenated hooks and permission denies. `[merge]` supports array append/remove and table replacement. Global `[policy].lock` entries allow only stricter overrides; project access changes require hash-pinned trust approval.

A minimal `.teff/workflow.toml`:

```toml
version = 2
preset = "solo"

[roles]
implementor = ["provider/model"]
```

Replace `provider/model` with an available catalogue entry. The default preset is `classic`; `standard`, `solo`, `strict` and `docs` are also available. Each agent is its own file under `.teff/agents/` ([agents and presets](docs/agents.md)). See [workflows](docs/workflows.md), [workflow examples](docs/examples/workflows/) for team, offline, CI and documentation setups, and [the generated key tables](docs/settings.md) for the complete schema.

`teff config show --origin` explains each effective value. `teff config <key> <value>` writes globally; add `--project` to write locally. `teff config schema --md` prints keys, types, defaults and ranges; the same tables are in [docs/settings.md](docs/settings.md). `/harness` shows controls and their origins, toggles them for the session and saves them on request. Templates use `${vars.name}`, built-ins such as `${project.root}`, and `${env.NAME}` in marked keys; shell values are quoted and environment values are never persisted.

Legacy `workflow.json` v1 is read when no TOML exists at that layer, with a warning. `teff config migrate [--global] [--dry-run]` writes TOML, keeps `workflow.json.bak`, and selects the default preset. `teff config upgrade [--global] [--dry-run]` moves removed and renamed keys of an older file to their replacements and keeps `.bak` copies. There is no local model: decision sources are optional, answer only once you configure one, and every question has a fixed fallback ([decisions](docs/decisions.md)). What is remembered and how to delete it is in [memory](docs/memory.md). Memory: stage S1 (S3 evaluation comes with v0.3.1).

| Location | Contents |
|---|---|
| `~/.teff/TEFF.md` | Optional global instructions |
| `~/.teff/bin/` | Installed binaries |
| `~/.teff/skills/`, `agents/`, `workflows/`, `hooks/` | Global skills, agent files, workflow files and hooks |
| `~/.teff/library/index.db` | Project registry |
| `~/.teff/library/<name>-<hash8>/` | Sessions, usage, memory, blobs, handoffs and archives |
| `~/.teff/cache/`, `logs/` | Catalogue and schema caches, diagnostics |
| `TEFF.md` or `AGENTS.md` | Project instructions; `TEFF.md` wins when both exist |
| `.teff/skills/`, `.teff/agents/`, `.teff/workflows/`, `.teff/hooks/` | Project skills, agent files, workflow files and hooks |
| `.teff/sot.toml`, `.teffignore` | Source-of-truth keywords and index/search exclusions |

The library uses a hash of the canonical project path to distinguish projects with the same name. Sessions, databases, logs and caches stay outside the project. After moving a project, use `teff projects relink <name> <path>`.

## Shell commands

| Command | Purpose |
|---|---|
| `teff [prompt]`, `teff run <prompt>` | Interactive or headless task |
| `teff run --resume` | Continue the latest unfinished kernel run |
| `teff agents trust`, `teff agents migrate` | Approve project agent files; move old agent tables into files |
| `teff workflow new`, `check`, `show`, `keys` | Create, check and inspect workflow files |
| `teff resume [id]` | Resume the last or a named session |
| `teff setup [--offline <dir>]`, `teff doctor` | Install assets and check readiness |
| `teff update`, `teff uninstall` | Update or remove the installation |
| `teff provider list`, `add <id>`, `check [id]`, `rm <id>` | Manage providers and probe capabilities |
| `teff projects list`, `relink <name> <path>`, `rm <name>`, `export <name>` | Manage the project library |
| `teff memory export`, `teff memory import <file>` | Transfer project memory |
| `teff mcp list`, `teff mcp add <name>`, `teff mcp rm <name>` | Manage tool servers; see help for transport options |
| `teff config [key] [value] [--project]` | Inspect or edit settings |
| `teff stats [--project <name>]` | Show usage and cost |
| `teff index` | Build or refresh the code index |
| `teff bench [--live]` | Replay or live benchmark; preview with `--live --dry-run`, inspect `--list-arms`, or compare output arms with `--live --arms output` |
| `teff gate export` | Export settled gate answers |
| `teff --help` | Show command help |

## Slash commands

| Command | Purpose |
|---|---|
| `/help`, `/init` | Help; create project instructions and workflow |
| `/config`, `/mode` | Settings and permission mode |
| `/sot` | Edit source-of-truth keywords |
| `/providers`, `/model` | Provider and key setup, role model selection |
| `/providers-decisions` | Choose the decision source and its key |
| `/workflow`, `/workflow-global` | Project or global workflow |
| `/output-style`, `/output-style-efficient`, `/output-style-descriptive` | Output detail |
| `/gate` | Gate decisions, calibration and routing |
| `/compile-memory`, `/memory` | Compile and manage memories |
| `/skills`, `/agents` | Skills and running subagents |
| `/<agent-name> <task>` | Start an agent whose file has a command |
| `/mcp`, `/hooks`, `/git` | Tool servers, hooks and repository state |
| `/stats`, `/context`, `/cache` | Usage, context and cache settings |
| `/compact`, `/handoff` | Compact context or write a handoff |
| `/clear`, `/new`, `/resume`, `/quit` | Session control |
| `/doctor` | Installation and configuration checks |

Skills that define a command can also be invoked as `/<skill-name>`. The full list, with groups and aliases, is in [docs/commands.md](docs/commands.md); all guides are in [docs](docs/README.md).

## Uninstall

Run `teff uninstall`. It removes the binary and asks before deleting the global directory, including saved sessions and memory. Project instructions and settings remain in your repositories.

## Contributing

Pull requests are not accepted until the benchmarks are finished. Bug reports are welcome now: how to write one, and what a change will need once contributions open, is in [CONTRIBUTING.md](CONTRIBUTING.md). Security problems are reported privately: see [SECURITY.md](SECURITY.md).

## Licence

teff is licensed under the Apache License 2.0 with the Commons Clause ([LICENSE](LICENSE)). You may use it, change it and share your version, for work or otherwise, as long as you keep the copyright and attribution notices. You may not sell it, or sell a product or a hosted service whose value comes mainly from it. Because of that condition teff is source-available, not open source in the usual sense. Third-party components keep their own licences. Distribution notices and source pins are in [NOTICE](NOTICE); dependency licences, reused query notices and runtime terms are in [THIRD-PARTY-LICENSES](THIRD-PARTY-LICENSES). Both files ship in every release archive.
