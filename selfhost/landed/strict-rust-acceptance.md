---
name: strict-rust-acceptance
accept_first: true
accept: out=$(cargo test --locked -p swarm-cli --test rust_acceptance requires_exact_passing_test -- --exact 2>&1) && printf '%s\n' "$out" | grep -Fx 'test requires_exact_passing_test ... ok' || { printf '%s\n' "$out"; exit 1; }; out=$(cargo test --locked -p swarm-cli --test rust_acceptance propagates_cargo_failure -- --exact 2>&1) && printf '%s\n' "$out" | grep -Fx 'test propagates_cargo_failure ... ok' || { printf '%s\n' "$out"; exit 1; }
---

Add scripts/accept-rust-test.sh and crates/swarm-cli/tests/rust_acceptance.rs
only. Implement a POSIX sh helper invoked as sh scripts/accept-rust-test.sh
<package> <lib|integration-target> <fully-qualified-test> [more-tests...].
For each requested name run cargo test --locked -p PACKAGE with --lib or
--test TARGET and the name followed by -- --exact. Require successful cargo
exit AND the exact literal line "test NAME ... ok". Fail on missing, ignored,
substring-only or zero tests, and print useful output naming the failed
test. Reject missing args. Tests should use a private temporary fake cargo
via child PATH (no nested cargo builds), exercise both target types, multiple
names, ignored and zero matches and a failing cargo with a misleading ok line.

Add these exact new test names, in their indicated modules:
- requires_exact_passing_test
- propagates_cargo_failure

Only edit the files assigned above. Other workers own the other tasks and the
coordinator will update documentation. Use std only. No commits or subagents.
Run cargo fmt --all after editing. The coordinator will run the tests serially
so do not run Cargo tests or .swarm/accept yourself. Check your diff against
all requirements, including the new tests, before finishing.
