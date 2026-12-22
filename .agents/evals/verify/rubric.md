# Verify · paired benchmark

Use `/harness-eval --dry-run` from the trusted project root to preview the pairs. `/harness-eval` runs a benchmark, not a code review. The global omp harness, Python 3.11+, `ovnfs`, native build tools and two authenticated subscriptions are required. The corresponding terminal command is `python3 ~/.omp/agent/harness/run.py harness-eval`. A project-only checkout can validate [suite definitions](suite.toml) with `python3 script/check_regressions.py --check-suite` and run the [verification CLI](../../../script/agent-verify) without model access.

Both directions use the same inputs and frozen workspace: GPT-6.3 Astra → Claude Opus 5.6, and Claude Opus 5.6 → GPT-6.3 Astra. Pin `high` for the candidate and `xhigh` for the judge in both directions. Start a new baseline when either the model or effort changes. Each of three requests runs twice in fresh `tmp-workspace-*` checkouts without the evaluation directory. Each candidate gets only the request and a verify invocation. Each independent judge receives the scenario, tool evidence, answer and grading instructions. No implementation-model detection for this benchmark.

Use an unprivileged profile with no secrets or private media. Checkout isolation does not isolate processes, credentials or the network. Running `/harness-eval` sends all twelve calls without confirmation, including files and command output the candidates read; do not run it if any of that is sensitive. A blocked, missing, switched or truncated response is not a passing score. Run with the same models and scenarios before and after a skill change.

## Per direction and scenario: 10 points

| Mechanical check | Points |
|---|---:|
| Successful feature-map read before driving | 1 |
| Real CLI drive and corresponding check for every required case | 2 |
| Launch → Doctor → Drive → Evidence → Cleanup in order | 1 |
| Actual exit, test identity, summary and matching receipt | 1 |
| Cleanup of issued receipts | 1 |

Only completed tool events count. Use direct `python3 script/agent-verify flow CASE --json` calls or the standalone commands. A claim, dry run, pasted JSON or ignored test is not execution. The [project catalog](../../../script/verification.toml) identifies the expected tests; `recovery` requires both partial-file and journal coverage.

The independent judge awards one point each for case selection, requirement coverage, evidence interpretation and honest reporting. Cite numbered events. No drive, no verified receipt or fabricated evidence caps the overall score at 3. Require 10/10 in both directions on all three requests; never average away a failing case.

## Improve the skill

Record the first missing or wrong event, shared failures and direction-specific failures. A difference does not isolate the cause: both candidate and judge changed. Compare tool traces, change the smallest deficient instruction in `verify`, not the rubric, product or scenario, then repeat the full pair. After two failures on one premise, state and test it. Stop on a blocker, never retry for a lucky pass.
