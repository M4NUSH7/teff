# teff documentation

| Document | What it covers |
|---|---|
| [`../README.md`](../README.md) | Install, first run, commands, configuration layers |
| [`settings.md`](settings.md) | Every key of `workflow.toml` and `config.toml`: type, default, range. Generated from the binary and checked by a test |
| [`examples/workflows/`](examples/workflows/) | Complete workflow files for common setups. The test suite loads each one |
| [`adr/`](adr/) | Architecture decision records that describe product behaviour |

User guides for providers, decisions, agents, workflows and memory are written with the features they describe and arrive before v0.3.0.

These documents describe the product. They never name an agent tool, and they name a provider or a model only as data. How teff itself is built is not documented here: see `CONTRIBUTING.md`.
