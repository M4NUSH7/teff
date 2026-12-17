<!-- [SOT:docs:user-pages] Project memory. -->
# Memory

teff keeps a record of past work per project: decisions and their reasons, failures, and facts you asked it to remember. A question about past work is answered from those records or declined with `no record`.

## Turning it on and off

`memory.mode` decides how the model can use memory.

| Value | Effect |
|---|---|
| `auto` (default) | The model has the `memory` tool, and teff adds a short line when a file with recorded history is first touched |
| `on_request` | The model has the tool; nothing is added on its own |
| `off` | The model has no memory tool |

```text
teff config memory.mode on_request
```

The mode governs the tool. Retrieving memories into the turn context is a separate toggle in `/harness`.

## What is stored, and where

Records are kept in the project's library folder under `~/.teff/library/`, outside your repository. `TEFF_HOME` moves the whole teff home. The store holds compiled memories, sessions and the evidence they cite, and an index of your project's markdown files (`memory.sources.markdown`). Teff writes memories at checkpoints, before compaction and at the end of a session; `/compile-memory` does it now.

## Typed ids

Every record can be cited by an id:

| Id | Refers to |
|---|---|
| `mem:` | A stored memory |
| `dec:` | A decision |
| `turn:` | A turn of a session |
| `commit:` | A git commit |
| `adr:` | An architecture decision record |
| `learn:` | A learning |
| `run:`, `msg:` | A run or a message |
| `md:` | A markdown file, optionally a section (`md:docs/x.md#title`) |
| `sym:` | A code symbol |

A project is shown with the `proj:` prefix.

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
