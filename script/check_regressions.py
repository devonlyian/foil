#!/usr/bin/env python3
"""A successful Cargo exit with missing or ignored regression tests is not a pass."""
import argparse
from pathlib import Path
import re
import subprocess
import sys
import tomllib


ROOT = Path(__file__).resolve().parents[1]
CATALOG = ROOT / "script" / "verification.toml"
CASES = tomllib.loads(CATALOG.read_text(encoding="utf-8"))["cases"]


def check_suite():
    folder = ROOT / ".agents" / "evals" / "verify"
    suite = tomllib.loads((folder / "suite.toml").read_text(encoding="utf-8"))
    names = re.findall(r"^## ([a-z0-9_-]+)$", (folder / "scenarios.md").read_text(encoding="utf-8"), re.M)
    if not names or sorted(names) != sorted(suite["required"]):
        sys.exit("Each verification scenario must have exactly one required case group.")
    if not CASES or len(set(CASES.values())) != len(CASES):
        sys.exit("Each verification case must identify a distinct regression test.")
    for name, cases in suite["required"].items():
        if not cases or not set(cases) <= CASES.keys():
            sys.exit(f"Missing or unknown verification cases for {name}: {cases}")
    if ROOT / suite["catalog"] != CATALOG:
        sys.exit("The Eval and regression gate must share the same test catalog.")
    for key in ("map", "skill", "cli"):
        if not (ROOT / suite[key]).is_file():
            sys.exit(f"Missing {key}: {suite[key]}")
    print(f"{len(names)} verification scenarios; {len(CASES)} required regressions.")


def command_for(case):
    target = ["-p", "foil-audio", "--lib"] if case == "journal" else ["-p", "foil-gpui", "--bin", "foil-app"]
    return ["cargo", "test", "--locked", *target, "--", "--exact", CASES[case], "--color", "never", "--format", "pretty"]


def pass_line(case):
    return f"test {CASES[case]} ... ok"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--workspace", action="store_true", help="check the existing full native CI run instead of targeted tests")
    mode.add_argument("--check-suite", action="store_true", help="validate the project Eval without running models")
    args = parser.parse_args()
    if args.check_suite:
        return check_suite()
    required = {pass_line(case) for case in CASES}
    if args.workspace:
        commands = [["cargo", "test", "--locked", "--workspace", "--", "--color", "never", "--format", "pretty"]]
    else:
        commands = [command_for(case) for case in CASES]
    for command in commands:
        with subprocess.Popen(command, stdout=subprocess.PIPE) as process:
            for line in process.stdout:
                sys.stdout.buffer.write(line)
                required.discard(line.decode("utf-8", errors="replace").strip())
            if process.wait():
                return process.returncode
    for missing in sorted(required):
        print(f"Required regression did not pass: {missing}. Check filters, renames and #[ignore].", file=sys.stderr)
    return int(bool(required))


if __name__ == "__main__":
    sys.exit(main())
