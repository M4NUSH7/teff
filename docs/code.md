<!-- [SOT:docs:user-pages] Code map and history. -->
# Code and history

The `code` tool answers questions about the project's code and its history. The index, the views, the facts, the tags and the history live in the project's `.teff/state/code.teffdb`. Deleting that file loses nothing: teff rebuilds it.

## Views, branches and worktrees

A view is one resolved set of files, symbols and edges for an open branch or worktree. Facts are stored once by git blob hash and shared by every view. Each branch and each linked worktree has its own view. A linked worktree has no state folder of its own: it uses the main checkout's store and opens its own view there. Switching branch or checking out reconciles the view; a merge scans the new commits and reconciles it too.

An edge has an origin: `extracted` when the index read it from the source, or `inferred` when a model suggested it. The edge kinds are `contains`, `calls`, `imports`, `uses-type`, `implements`, `tests`, `tagged` and `changes-with`. An import from outside the repository ends at a package node `pkg:<name>`. A name with two possible targets gives no edge.

## The verbs of code

| Verb | Answers | Example |
|---|---|---|
| `map` | Where files and symbols live | `map crates/` |
| `find` | Files and symbols that match a name or a tag | `find tag:store` |
| `show` | The signature and body of a symbol | `show StorePaths` |
| `callers` | Who calls a symbol | `callers StorePaths::at` |
| `callees` | What a symbol calls | `callees handle` |
| `pattern` | Structural matches of a code shape | `pattern fn $name` |
| `path` | The shortest chain of edges between two nodes, at most 8 steps | `path main.rs store.rs` |
| `affected` | What reaches a node backwards, by distance up to 4, then the tests to run | `affected handle` |
| `explain` | One card for a symbol | `explain handle` |
| `file` | One card for a file | `file src/main.rs` |
| `query` | The best nodes for a topic inside a token budget, 600 by default and at most 2,000 | `query storage 1200` |
| `hubs` | The 15 nodes with the most edges | `hubs total` |
| `history` | Every change to a file or symbol, newest first, with lines, symbols and the reason | `history src/main.rs` |
| `diff` | The hunks of one change, or the uncommitted change | `diff src/main.rs HEAD~1` |

A row starts with the header line described in [memory.md](memory.md).

## History events

The history reader reacts to events. `[index.history] on` lists the events that start work; the default is all six, and an empty list turns the background reader off.

| Event | Seen as | Does |
|---|---|---|
| `start` | a session starts | catch-up from the watermark |
| `commit` | the head moved on the same branch | scan the new commits and match recorded changes to them |
| `merge` | the new head has two parents | the same, and reconcile the view |
| `checkout` | the branch or a detached head changed | reconcile the view and scan what the new branch reaches |
| `push` | a remote-tracking ref moved | scan |
| `idle` | no turn for 30 seconds | the first full pass, 200 commits a step |

No git hook is installed and no process is added: a watcher looks at the modification times under the common git folder every 2 seconds.

## Reasons

Every change can carry a reason that cites a decision, a turn, a memory or a source. A reason is `recorded` when the harness recorded it, or `inferred:<model>` when a model chose it from candidates the harness gathered. `[history.reasons]` controls the reasons:

- `history.reasons.model`: `decision` (default) asks the decision model for a commit with no recorded reason; `off` turns that off.
- `history.reasons.backfill`: `false` by default; `true` also explains commits made before asking started.
- `history.reasons.backfill_tokens`: default 20000, the most tokens spent on those older commits.

`history` shows the reason with each change, and `diff` shows the hunks. The keys are listed in [settings.md](settings.md).
