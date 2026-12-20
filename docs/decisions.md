<!-- [SOT:docs:user-pages] Decisions and what leaves the machine. -->
# Decisions

A decision is a short typed question that teff asks while it works, such as whether a shell command is risky or whether a stored memory is relevant. The answer is a yes or no, one choice from a list, or a score. A question that nothing can answer falls back to a fixed rule, so teff works with decisions off.

## Sources

| Source | Family | Served by | Name in settings |
|---|---|---|---|
| Gemini Decision | `gemini-decision` | Google, or a provider of the decision-provider list that serves the family | `google` |
| Jev | `jev` | TypeSafe, or a provider of the decision-provider list that serves the family | `jev` |

The two supported families are `gemini-decision` and `jev`. A source is on when you have a key for it (see [providers.md](providers.md)). `judge.source` chooses the primary: `auto` (default), `google` or `jev`. Under `auto`, questions that gate an action (shell risk, override intent, scope, contradiction, requirement) go to Jev and every other question to Gemini Decision; with two sources the other answers only when the primary is unavailable. A named `google` or `jev` is exclusive: when it is unreachable or has no key, the fixed rules answer and the other source is not asked. `judge.provider` names one decision provider to use: `auto` takes the family's direct provider first and then the list order, and a named provider is the only one used.

`judge.mode` is the switch:

| Value | Effect |
|---|---|
| `auto` (default) | Sources answer |
| `remote` | Sources answer |
| `off` | No source is asked; the fixed rules answer |

A configured source receives decision cards when `judge.mode` is `auto` or `remote`; the provider is your own, and `judge.redact` and `judge.mode = "off"` are the controls.

Decisions on Google send the card text (redacted) and a context block to Google's Gemini Decision API. With a free-tier Google key, Google may use these inputs to improve its products; with a paid-tier key it does not. teff cannot see which tier a key has. Decisions on Jev send the card text (redacted) and a context block to TypeSafe, which runs the Jev model; through a gateway, that service receives it first.

```text
teff config judge.source google
teff config judge.mode off
```

## Decision providers

The decision-provider list is its own list, apart from the model providers of `/providers`. It has seven rows in this order: Vercel AI Gateway, Cloudflare AI Gateway, TokenRouter, OpenRouter, Google, TypeSafe, and a seventh row that stands for two catalogue ids under one name. The list holds no model id.

A provider that is already set up is searched for a decision model. At session start and on refresh, every provider of the list that has a key is searched: the row's own key first, otherwise the key of `/providers`. teff reads the provider's cached model list and looks for a model of the two supported families. A model counts only when its family matches whole and, when the list gives a type, its type is decision. The highest version number is taken; version 1 is never taken while a later one is listed. An alias (`-latest`, or no number) is taken only when the list has no numbered version of the family, and a router is never taken. The model found is probed once before first use and then cached.

## The decide tool

The main model can ask the decision model only with the `decide` tool and only by filling a registered template. The two templates open to it are:

| Template | Variables | Question |
|---|---|---|
| `DecideCheck` | `claim`, `records` | Do the records support the claim? |
| `DecideChoice` | `goal`, `options` (2 to 4), `records` | Which option fits the goal best? |

`records` is 1 to 6 typed ids. `claim`, `goal` and each option are text from the model, cut to their share and redacted. The tool takes `template` and `vars`; it takes no question: a `question`, a `prompt` or an unknown variable is refused by name, and only ids of records and the template's own variables reach the decision model. The tool is offered when a decision source is configured and `judge.decide_per_turn` is above 0 (default 3, range 0 to 20); 0 removes the tool. At most that many calls are made in one turn. Each answered call is recorded as a verdict with its template and record ids and a link to the turn.

## The decisions screen

`/providers-decisions` lists the seven rows of the decision-provider list, apart from the rows of `/providers`. Each row shows the source name and one state: `active`, `connected`, `key not accepted` or `no key`. The pane of a row shows the decision model that was found or why none was, and whether the key is the row's own or the one of `/providers`.

`Enter` makes the row the active source. `ctrl+k` opens the hidden key field with the focus; `Esc` closes it. Saving a key on a row never makes another row active: the active source changes only when you choose another row, or the row just saved becomes active when no source was active before. In a window too small for the key field the screen says to make the window larger. The pane shows a saved key masked, its first characters and its last four, as /providers does; the key itself is never shown.

`/gate` lists the last 20 verdicts of the session with time, use, source, answer, score and the action it led to. A gate result answered by the decision model shows its verdict in the reason you read, for example `Jev: needs a plan (0.91)`, where decisions off gives the plain sentence; a fixed-rule answer is marked `rule:`. The `/providers` screen is described in [providers.md](providers.md).

## What leaves the machine

For each question, the source receives:

- **A card**: the text being judged, at most 800 tokens, redacted. Depending on the question it can hold a shell command, part of a change or the text of a stored memory record. A larger card is not cut; it is left unanswered.
- **A context block**, at most `judge.context_tokens` tokens (default 1500): the branch, whether the worktree is linked, uncommitted-change information, the plan's phase and wave, a few settings, the write set, recent actions, and the ids and titles or kinds of decisions and memories.

The context block holds no file contents and no memory text.

## What does not

- Keys. Environment secrets, credential assignments, token-shaped strings and high-entropy runs are masked before anything is sent. Add your own patterns with `judge.redact`. An invalid pattern turns decisions off.
- Paths outside the project root, which are dropped from the context block.
- Anything at all, with `judge.mode` set to `off`.

Redaction is a filter, not a guarantee. Turn decisions off for a project whose text must not leave the machine. This page covers decisions only: the chat models you configure receive your prompts and the files the assistant reads.

## When a source is unavailable

A source that times out, returns a server error, rejects the key, or rate limits with a long delay is skipped for `judge.cooldown_s` seconds (default 60), or the delay it gave, and then tried again by the next real question. A rate limit of two seconds or less is waited out and retried once. Under `auto`, when the primary is out the other source answers; when neither can, the fixed rules answer at once. With a named source, only that source is tried.

An answer whose probability falls between `judge.unsure_low` and `judge.unsure_high` (0.30 and 0.90) counts as unknown. It is never asked again on the other source. With `judge.cascade` on (default), the reviewer model answers it instead. The other limits and timeouts are in [settings.md](settings.md).
