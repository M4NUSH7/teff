# 0041 Full-frame screen on the alternate screen

Status: accepted. Supersedes 0035 (full-height inline screen) and the no-sticky-header part of 0039; amends 0036.

The inline screen part is replaced by [0050](0050-one-screen.md): there is one screen.

## Decision
teff runs on the terminal's alternate screen by default (`general.screen = "full"`). The frame is a header (project, branch, context share, cost), a scrolling transcript, a sidebar from 120 columns, the pinned prompt with mode and model in its title, and a footer of keys. A command palette opens on ctrl+p and dialogs stack.

The transcript is stored as blocks of data that hold no width. Every frame is laid out from the size read in that pass, so a resize is one full redraw. The screen owns scroll, search and copy mode. On exit the transcript is printed to the normal screen.

`general.screen = "inline"` keeps the previous inline screen, unchanged and still tested. A terminal without escape sequences falls back to `inline`.

## Reason
The inline screen wraps lines when they spill into the terminal's scrollback, so a resize cannot re-wrap them. It needed a settle delay, a spill step and erase rewrites, and still left broken rows after a width change. Laying out blocks at draw time removes that path: there is no cached wrap to go stale.

## What it replaces
- The 400 ms resize settle, the spill to the scrollback and the erase rewrites on the full-screen path.
- The status line: mode and model move to the prompt title, context and cost to the header, cache share and elapsed time to the sidebar, keys to the footer.
- The rule that the header does not stick: the header is always drawn.

## Not included
Mouse capture (scroll is by keys, selection by copy mode), side-by-side diffs, tables and images in markdown.

## Cost to reverse
Low: the default is one registry value. Setting `general.screen = "inline"` restores the previous behaviour; the inline code and its tests are not removed.
