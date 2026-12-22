---
description: Foil · verify a feature with runtime evidence and cleanup, without edits
argument-hint: "<case or feature, e.g. panic>"
---

Read `.agents/skills/verify/SKILL.md` and `docs/feature-map.md` from the repository root. Follow verify without editing the repository. Select matching cases from the map, not raw shell arguments. Use `python3 script/agent-verify flow <case> --json`. If no case covers the request, use the mapped native path or report exactly what remains unverified. Show evidence and cleanup, not just the exit code.

Target: $ARGUMENTS
