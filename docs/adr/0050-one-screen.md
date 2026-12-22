# 0050 One screen

Status: accepted. Replaces the inline screen part of [0041](0041-full-frame-screen.md).

## Decision
The inline screen is removed. `teff` always runs on the full screen.

- A terminal without escape sequences is refused, and so is a piped input or output. `teff` prints `teff needs a terminal for its screen: use `teff run`` and exits 1. It asks nothing and draws nothing first. `teff run` works in both cases, as before.
- `general.screen` is removed. A config that still says `screen = "inline"` gets one warning and starts the full screen.
- `general.resize_settle_ms` is removed. Only the inline screen read it: the full screen redraws at the new size at once.

## Reason
Every change to the interface had to work on two screens and be tested on both, while the full screen is the default and has its own scrolling, search and copy mode. The fallback to the inline screen also hid the case of a pipe: control codes were written into it. A line that names `teff run` tells the user what works there.

## What it replaces
- The setting `general.screen` and the fallback to `inline` on a terminal without escape sequences.
- The trust question asked in text before the inline screen.
- The wait for a still size before a redraw.

## What a user loses
- The terminal's own scrollback, selection and search while `teff` runs.
- The interactive screen on an old Windows console without escape sequences.

## Cost to reverse
High: the inline drawing, its event loop and its tests are deleted and would have to be restored from the history.
