---
name: verify
description: Explicitly verify Foil behavior and collect reproducible runtime evidence.
disable-model-invocation: true
---

Use the current checkout, not a prior run. Copy all five steps into the checklist. From the root, execute each command separately using the literal CLI path, not shell aliases, pipelines or chained commands. Read [the feature map](../../../docs/feature-map.md) and name the exact case, entry path and observable outcome before running `python3 script/agent-verify flow CASE --json` once per mapped case. Use its ordered `steps` as evidence for all five stages; use the standalone commands below when driving the stages separately. Use `--help` or `--dry-run` to plan, never as proof.

1. **Launch** — `python3 script/agent-verify launch --json` starts the real CLI, not the desktop. For native checks also start `cargo app` in a clean test profile; never use a user's media, recovery directory or credentials.
2. **Doctor** — `python3 script/agent-verify doctor --json`. Record the pinned Rust version, OS, architecture and workspace member count. For native work verify the correct window and permissions. Stop on failure; record the error and recovery. Two failures on one premise: state and test it before patching.
3. **Drive** — `python3 script/agent-verify run CASE --json` opens the production view in a headless window or runs the named journal operation. Capture its fresh `id`. For unlisted behavior additionally perform the mapped native action or focused test; a nearby pass is insufficient.
4. **Evidence** — `python3 script/agent-verify check CASE ID --json`. Require exit 0, `ok: true`, non-dry output and matching `id`, `proof` and `summary` with one pass, no failures or ignored tests. Retain command, actual proof, exit, warnings and limits. Never reuse an ID across edits, checkouts or sessions. Distinguish asserted values from printed output. Limit each claim to the data actually compared. Take before/after baselines immediately before the action under test, and list anything not restored. For UI changes inspect the native result, keyboard and focus; capture a screenshot. No inference of hardware, OS or live provider results.
5. **Cleanup** — `flow` attempts cleanup in a finally path; when using standalone commands, run `python3 script/agent-verify cleanup ID --json` in a finally path for every issued ID, even after failure. Match `removed` to the ID. Close only owned instances and remove only owned fixtures. Report cleanup errors; no receipt issued means `skip: no receipt` for deletion only.

Complete only with `[확인]` evidence for the requested path and cleanup. Mark deductions `[추론]`, uncertainty `[추측]` and unverified work `skip: reason`. A failed command, missing action or zero tests cannot pass. For GPUI scheduler failures follow [the Foil GPUI rules](../../rules/foil-gpui.md).
