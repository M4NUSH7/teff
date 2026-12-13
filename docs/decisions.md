<!-- [SOT:docs:user-pages] Decisions, consent and what leaves the machine. -->
# Decisions

A decision is a short typed question that teff asks while it works, such as whether a shell command is risky or whether a stored memory is relevant. The answer is a yes or no, one choice from a list, or a score. A question that nothing can answer falls back to a fixed rule, so teff works with decisions off.

## Sources

| Source | Served by | Name in settings |
|---|---|---|
| Gemini Decision | Google | `google` |
| Jev | OpenRouter, Vercel AI Gateway, TypeSafe, or a custom provider with the `decisions` format | `jev` |

A source is on when you have a key for it (see [providers.md](providers.md)) and have given consent for it. With one source, it answers every question. With two, each question has a primary source, and the other answers only when the primary is unavailable. One call goes whole to one source.

`judge.source` chooses the primary: `auto` (default), `google` or `jev`. Under `auto`, questions that gate an action (shell risk, override intent, scope, contradiction, requirement) go to Jev and every other question to Gemini Decision. `judge.jev_gateway` picks the service for Jev: `auto`, `openrouter`, `vercel` or `typesafe`.

`judge.mode` is the switch:

| Value | Effect |
|---|---|
| `auto` (default) | Sources answer, with consent |
| `remote` | Sources answer, with consent |
| `off` | No source is asked; the fixed rules answer |

```text
teff config judge.source google
teff config judge.mode off
```

In a session, `/providers-decisions` chooses the source and its key, and `/gate` shows the answers and the state of each source.

## Consent

Consent is per source and off by default: `judge.consent.google` and `judge.consent.jev`, both `false`. A source without consent receives nothing, as primary or as fallback. List a consent key in `workflow.policy.lock` of your global file so that a project or session cannot turn it on. `teff setup` asks about each source you have a key for and have not yet allowed. The text it shows is:

> Decisions on Google send the card text (redacted) and a context block to Google's Gemini Decision API. With a free-tier Google key, Google may use these inputs to improve its products; with a paid-tier key it does not. teff cannot see which tier a key has.

> Decisions on Jev send the card text (redacted) and a context block to TypeSafe, which runs the Jev model.

When Jev is reached through OpenRouter or Vercel, the text names that service before TypeSafe.

To grant or withdraw consent later:

```text
teff config judge.consent.google true
teff config judge.consent.jev false
```

## What leaves the machine

For each question, the source receives:

- **A card**: the text being judged, at most 800 tokens, redacted. Depending on the question it can hold a shell command, part of a change or the text of a stored memory record. A larger card is not cut; it is left unanswered.
- **A context block**, at most `judge.context_tokens` tokens (default 1500): the branch, whether the worktree is linked, uncommitted-change information, the plan's phase and wave, a few settings, the write set, recent actions, and the ids and titles or kinds of decisions and memories.

The context block holds no file contents and no memory text.

## What does not

- Keys. Environment secrets, credential assignments, token-shaped strings and high-entropy runs are masked before anything is sent. Add your own patterns with `judge.redact`. An invalid pattern turns decisions off.
- Paths outside the project root, which are dropped from the context block.
- Anything at all, for a source without consent or with `judge.mode` set to `off`.

Redaction is a filter, not a guarantee. Turn decisions off for a project whose text must not leave the machine. This page covers decisions only: the chat models you configure receive your prompts and the files the assistant reads.

## When a source is unavailable

A source that times out, returns a server error, rejects the key, or rate limits with a long delay is skipped for `judge.cooldown_s` seconds (default 60), or the delay it gave, and then tried again by the next real question. A rate limit of two seconds or less is waited out and retried once. When the primary is out, the other consented source answers. When neither can, the fixed rules answer at once.

An answer whose probability falls between `judge.unsure_low` and `judge.unsure_high` (0.30 and 0.90) counts as unknown. It is never asked again on the other source. With `judge.cascade` on (default), the reviewer model answers it instead. The other limits and timeouts are in [settings.md](settings.md).
