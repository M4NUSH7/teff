# How teff evolved

teff is a terminal coding assistant with an interactive interface and a headless runner. It keeps sessions, project memory and usage in a library on your machine. It is built to spend as little on model calls as it can for work that still gets done: tool output is kept concise, roles can use different models, and decisions that guide routing and checks are optional.

## Timeline

| Version | Date | Platforms | Headline |
|---|---|---|---|
| [0.1.0](v0.1.0.md) | 2026-11-06 | Windows x64, Linux x64 and arm64, macOS arm64 | First release, with a bundled local judge model |
| [0.2.0](v0.2.0.md) | 2026-11-09 | Windows x64, Linux x64 and arm64 | Configurable workflow; local judge removed |
| [0.2.1](v0.2.1.md) | 2026-11-10 | Windows x64, Linux x64 and arm64 | Faster start, pinned prompt, credentials and providers |
| [0.2.2](v0.2.2.md) | 2026-11-12 | Windows x64, Linux x64 and arm64 | Terminal screen overhaul |
| [0.3.0](v0.3.0.md) | 2026-12-13 | Windows x64, Linux x64 and arm64, macOS arm64 | Full-frame screen, two decision sources, run kernel |
| [0.3.1](v0.3.1.md) | 2026-12-17 | Windows x64, Linux x64 and arm64, macOS arm64 | New first screen, one settings screen, activity panel, background commands |
| [0.3.2](v0.3.2.md) | 2026-12-18 | Windows x64, Linux x64 and arm64, macOS arm64 | Permission fix for RTK, the new look, words for every state, RTK 1.4.0 kept current |

Versions 0.1.0 to 0.2.2 were published from an earlier repository. Those builds are not provided here.

## What changed direction, and why

### Decisions: from a local model to cloud sources

- **Before:** 0.1.0 answered typed decisions with the bundled local judge model, with a remote judge as an option.
- **Now:** decisions come from cloud sources you configure, or from fixed rules. There is no local model.
- **Why:** the local model answered "unknown" to 56% of questions, against 22% for the remote judge. It also cost a 1.69 GB download and about 1.5 GB of RAM.
- **Landed:** removed in 0.2.0. In 0.3.0 a second source was added and the remaining settings of the local model were removed.

### The measure: from tokens to cost per solved task

- **Before:** the headline figure was main-model tokens.
- **Now:** the benchmark reports billed cost per solved task, as a median over its runs.
- **Why:** with prompt caching, the bill follows turns and cache hits. Token count and billed cost correlated at only r = 0.15.
- **Landed:** 0.3.0.

### Long runs: from a team-style pipeline to a run kernel

- **Before:** a pipeline modelled on how a team works, with compaction at the end of a turn and a manual handoff.
- **Now:** a kernel that drives a request through plan, work, check, verify and checkpoint, sized to the request, and can resume. It is off by default.
- **Why:** the evidence favoured one writer, short milestones with a fresh context for each, checks that follow rules, and a verifier that did not write the code.
- **Landed:** 0.3.0.

### The screen: from inline to full frame

- **Before:** an inline screen in the terminal's own scrollback. 0.2.1 and 0.2.2 pinned the prompt to the bottom and cleaned up resizing.
- **Now:** a full frame on the alternate screen. The inline screen stayed as a setting until 0.3.5, which removed it ([ADR 0050](../adr/0050-one-screen.md)).
- **Why:** the inline screen wraps lines as they spill into the scrollback, so a resize cannot wrap them again. It still left broken rows after a width change.
- **Landed:** 0.3.0 ([ADR 0041](../adr/0041-full-frame-screen.md)).

### Settings: from one long list to twelve controls

- **Before:** 267 settings in one list.
- **Now:** a first view of twelve controls, an advanced view with search, and profiles that choose which roles use which model.
- **Why:** choosing a setting from a list of 267 asks a user to know all of it, on a screen that did not survive a resize. Sixteen keys that duplicated another setting or had no use of their own were removed.
- **Landed:** 0.3.0 ([ADR 0043](../adr/0043-profiles-and-the-first-settings-view.md), [ADR 0049](../adr/0049-removed-keys-and-the-upgrade-command.md)).

### Memory: from recall to evidence

- **Before:** memory recall was measured at 4% against a target of 98%.
- **Now:** typed records, candidates read by the decision layer when it is available, answers with quoted evidence, and `no record` when nothing matches. No vector embeddings are used.
- **Why:** the measured recall was far below what makes memory useful. No new recall figure is published yet.
- **Landed:** 0.3.0.

### Agents and workflows: from tables to files

- **Before:** 0.2.0 made agents configurable as tables in `workflow.toml`.
- **Now:** each agent is its own file, and a workflow is a file you can copy and extend.
- **Why:** agents and workflows should be files that a user edits, with a mistake named by file, line and key.
- **Landed:** 0.3.0.

### Skills: teff folders only

- **Before:** skills were also picked up from other folders on the machine.
- **Now:** skills load only from teff's own folders.
- **Why:** skills written for other programs showed up in teff's command list.
- **Landed:** 0.2.1.

### macOS: dropped, then back

- **Before:** 0.1.0 had no Intel macOS build, because the local model's runtime had no prebuilt library for it. 0.2.0 to 0.2.2 had no macOS build at all, because the build setup for those releases had no macOS machine.
- **Now:** macOS on Apple Silicon is built again.
- **Landed:** 0.3.0.

### A public repository with a fresh history

- **Before:** releases came from an earlier private repository, and `teff update` could not reach them.
- **Now:** 0.3.0 is the first release from the public repository.
- **Why:** the earlier history held raw logs and machine-specific details and had never been scanned for secrets as a whole, so it was not carried over.
- **Landed:** 0.3.0.

## Planned for 0.3.3

- The live benchmark, including the measured benchmark arm in the release figures.
- The live long-running test of the run kernel, which has not yet been run against a real model.
- The live evaluation of memory (stage S3).

These need a provider key that was not available when 0.3.0 was cut. The benchmark is planned for 0.3.3.

## More detail

- [0.1.0](v0.1.0.md), [0.2.0](v0.2.0.md), [0.2.1](v0.2.1.md), [0.2.2](v0.2.2.md), [0.3.0](v0.3.0.md), [0.3.1](v0.3.1.md), [0.3.2](v0.3.2.md)
- [Architecture decision records](../adr/README.md)
