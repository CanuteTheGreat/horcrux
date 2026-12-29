# PRIVILEGES

Least privilege is the default here. Anything that runs as root, keeps broad
capabilities or a broad token must be named below, with the reason and what
limits it. CI (`ci/privgate.py`, workflow `privgate`) refuses a new or changed
unit, init script, ebuild, Dockerfile, compose file, sudo rule or workflow token
that is not named.

Line format (fields separated by `|`):

    - path-or-glob | justified | why it needs this | what limits it
    - path-or-glob | open      | why it is like this today | owner or lane

`justified` needs both a reason and a real limit. `open` is an existing gap, listed
honestly, not approved; it never covers a file added later or a new kind of
privilege on an existing file. Audit of 2026-12-22 (lane least-privilege-20261222).

## Entries

One entry per file: `PRIVILEGES.d/<name>.entry` holds one line in the format above (without the leading `- `).
Adding or changing an entry touches no shared file, so branches that name different files no longer wait for each other
in the landing train. `ci/privgate.py` reads this directory and, for older branches, still reads bullet lines in this file
(move them into the directory). The whole list as one document is generated, never committed: `python3 ci/privgate.py --render`.
- build/live-iso/common/gui-smoke/Dockerfile | justified[root] | the GUI kiosk smoke image installs the graphical installer's package stack with emerge and runs the installer under cage as root, exactly as the live medium does (the installer is a root program; a USER line would test a different environment) | CI-only image built and run by ci/gui-kiosk-smoke.sh, never shipped or deployed; started with --cap-drop ALL, no-new-privileges, 3 GiB memory and 2 CPUs, no secrets, no product tree and no host mounts, removed after the run
