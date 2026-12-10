# Memory recall eval

199 questions over teff's own history, scored without a model.

## Run

```
teff memory eval                      # table, default set: the one built into the binary
teff memory eval --questions FILE --json    # one JSON object
```

- Each question gets at most two searches, with keywords taken mechanically from its text (the memory keyword extractor): all keywords, then the three longest when that differs.
- A tier 1 hit is a gold id in the top 5 of either search. An abstention question (empty `gold`) hits when every search returns nothing above the score floor (`SCORE_FLOOR` in `crates/teff-core/src/memory/eval.rs`).
- Output per category and overall: hits, n, point, Wilson 95% lower and upper bound. The pass rule is point at least 98% and lower bound at least 94%; the command reports and always exits 0, except 2 when the set does not parse or breaks a rule (file, line and column on stderr).
- Until the recall index exists the backend is the memory and decision full-text search; its ids are `mem:<id>` and `dec:<id>`. Gold ids use the forms in 06 section 2.1 plus `md:<path>#<anchor>` for other markdown (the overnight bugs file: `#bug-N`, `#gap-N`), so today's baseline misses most history questions by construction. Later units swap the backend without changing the scorer.
- Results files go in `benchmarks/memory/results/<date>-<label>.json` with a one-page `.md` beside them. The baseline on today's stores is written on the integration branch, not by the unit that created the set.

## Question format

`questions.toml` is a list of `[[question]]` tables:

| Key | Meaning |
|---|---|
| `id` | `<category>-<nn>`, unique |
| `category` | `who`, `when`, `why`, `where`, `decision`, `tried`, `failed`, `superseded`, `multi-hop`, `abstention` |
| `text` | The question; it never quotes a gold id |
| `pinned_commit`, `pinned_date` | The history the question is answerable from; the first 199 are pinned to the base commit of wave W16 |
| `gold` | Evidence ids: `adr:0019`, `learn:57`, `commit:<sha>`, `run:<path>`, `mem:<id>`, `dec:<id>`, `turn:<session>:<n>`, `msg:<rowid>`, `md:<path>#<anchor>`; empty only for abstention |
| `phrased_by` | `author` or `second` |

Counts are fixed at who 20, when 20, why 25, where 20, decision 25, tried 20, failed 25, superseded 15, multi-hop 14, abstention 15; at least half are `second`.

## Phrasing

`second` questions are written in vocabulary that differs from the source text, so the keywords do not simply echo it. The first set was drafted by one author; the reviewer rewrites at least 100 `second` questions in their own words (the label is provisional until then).

## Add 10 questions per wave

1. Pick 10 facts from the wave's history (git log, `.memory/decisions/`, `.memory/learnings.md`, `.memory/runs/`, the bugs file). Spread them over the categories, and add an abstention question about something that never happened.
2. For each, add a `[[question]]` with the next `<category>-<nn>` id, `pinned_commit` and `pinned_date` of the wave's integration commit, and every evidence id that answers it in `gold`.
3. Write the question without quoting any gold id; have a second author rephrase half of them.
4. Check that each gold id resolves (the ADR file, the numbered learning line, the commit, the run record path) and that `teff memory eval` still parses the set.
5. Update the count test in `crates/teff-core/tests/suite/memory_eval.rs` when the totals change.
