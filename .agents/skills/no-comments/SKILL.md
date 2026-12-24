---
name: no-comments
description: Replace stale hack and history comments with enforceable constraints.
disable-model-invocation: true
---

# no-comments

Run only on explicit invocation. Work in the requested code scope and respect its edit restrictions. This is not a blanket comment ban.

- Find comments that defend a workaround, narrate old implementations, or restate what the code already says. Read the owning code and callers to distinguish a stale note from a real constraint; confirm whether the workaround is still needed before removing it.
- Delete obsolete history and repetition. Put a live constraint in its owner: use a type to make invalid states unrepresentable, an assertion for an internal invariant, a regression test for externally observable behavior, or a lint for a forbidden pattern. Pick the narrowest enforceable form. Preserve behavior unless the user authorized a change.
- Keep the irreducible **why**: external contracts, safety justifications, and non-obvious tradeoffs that the code or guard cannot show. Do not remove required directives, public API documentation, or a useful explanation without an adequate replacement. If a live constraint cannot be enforced within scope, retain the explanation and report why.
- Report what was removed, what now enforces each retained constraint, and what was not checked (`skip: reason`). Cite actual evidence as `[확인]`; distinguish unverified deductions as `[추론]` or assumptions as `[추측]`.
