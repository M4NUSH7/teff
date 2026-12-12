# 0043 Profiles and the first settings view

Status: accepted. Owner: not yet read.

## Decision
A profile is a choice of structure, never a model name. `workflow.profile` takes `economy`, `balanced` or `quality` and decides which roles use the lead model (`workflow.roles.default`) and which the worker model (`workflow.roles.worker`). A role's own model list in a file always wins over the profile.

- `balanced` is the default and resolves every role exactly as the fallback chains of earlier versions did.
- `economy` gives the implementor and the utility agent the worker model and keeps the lead model for the orchestrator and the reviewer.
- `quality` gives every role the lead model and orders the reviewer's models so one from a provider other than the writer's comes first, when the lists name one.

The routing thresholds (`workflow.routing.worker_min_confidence` and `worker_max_difficulty`) are not part of a profile and keep their values under all three.

`/settings` opens a short first view of twelve controls, two of them model pickers (lead and worker). One keypress opens the advanced view with search; a key that only a file can set shows the file to edit and the command that sets it. Every control writes an existing key through the same path as `teff config <key> <value>`; no control changes what a key means.

## Reason
Choosing a model per role asks a user to know the roles. Most users want one answer to "how much should this cost", and the three profiles give it without naming a model, so nothing in a shipped file goes stale when a model is retired.

## What it replaces
Nothing is removed by this record. The removal of sixteen older keys is a separate decision.

## Cost to reverse
Low. The profile is one registry row with a default that equals the old behaviour; setting it to `balanced` or leaving it unset restores the previous resolution.
