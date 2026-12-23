# Swarmspace crate map

The workspace has no registry or Git dependencies. From the root, run
`cargo tree --workspace --locked --offline --depth 1` to see direct edges.

| Crate | Responsibility | Internal dependencies |
| --- | --- | --- |
| swarm-core | Task graph, effort and policy types, JSON, TOML, hashes and formatting | None |
| swarm-syntax | Token boundaries, delimiter tracking, import and test classification | None |
| swarm-workspace | File and process-group primitives, snapshots, slots and atomic writes | None |
| swarm-coord | Coordination, queues and resource limits | None |
| swarm-exec | Child processes, sandbox and isolated Git checkouts | core, workspace |
| swarm-checks | Gate selection, test identities and assertion checks | core, syntax, workspace |
| swarm-queue | Scheduling, publication, saved runs and product workflows | All six above |
| swarm-cli | Commands and CLI tests | queue, workspace |

## Where to make changes

The queue re-exports the public APIs that moved. Keep new helpers in the
lowest layer that has their inputs. In particular, the execution layer takes
a `ProcessContext`. The queue supplies `RunContext`, which owns per-run
cancellation, planning and publication guards. A child launcher has no reason
to know which planner or goal initiated a check.

Run records and resume inputs live in `run_record`. The `activity` module
checks held leases. The `blocks` module builds snapshots and standalone pages.
The HTTP server in `viz` handles authenticated commands. Both the browser and
the Antigravity app use the same HTML, CSS and JavaScript from the queue.
After editing shared assets, run `npm run build --offline` from
`plugins/antigravity/app` with its development dependencies installed.

## Scanner limits

The shared tokenizer preserves UTF-8 byte offsets and line endings while
masking comments and literals. Consumers still decide what counts as an
interface, an assertion, a candidate mutation or a safe structural merge.
The tokenizer treats interpolated strings as opaque. It cannot resolve
types, macros, JSX or regular-expression grammar. For affected-test selection
there are also [optional native checks](standalone-guide.md#native-affected-test-checks).
