---
name: foil-flow
description: Implement an approved Foil plan or a small, well-defined fix and verify the result.
disable-model-invocation: true
---

# foil-flow

Use only when invoked. Native `/plan` owns planning and approval. In plan mode, do not implement. Once approved, use the existing plan, not a second design pass. A small, unambiguous fix needs no plan.

1. State the goal and minimum scope. Copy the approved steps verbatim into the implementation checklist; keep omissions as `skip: reason`. For a direct fix name the observable acceptance criterion.
2. Change the owning Foil module first. Check domain types and units at the boundary. Remove obsolete paths and single-use wrappers without a meaningful contract. Update callers and affected guards together. Prefer a repeatable codemod for large mechanical changes.
3. If an unplanned architecture or UX choice changes the agreed scope, stop and surface it for review. For genuinely new designs compare two or three disposable prototypes where useful, not speculative production abstractions.
4. Run the [required checks](../../../AGENTS.md#required-checks-from-the-root). For behavior use [verify](../verify/SKILL.md) and the matching feature-map cases. A headless pass cannot establish a native interaction or hardware result.
5. Report changed paths, commands, results and remaining limits using `[확인]`, `[추론]` and `[추측]`. Do not commit, publish or transfer evidence without authorization.
