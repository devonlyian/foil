# Foil · operating rules

Keep one reversible outcome per PR (usually 50–1,000 changed lines). Use native `/plan` for design decisions; implement an approved plan without a second planning pass.

## Boundaries

Colocate code and tests in the nearest feature under `crates/foil-*/src`. [Dependency policy](docs/architecture.md) applies through helpers and build dependencies.
`foil-project` (commands, permissions, history), `foil-dsp` (signal) and `foil-registry` (catalog) are leaves. Audio owns devices, routing and host IPC; AI owns model orchestration. Neither may depend on the other or the shells.
`foil-gpui` (desktop) and `foil-cli` (headless) never import each other. Before GPUI work read [Foil GPUI rules](.agents/rules/foil-gpui.md) and `gpui-kit` Coding Guides. For UI also read `gpui-kit-design-guides` and [Foil design](.stitch/DESIGN.md).
Use the checked-out source, tests and Cargo.lock, not [roadmap requirements](docs/prd.md), as API evidence. Comment only non-obvious constraints. Keep procedures out of this file.
Do not `unwrap`/`expect` recoverable errors. Propagate with `?` or expose the failure and recovery in UI/CLI; never claim a failed save or incomplete render succeeded.
Parse and bound external data once at entry, then trust typed values. Use explicit units, tempo map and sample rate. Surface failures, preserve inputs and last valid results; never silently discard errors.
All clients use project command validation, permissions and history. Keep UI, conversations and device connections out of musical Undo. Never overwrite sources or takes. Analyze and render one fixed revision; stale results cannot validate another.
Enforce read-only access at execution. Isolate AI and extension proposals; check the working revision and validate the entire batch before one undoable approval. Drop results after cancellation, dismissal or revocation.
Keep editing offline. Store secrets in OS credentials, never logs, projects or history. Minimize external context. Name provider and exact audio (including excerpts) before separate consent. Edit approval never authorizes transfers, recording or broadcast.
Keep [restricted extensions](docs/extensions.md) separate from isolated audio plug-ins. AI control tier is not trust.
No allocation/free, blocking, file/network I/O, logging, inference or IPC waits in audio callbacks. Signal errors via preallocated queues or counters. Prepare graphs and delay compensation and reclaim on the control thread; swap at block boundaries. Drop late host results.
Dedicated Panic works regardless of focus or queue capacity; it is distinct from contextual Live Esc. Mute all outputs until explicit resume; reconnect, scene changes and Undo never clear Panic.
Arrange edits and branches cannot mutate pinned Live snapshots; replace only with approval and playback, recording and Live stopped. Separate Live mixes and device mappings. View, scene and fader changes must not reroute or enable broadcast. Chat, Click and AI previews stay monitor-only through sends.

## Required checks from the root

Use the pinned toolchain, Python 3.11+ and `--locked`. Run affected crates and callers; record command, result, OS/arch and remaining limits.
- `cargo fmt -p <crate> -- --check` and `cargo check --locked -p <crate>`
- `python3 script/check_rust.py` (Clippy all targets, warnings denied, bounded exceptions)
- `cargo test --locked -p <crate> <case>` and `python3 script/check_regressions.py` for the required app paths
- `python3 script/check_workspace.py` for dependency and membership changes; when changing policy also `python3 script/test_check_workspace.py`. Inherit workspace lints and shared dependencies; `test-support` is dev-only.
- For behavior, follow [verify](.agents/skills/verify/SKILL.md); use `python3 script/agent-verify flow <case> --json` for mapped cases. UI changes need a native screenshot and keyboard/focus proof. Builds do not prove device output or another OS.
- Docs only: check local links and moved references instead of Rust builds.

## Explicit playbooks · `.agents/skills/<name>/SKILL.md`

Use `/foil-verify` for product checks. With the global omp harness: `/cross-review` for independent diff review, `/reflect` for session assessment and recurring friction, `/harness-eval` for the [paired verification eval](.agents/evals/verify/rubric.md). Review risk policy: [project routing](.agents/harness.toml).

| Skill | Invoke for |
|---|---|
| `foil-flow` | Implement an approved plan or a well-scoped fix |
| `verify` | Prove behavior using the [feature map](docs/feature-map.md) |
| `maintain-feature-map` | Repair stale map and verification steps only |
| `no-comments` | Replace workaround commentary with enforceable constraints |
| `interrogate` | Independent, read-only diff review |
| `unslop` | Trim PR, commit or report prose |
| `reflect` | Score the session and rank fixes for repeated issues |
