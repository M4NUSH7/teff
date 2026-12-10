# Security policy

## Reporting a vulnerability

Report it privately: on this repository's **Security** tab choose **Report a vulnerability**. Do not open a public issue and do not include a working exploit in a public discussion.

Please include: the teff version, your operating system, what an attacker needs (a file in the project, a tool server, a crafted model reply, local access), the steps, and what they gain.

You will get an acknowledgement, then an assessment with the planned fix or the reason it is not treated as a vulnerability. A fix is released as a patch version and the report is credited unless you ask otherwise.

## Supported versions

Only the latest release receives security fixes.

## What counts

teff runs model-chosen actions on your machine, so these are in scope:

- An action that runs without the approval its permission mode requires, or a way to change the permission mode, the deny list or a trust pin without the user.
- A way for project content (instruction files, skills, hooks, tool-server output, file names, model output) to make teff run a command, write outside the project, or send data off the machine without consent.
- Disclosure of a provider key, or a key written to a file or a log. Keys belong in the operating system keychain only.
- A downloaded file (a model, an update, a bundled tool) accepted without its integrity check.
- A session, memory or usage record readable by another user of the same machine through teff's own doing.

Not in scope: what a model does in `yolo` mode inside the project folder, which that mode allows by design; a provider's own handling of the data you send it; attacks that already need the user's account on the machine.
