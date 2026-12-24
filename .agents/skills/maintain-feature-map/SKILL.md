---
name: maintain-feature-map
description: Synchronize the Foil feature map and verification playbook with current code.
disable-model-invocation: true
---

# maintain-feature-map

Run only on explicit invocation. The only writable paths are `docs/feature-map.md` and `.agents/skills/verify/SKILL.md`. **Never edit product code**, tests, fixtures, scripts, configuration, or other docs. If the procedure or product needs a fix outside those two files, report it without editing it.

- Trace the affected entry points in current source and read the verification CLI's actual interface. Compare the path, invocation or control, preconditions, success criteria, and cleanup to the two files. Remove entries for capabilities that no longer exist; replace stale details rather than adding parallel instructions.
- Update each affected feature-map entry with its name, source entry point, actual way to drive it, and observable pass criteria. Distinguish user-facing behavior from indirect signals such as logs or exit codes.
- Keep `verify` in `Launch → Doctor → Drive → Evidence → Cleanup` order. Align its commands and required evidence with the map and CLI; keep feature-specific routes in the map rather than duplicating them in the skill. Reference actual supported commands only.
- Report changed entries and source references. Label direct source observations `[확인]` and behavior deduced from them `[추론]`. Source inspection is not runtime proof; if runtime verification was not run, retain `skip: reason`. Use `verify` for live proof only when explicitly invoked, without expanding this playbook's edit scope.
