# 0049 Removed keys and the upgrade command

Status: accepted. Owner: not yet read.

## Decision
Sixteen keys of `workflow.toml` are removed. A file that still holds one fails to load with the line and column of the key, the key that replaces it (or one line on what to do instead) and the command that fixes it. No alias reads an old key.

| Removed key | Replacement |
|---|---|
| `output_style` | `general.output_style` in `config.toml` |
| `budget.on_limit` | none; the run pauses at the limit |
| `hooks.event`, `hooks.match`, `hooks.run`, `hooks.timeout_ms`, `hooks.fail_closed` | the same field of a `[[hooks]]` entry in `config.toml` |
| `cache.<agent>.enabled`, `.ttl`, `.breakpoints`, `.min_prefix_tokens` | `cache.enabled`, `cache.ttl`, `cache.breakpoints`, `cache.min_prefix_tokens`; the value now applies to every agent type |
| `subagents.max` | `subagents.max` in `config.toml` |
| `deviation.require_reason`, `.on_unapproved`, `.stop_after`, `.main_contract` | none in the workflow file; set `deviation` in the agent file |

`teff config upgrade` moves them in one step. It reads the project's `.teff/workflow.toml` and `.teff/config.toml` (with `--global`, the same pair in the user home) as text, moves each key that has a replacement, drops each one that has none, keeps a value the target already holds, and writes both files after copying the old text to `<file>.bak`. It prints one line per key it touched. `--dry-run` prints those lines and writes nothing. A second run finds nothing to do.

## Reason
Two keys for one setting let a file and a menu disagree about which one counts. These sixteen each have a single reader somewhere else in the settings, or none. Keeping an alias would keep both readers alive, so the old spelling is refused instead and the error says where the value goes. The command exists so that refusing a file never costs a user more than one step.

## What it replaces
The silent acceptance of these keys, and the reads of them in the workflow loader, the cache policy, the hook runner, the subagent cap and the deviation policy. The presets stop setting the deviation values in the workflow file.

## Cost to reverse
High for the loader and the readers: restoring them means restoring sixteen registry rows and their readers, and the files that were upgraded no longer hold the old keys. The `.bak` files hold the text before the upgrade, so a user can go back by hand.
