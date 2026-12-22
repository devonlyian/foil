---
name: reflect
description: Score the current session and turn repeated friction into ranked proposals in one review.
disable-model-invocation: true
---

# reflect

Run only on explicit invocation. Use the global `/reflect` procedure in `~/.omp/agent/commands/reflect.md` once, not a second session evaluation. Only send the evidence the harness collects to the opposite-family judge. If the global harness is unavailable, disclose the missing independent score and perform a local evidence review only. Do not apply patches under this playbook.

- Read the relevant user turns and their associated edits, diffs, or verification records from session history. Group repeated corrections by the underlying failure rather than phrasing. Cite at least two distinct occurrences per pattern; a single complaint is not a repeated issue. Separate direct user feedback from the agent's own conclusions.
- For each issue, identify where the bad outcome first became possible and rank concrete patch options:
  1. **Architecture/types:** name the owning boundary, type, or data flow change that prevents the invalid state.
  2. **Lint/CI (Hard Rule):** name the check and where it runs, plus the precise failure it must catch.
  3. **Skill/rule (Soft Rule):** name the file, trigger, and wording or checklist step. Do not substitute prose for a feasible hard guard.
- Recommend the strongest feasible option per issue; mark each inapplicable tier `skip: reason`. Give the target path or owning layer, intended patch, acceptance evidence, and source turns. For behavioral changes, name the feature and what a runtime check must observe before cleanup.
- Label direct history or code observations `[확인]`, supported cause and impact deductions `[추론]`, and unresolved assumptions `[추측]`. If there is insufficient repeated feedback, report that with the history scope inspected; do not invent a pattern.
