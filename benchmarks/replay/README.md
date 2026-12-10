# Replay fixtures

`teff bench` (and `cargo test -p teff-core --test suite -- bench::`) runs every `*.json` file in this folder
through the code teff uses to shorten what the model sees, and fails if a string the model needs
is gone. No model is called.

## Format

One JSON object per file:

| Field | Kinds | Meaning |
|---|---|---|
| `name` | all | Row label; the file name without `.json`. |
| `kind` | all | `shell`, `read` or `search`. |
| `expect` | all | Strings that must appear in what the model would see. |
| `output` | shell | The recorded command output. |
| `max_chars` | shell | Cut budget in characters (default 4000). |
| `project` | read, search | A folder under `projects/`; copied to a temporary folder and indexed there. |
| `path` | read | The file to read, relative to the project. |
| `hits` | search | `[{"path", "line", "text"}]`: the recorded search hits; `line` numbers refer to the project's files. |

## What each kind runs

- `shell`: `tools::cut::cut(output, max_chars)`. A cut only counts when it is at most half the
  original (the half-size rule).
- `read`: the outline read shaper over the file. It applies only to an indexed file of 200 lines
  or more, and only when the outline is at most half the file.
- `search`: `code_tool::collapse` over the hits. It applies only with five or more hits, at least
  half of them inside an indexed symbol, and a result at most half the raw lines.

When the rewrite does not apply the row is `kept raw` and `expect` is checked against the
original, so a fixture can pin both the cases that compress and the ones that must not.
Sizes are bytes and `o200k_base` tokens, counted before and after.

## Adding a case

Drop a `.json` file here. For a new file to outline or search, add it under `projects/mixed/`
(or a new project folder); a `search` fixture's line numbers must match the file.
