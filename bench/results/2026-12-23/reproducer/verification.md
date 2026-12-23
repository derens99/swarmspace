# Prototype verification

On macOS arm64 with Rust 1.87.0, `sh scripts/verify.sh` passed on the
uncommitted prototype based on `eef2d7ebf512`.

- Plugin copies, local documentation links and CLI flag coverage passed.
- Formatting and Clippy with warnings denied passed.
- 1,466 Rust tests passed in 25 test binaries, with zero failures or ignores.
- 277 offline Python tests passed, with zero skips or expected failures.
- All six new reproducer tests passed, including a native-sandbox audit and
  frozen replay that preserved repository HEAD and working files.

The historical live trial finished before the suite started. Both used
temporary Swarm homes. Linux runtime validation was not performed in this
session. Full raw verification output remains in the private trial lab.
