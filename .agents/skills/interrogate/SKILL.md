---
name: interrogate
description: Review a git diff against the original requirements without changing it.
disable-model-invocation: true
---

# interrogate

Run only on explicit invocation. This is a read-only adversarial review, not an implementation or verification pass.

- Take the original requirements and the requested `git diff` as the only review inputs. Use the requested comparison range; for an uncommitted change without a specified range, use `git diff HEAD` to include staged and unstaged tracked changes. State the range and any omitted scope. Do not inspect other files, use implementation notes, or take the author's verification claims as proof.
- Prefer an independent reviewer from a different model family when available. Give that reviewer only the requirements, diff, and this review procedure. If unavailable, perform a separate review pass and state `skip: different model family unavailable`. Never transfer the inputs to an unauthorized service.
- Look for vulnerabilities, breached trust or dependency boundaries, regressions against requirements, and missing proof. Treat an unchecked runtime claim as missing evidence, not a demonstrated bug. For missing runtime proof, name the feature, expected observation and missing verification step without performing it.
- Report findings only, highest severity first: severity, changed `path:line`, affected requirement or boundary, concrete impact, and supporting or missing evidence. Mark direct diff observations `[확인]`, consequences deduced from the diff `[추론]`, and untested possibilities `[추측]`. If no defects are supported by the diff, say so and list evidence gaps separately. Do not apply fixes, write files, run tests, or change git state.
