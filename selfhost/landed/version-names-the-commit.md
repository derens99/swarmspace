---
name: version-names-the-commit
accept: cargo run -q --locked -p swarm-cli -- --version | grep -Eq '^swarm [0-9]+\.[0-9]+\.[0-9]+ \(([0-9a-f]{12}|commit unknown)\)$' && cargo test --locked -p swarm-cli --test cli version_flags 2>&1 | grep -q 'test result: ok. [1-9]'
---
`swarm --version` prints `swarm 0.2.0` for every build since the `v0.2.0` tag. `scripts/self-host.sh` runs the installed `swarm`, not the one built from the working tree, and nothing tells the two apart: an installed binary that still had options `main` had removed printed the same version line as a fresh build. Make the version line name the commit the binary was built from.

Where the code is:

- crates/swarm-cli/src/main.rs: the `"--version" | "-V"` arm prints `swarm {}` with `env!("CARGO_PKG_VERSION")`. `overview_help` also prints the package version in its first line; leave that line as it is.
- crates/swarm-cli/tests/cli.rs: `version_flags_print_the_package_version` expects exactly `swarm <version>\n`.
- There is no build script in the workspace yet.

What to do:

1. Add crates/swarm-cli/build.rs (standard library only, no dependencies). It runs `git rev-parse --short=12 HEAD` with the crate directory (`CARGO_MANIFEST_DIR`) as the working directory. If Git runs, exits 0 and prints 12 lowercase hexadecimal characters, emit `cargo:rustc-env=SWARM_BUILD_COMMIT=<those characters>`. In every other case (no `git`, not a repository, a failure, unexpected output) emit `cargo:rustc-env=SWARM_BUILD_COMMIT=` with an empty value. The build must never fail because of Git. A gate checkout keeps its Git directory outside the tree, so the empty case is normal there.
2. Make the build script run again when the commit changes: ask Git for the directory with `git rev-parse --absolute-git-dir` and emit `cargo:rerun-if-changed=` for `<git-dir>/HEAD` and `<git-dir>/logs/HEAD` when those files exist. Always emit `cargo:rerun-if-changed=build.rs`. Do not emit a path that does not exist, because Cargo then reruns the script on every build.
3. In main.rs, make `--version` and `-V` print `swarm <version> (<commit>)` when `env!("SWARM_BUILD_COMMIT")` is not empty, and `swarm <version> (commit unknown)` when it is. One line, as now.
4. Rename the test in cli.rs to `version_flags_print_the_package_version_and_commit` and make it accept both forms: the line starts with `swarm <CARGO_PKG_VERSION> (`, ends with `)`, and what is between the brackets is either 12 lowercase hexadecimal characters or `commit unknown`.
5. Documentation. README.md has a sentence near the end that says `swarm --version` and `swarm -V` print `swarm <version>`: change it to describe the new line and say that `commit unknown` means the build had no Git repository to read. Add one line directly under the `### Changed` heading of the Unreleased section in CHANGELOG.md.

The build script may call `git` with `std::process::Command` directly: the hardened `git_command` helper lives in a crate a build script cannot use, and the script runs in the developer's own checkout at build time. Say so in a comment in build.rs.

Follow the conventions in the repository instructions file (zero external crates, errors name what was wrong). Do not run the whole test suite yourself: the merge queue runs it. Run `cargo test --locked -p swarm-cli --test cli version_flags` and `cargo test --locked -p swarm-cli --test help`, then `cargo fmt --all` and `cargo clippy --all-targets --locked -- -D warnings`, then `sh .swarm/accept`. Keep the change small and focused on this task; other agents are changing CHANGELOG.md and README.md at the same time, so do not reformat or reorder text you are not changing.
