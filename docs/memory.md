<!-- [SOT:docs:user-pages] Project memory. -->
# Memory

teff keeps a record of past work per project: decisions and their reasons, failures, and facts you asked it to remember. A question about past work is answered from those records or declined with `no record`.

## Turning it on and off

`memory.mode` decides how the model can use memory.

| Value | Effect |
|---|---|
| `auto` (default) | The model has the `memory` tool, teff places up to 3 relevant memories in the request, and adds a short line when a file with recorded history is first touched |
| `on_request` | The model has the tool; nothing is added on its own |
| `off` | The model has no memory tool |

```text
teff config memory.mode on_request
```

The mode governs the tool. Retrieving memories into the turn context is a separate toggle in `/harness`.

## What is stored, and where

Records live in the project, in `<project>/.teff/state/`:

| Path | Holds |
|---|---|
| `.teff/state/memory.teffdb` | Sessions, turns, memories, decisions, commits, links, changes and reasons |
| `.teff/state/code.teffdb` | The code index: facts, views, tags and history |
| `.teff/state/handoffs/` | Handoff files |
| `.teff/state/blobs/` | Large tool results, by content hash |

The state folder also holds a `project-id` file: 12 random hex characters written once and never derived from the path. `TEFF_HOME` moves the teff home. The store holds compiled memories, sessions and the evidence they cite, and an index of your project's markdown files (`memory.sources.markdown`). teff writes memories at checkpoints, before compaction and at the end of a session; `/compile-memory` does it now.

`.teff/.gitignore` is written once with the line `state/` and is yours to change. The state folder is never indexed, searched or archived as project content.

What stays in `~/.teff/`: trust pins, the permission mode, rules, and the shared parse cache, keyed by the project id rather than by the path. Moving or renaming the folder keeps everything. A copy starts without trust, modes or rules. A linked worktree has no state folder of its own: it uses the main checkout's store and has its own view in `.teff/state/code.teffdb`. A project from 0.3.2 starts a new, empty store; its old folder is left in place, with no import and no notice.

## Ids and links

Every record has one typed id that never changes. The first line of a record the model sees is the header line: `<id> | <kind> | <YYYY-MM-DD> | <summary, up to 90 characters> | <up to 4 relation:id, then +n>`. A link inferred by a model starts with `~`, and a stale memory has `stale` after its kind.

| Kind | Prefix | Example |
|---|---|---|
| Memory | `mem:` | `mem:20261219-1a2b3c` |
| Decision | `dec:` | `dec:3f2a1b2c` |
| Turn | `turn:` | `turn:s1:12` |
| Run | `run:` | `run:r4f2a1b2` |
| Message | `msg:` | `msg:42` |
| Learning | `learn:` | `learn:7` |
| ADR | `adr:` | `adr:49` |
| Markdown | `md:` | `md:docs/x.md#title` |
| Commit | `commit:` (also `c:`) | `commit:3f2a1b2c` |
| Symbol | `sym:` | `sym:3f2a1b2c` |
| Blob | `b:` | `b:3f2a1b2c` |
| File | `f:` | `f:crates/teff/src/main.rs` |
| Source | `src:` | `src:abc123` |
| Tag | `tag:` | `tag:store` |
| Helper agent | `agent:` | `agent:scout:3f2a1b2c` |

Search and open by a full id, a unique prefix, a path, a tag or text. `memory open <id>` takes any of these and opens one record; an ambiguous prefix asks for more characters.

The relations are `made-by`, `committed-in`, `decided-by`, `used-memory`, `read`, `cites`, `supersedes`, `tagged`, `renamed-from`, `explains`, `works-on` and `spawned-by`. `links_all` joins them with what the older tables memory_links, memories.supersedes, memories.sources, memories.symbols and commits already say.

A link has an origin: `recorded`, or `inferred:<model>` with the ids it was inferred from. An inferred link never replaces a recorded one. A memory whose symbol changed is marked stale: its header line has `stale` after the kind, and it ranks after fresh memories.

With `memory.mode` set to `auto`, up to 3 relevant memories are placed in the request as header lines under `Memory that may apply (memory open <id> for the text):`, after your message and at most once each in a session. A prompt row (`dec:`) ranks last and is returned only when the query names its id or no other kind matched.

## What a memory packet is

When the model asks memory a question, teff gathers candidate records, has the decision layer read them when it is available (see [decisions.md](decisions.md)), and returns one packet: the matching records, newest first, each with its id and quoted lines, ending with an instruction to answer only from them and cite the ids. When nothing matches, the packet says `no record` and how many records were searched. The packet aims at about 1,500 tokens.

The tool has three operations: `ask` a question, `open` one record by id, and `note` to save one decision with its reason.

## See and delete what is stored

In a session, `/memory` manages the records:

```text
/memory list
/memory search <words>
/memory show <id>
/memory remember <text>
/memory accept <id>
/memory rename <id> <text>
/memory merge <keep> <drop>
/memory expire <id> <days|never>
/memory delete <id>
/memory delete <id> --purge
```

`expire` keeps a record but stops giving it to the model after that many days; `0` ends it now and `never` takes the end back. `delete` hides a record; `--purge` removes it and its links. `list` takes `--type`, `--tag` and `--stale`.

## From the shell

```text
teff memory find <words>
teff memory show <id>
teff memory ask <question>
teff memory export --md --out memories.md
teff memory import <file>
teff memory archive
```

`export` writes JSON lines unless `--md` is given. `archive` moves raw memory files past `memory.archive.after_days` into a zip.

Memory text can be sent to a decision source you have configured. It is also part of what your chat model reads when teff adds it to a prompt. `teff uninstall` asks before deleting the teff home, which holds every project's memory.

The settings are listed in [settings.md](settings.md).
