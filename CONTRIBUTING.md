# Contributing to teff

Thank you for looking. This page says how to build teff, how to report a bug, and what a change will need before it can be merged.

## Contributions are closed until the benchmarks are finished

New benchmarks of teff are still to be run, and the code can change a lot until they are done: see [benchmarks.md](benchmarks.md) for the earlier results. Until then, pull requests are not accepted and will be closed without review. This is not a judgement of the change: nothing can be merged while the base moves this fast.

- Bug reports are welcome now: see "Reporting a bug" below.
- Security reports are welcome now, in private: see `SECURITY.md`.
- The rest of this page describes what a change will need once contributions open.

## Build and test

You need Rust and a native build toolchain. `rust-toolchain.toml` pins the Rust version and `rustup` installs it on the first build.

```text
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p <crate> --no-fail-fast
```

- The workspace is `crates/teff` (the binary and the terminal interface), `teff-core`, `teff-gate`, `teff-provider` and `teff-store`.
- Clippy warnings fail the build. Do not silence one with `#[allow(...)]`; fix the cause.
- Run the tests of the crates you changed. The whole suite is large; continuous integration runs it on Linux after each merge, and on Windows and macOS before a release.
- `cargo accept -p <crate> --test <file>` is an alias for `cargo test --no-fail-fast` (`.cargo/config.toml`).
- Tests never need a provider key and must not read one. A test that calls a real provider is a bug.
- A test that creates a git repository uses `git init -b main`.

## What a change needs

1. **One purpose.** No refactor, rename or dependency change that the purpose does not need.
2. **A test that fails without it.** For a bug, the test reproduces the bug. For behaviour, the test states it. Say in the pull request how you saw the test fail.
3. **Settings stay documented.** A new or changed setting is added to the schema registry; `docs/settings.md` is generated from it (`teff config schema --md`) and a test compares the two.
4. **Neutral product files.** Code, documentation, benchmarks and commit subjects do not name an agent tool. A provider or a model appears only as data (a catalogue entry, a fixture, an example).
5. **No new dependency without a reason** in the pull request: what it replaces, its licence, its size. `THIRD-PARTY-LICENSES` is regenerated when the dependency set changes.
6. **Comments are one line.** Say why, not what.

Changes to the permission gate, credentials and keys, consent, trust pins, blocking hooks, store migrations, or anything that sends data off the machine are read line by line by a maintainer and take longer.

## Reporting a bug

Open an issue with the bug template. Include the output of `teff doctor`, your operating system and terminal, and the smallest steps that show the problem. Do not paste a provider key, and check session excerpts for private content before you post them.

Security problems are not reported in public issues: see `SECURITY.md`.

## How changes land

Work is planned in small units, each with a test written before the code, and merged in batches once the batch passes lint and the tests of every crate it touches. Continuous integration runs on Linux after each merge to `main`; Windows and macOS are checked before a release. Once contributions open, a pull request against `main` is held to the same rules as above.

## Licence

teff is licensed under the Apache License 2.0 with the Commons Clause: see `LICENSE`. You may use, change and share it; you may not sell it. Once contributions open, a contribution is submitted under the Apache License 2.0 (its section 5) and is distributed by the project under the terms in `LICENSE`. There is no contributor licence agreement.
