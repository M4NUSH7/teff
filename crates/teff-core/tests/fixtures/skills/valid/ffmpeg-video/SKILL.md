---
name: ffmpeg-video
description: >
  Use this skill when the work involves ffmpeg, codec or bitrate. It walks through h264
  and transcode, explains how subtitle interacts with keyframe, and lists the usual
  mistakes around filtergraph. Read it before touching ffmpeg files, and again when a
  review mentions codec. The steps are short and ordered. Each step names the command to
  run, the output to expect, and what to do when the output differs. Keep changes small,
  run the project's own checks after every step, and report anything unexpected instead of
  working around it. References beside this file hold longer examples and are read only
  when a step points to them.
hook: "Convert and trim video with ffmpeg commands"
---
# Ffmpeg Video

Follow these steps in order.

1. State the goal in one sentence and name the files involved.
2. Check the current state with the read-only command first: ffmpeg status.
3. Make the smallest change that moves toward the goal, then check codec again.
4. Run the project's checks; fix failures before going on.
5. Report what changed and what is left, in at most five lines.

Common mistakes: forgetting bitrate, changing h264 and transcode in the same step, and skipping the final check.
