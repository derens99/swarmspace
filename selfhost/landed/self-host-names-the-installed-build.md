---
name: self-host-names-the-installed-build
depends_on: [version-names-the-commit, self-host-resume-archives-landed-tasks]
accept: sh -n scripts/self-host.sh && test "$(SWARM_BIN=true sh scripts/self-host.sh --plan selfhost/landed/self-hosting-guide.md 2>&1 | grep -c 'built from')" -ge 1 && grep -q 'built from' docs/self-hosting.md
---
`scripts/self-host.sh` runs the installed `swarm` on purpose, so that a broken working tree cannot break the tool that fixes it. The cost is that the installed binary can be far behind `main` without anyone noticing: before one batch it still had seven options that `main` had removed. `swarm --version` now names the commit it was built from. Make the script say how old the installed build is. It must only report; it must never refuse to run because of this.

Where the code is:

- scripts/self-host.sh: POSIX `sh`. `SWARM` holds the executable, `ROOT` the checkout. The script has `--plan`, `--resume` and the normal run.
- `swarm --version` prints one line: `swarm <version> (<12 hexadecimal characters>)`, or `swarm <version> (commit unknown)`. An older binary prints `swarm <version>` with no brackets. In tests the executable may be a stand-in that prints nothing at all.

What to do:

1. Add a shell function that prints exactly one line to standard error, and call it once in each of the three modes, after the check that the `swarm` executable exists and before `swarm` is run for the mode's real work. Every form of the line starts with `self-host:` and contains the words `built from`:
   - the commit is the commit `HEAD` of `$ROOT` points at: `self-host: <swarm> was built from <commit>, the current HEAD.`
   - the commit is an ancestor of `HEAD`: `self-host: <swarm> was built from <commit>, <N> commit(s) behind HEAD. To update it: sh scripts/install.sh --from-source`, where N comes from `git -C "$ROOT" rev-list --count <commit>..HEAD`.
   - the commit is in the repository but is not an ancestor of `HEAD`, or is not in the repository: say `built from <commit>, which is not an ancestor of HEAD` and give the same update command.
   - `--version` gave no commit (an older binary, `commit unknown`, no output, or a nonzero exit): `self-host: could not tell which commit <swarm> was built from; if it may be old, update it: sh scripts/install.sh --from-source`.
2. Read the commit with `sed` from the `--version` output, accepting 7 to 40 lowercase hexadecimal characters between the brackets. Compare commits with `git -C "$ROOT" rev-parse --verify --quiet "<commit>^{commit}"` and `git -C "$ROOT" merge-base --is-ancestor`. A failure of any of these commands must lead to one of the lines above, never to the script stopping: the script runs under `set -eu`, so guard each command with `if` or `|| true`.
3. Documentation. In docs/self-hosting.md, in the part of "Before a run" that explains that the installed `swarm` is used, add two or three sentences: the script prints which commit the installed binary was built from and how many commits behind `HEAD` it is, it does not stop the run, and `sh scripts/install.sh --from-source` updates it. Mention the line in the comment at the top of the script next to `SWARM_BIN`.

Add one line directly under the `### Changed` heading of the Unreleased section in CHANGELOG.md.

Check your work with `sh -n scripts/self-host.sh`, then `SWARM_BIN=true sh scripts/self-host.sh --plan selfhost/landed/self-hosting-guide.md` (it must print the "could not tell" line and exit 0), then `sh .swarm/accept`. Do not start a real run. Another task is adding Rust tests for the script, so change nothing else about what the script does. Keep the script POSIX `sh` (no arrays, no `[[`, no `local`). Follow the conventions in the repository instructions file. Do not run the whole test suite yourself: the merge queue runs it. Other agents are changing CHANGELOG.md and docs/self-hosting.md at the same time, so do not reformat or reorder text you are not changing.
