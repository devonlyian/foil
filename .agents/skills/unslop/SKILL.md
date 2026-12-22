---
name: unslop
description: Cut PR descriptions, commit messages, and reports to facts and evidence.
disable-model-invocation: true
---

# unslop

Run only on explicit invocation. Rewrite only the named PR description, commit message, or report; do not alter implementation, publish a PR, or rewrite git history.

- Delete meta introductions, self-praise, hype, repeated conclusions, and adjectives that add no meaning. Start with the user-visible change or the decision and its consequence.
- Keep scope, material rationale, actionable caveats, and proof. Use exact paths, commands, outcomes, and measured counts or timings where supplied; do not invent numbers or upgrade a claim to a result. Preserve `[확인]`, `[추론]`, `[추측]`, and `skip: reason` when they qualify a claim.
- For a PR, state what changed and how it was checked. For a commit, use a concrete action in the subject and keep only non-obvious rationale in the body. For a report, lead with the outcome and keep evidence and caveats next to it. Preserve material verification outcomes, including cleanup failures.
- Return the rewritten text only, or edit the named local text file if explicitly requested. Do not silently change the meaning to make the text shorter.
