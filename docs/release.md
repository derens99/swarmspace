# Preparing the 0.3.0 and 0.4.0 releases

The candidates are local. Verify and publish the compatibility release
before distributing the breaking version. Keep the two sets of checksums
and rehearsal artifacts separate.

| Line | Candidate branch | Compatibility check |
| --- | --- | --- |
| 0.3.0 | `codex/rc-0.3.0-hardened` | Deprecated options still work and warnings stay on stderr. |
| 0.4.0 | `codex/rc-0.4.0` | Ordinary 0.3.0 runs resume. Active retired settings fail before dispatch. |

Follow the [migration guide](migration.md) for the individual settings.

## Test a candidate

Check [CI](https://github.com/derens99/swarmspace/actions/workflows/ci.yml)
on the candidate commit. Both pinned platforms and the shell, plugin and
workflow checks should pass. Review the advisory stable Rust result.

After the owner approves pushing a candidate branch and its CI passes,
choose the matching command to rehearse packaging without publication.

```sh
gh workflow run release.yml --ref codex/rc-0.3.0-hardened -f tag=v0.3.0 -f publish=false
gh workflow run release.yml --ref codex/rc-0.4.0 -f tag=v0.4.0 -f publish=false
```

Use `70c0ee7` on `codex/rc-0.3.0-hardened`. The original pre-hardening candidate
at `a73f7bf` (from prior private history) predates the worker isolation and
MCP fixes. Its CI and archive
results do not cover the replacement. Match the workflow commit
to the CI commit. Each build installs its archive
in a temporary directory, checks the version and commit, and confirms the
installer rejects a bad checksum. The assembled artifact includes three
binaries, checksums and a preview Homebrew formula pinned to that commit.
Download it into an empty directory, setting `RUN_ID` and `TAG` for this build.

```sh
gh run download "$RUN_ID" -n "verified-$TAG" -D candidate
(cd candidate && shasum -a 256 -c SHA256SUMS.txt)
```

For a Homebrew rehearsal, copy `candidate/swarmspace.rb` into the local tap
described in the [installation guide](standalone-guide.md#homebrew).
Install without `--HEAD` to build the specific candidate. Private archives
need authenticated access. A source build alone does not validate the tap.
The stable formula follows published releases.

## Local installation rehearsal

The history cleanup changed the candidate IDs. The 0.3.0 rehearsal used
`f3afc1b86ebd`, now `70c0ee7bfa4c`. The 0.4.0 rehearsal used
`8dde13413611`, now `49ced48b524f`. Both source trees are unchanged.
Rebuild before distribution so the binaries identify the current commits.
See [platform checks](status.md#full-local-verification).
The local rehearsal used Apple Silicon binaries and served the packaged
files to the installer from disk. Each installation printed the expected
version and commit. A second attempt with an incorrect checksum failed
before installation.

Both source previews use local Git archives. Each formula passed a Ruby
syntax check and the archived source built with its locked Cargo install
command. Both source installations reported their expected version and
`commit unknown` because Git archives lack a Git directory. These checks
leave the installed Homebrew taps, the published formula and the user's
CLI alone. The hosted builds for Intel macOS and
Linux x86-64, the authenticated download path and an actual tap installation
still need release evidence.

The exercise used a fresh scratch repository for each path. A partial
0.3.0 run resumed with either candidate and produced the same patch on
the local review branch (`073813309b44`, stable Git patch ID prefix).
Its original index task lacks an acceptance command. The upgraded run
kept its `unverified` verdict. Running `swarm resume` on the finished
run with the independent `--final-check` from the
[0.4.0 exercise](../scripts/try-local.sh) verified the existing commit
without changing the patch. A fresh 0.4.0 exercise also reached
`verified` on retry.

## Local history review

Before publishing this repository as a fresh single-commit public snapshot on
2026-12-23, the tree was scanned for:

- Personal email domains and non-noreply author metadata (initial commit uses
  `Deren S <20931708+derens99@users.noreply.github.com>`).
- Real `/Users/<name>` workstation paths (only `/Users/dev` test fixtures and
  `$HOME/Desktop/swarmspace` in archived command transcripts remain).
- Randomized temporary directory paths, private repo names, and common
  key/token/credential patterns (none found).
- Unrelated external app names (replaced with generic Swift/Xcode labels before
  export).

Re-run the scan before cutting public releases if new commits or archived logs
are added.

## Before publication

- Review the public source, historical author and committer emails, past
  benchmark logs, patches, model identifiers and Actions logs. Removing a
  path in a later commit leaves it in earlier commits.
- Check the release notes against the verified build. Test the
  [first run and retry](../README.md#try-a-local-run).
- Confirm the owner approves the release and repository visibility separately.
  A push of a version tag triggers publication. A manual run with
  `publish=true` publishes an existing tag.
- After publication, confirm the release downloads, checksums and stable
  formula match the release before announcing it.
