---
name: test-linux-platform-option
accept: sh -n scripts/test-linux.sh && test "$(PLATFORM=bogus/arch CONTAINER_CLI=true sh scripts/test-linux.sh 2>&1 | grep -c 'bogus/arch')" -ge 1 && grep -q 'PLATFORM=linux/amd64' docs/status.md
---
`scripts/test-linux.sh` runs the formatter, Clippy and the tests in a Debian 13 container, always on the container runtime's native architecture. On an Apple Silicon Mac that is aarch64, so x86_64 Linux has never been compiled or run (docs/status.md says so). Let the script run another architecture under emulation.

- Read an optional `PLATFORM` environment variable. Unset or empty means today's behaviour. The only accepted values are `linux/amd64` and `linux/arm64`. Any other value makes the script fail with exit 2 and a message that names the value and lists the accepted ones. This validation must be the first check the script makes, before it looks for the container CLI or at the Git state.
- When set, pass `--platform "$PLATFORM"` to every command that pulls, creates or runs a container from an image (both the Debian base image and the `rust:<version>` image the toolchain is copied out of), so the toolchain and the container have the same architecture. Do not repeat the flag by hand at each call: build it once and reuse it.
- Print the platform in the script's first step line, and after starting the container print the output of `uname -m` from inside it, so a log shows which architecture really ran.
- Document `PLATFORM` in the header comment under "Environment", with the note that an emulated run is several times slower and that the wall-clock bounds of some integration tests may not hold under emulation (rerun a failing timing test alone before investigating).
- Keep the script POSIX `sh` (it must pass `sh -n` and work under `dash`), keep the existing cleanup trap, and do not change what runs inside the container.

Documentation: in docs/status.md, in the paragraph that says "x86_64 Linux has still not been compiled or run", add the command to do it (`PLATFORM=linux/amd64 sh scripts/test-linux.sh`) and keep the statement that it has not been run yet; mention the variable where README.md or CONTRIBUTING.md describe `scripts/test-linux.sh`, if they do.

You cannot run containers here and must not try. Check the script with `sh -n scripts/test-linux.sh` and `sh .swarm/accept`. Do not run the test suite: the merge queue runs it. Add one line under "Unreleased / Added" in CHANGELOG.md. Keep the change small and focused on this task; other agents are changing nearby files (CHANGELOG.md, docs/status.md) at the same time, so do not reformat or reorder text you are not changing.
