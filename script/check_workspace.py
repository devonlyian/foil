#!/usr/bin/env python3
import json
from collections import deque
from pathlib import Path
import subprocess
import sys
import tomllib


ROOT = Path(__file__).resolve().parents[1]
REALTIME_CRATES = ("foil-dsp", "foil-audio")
FORBIDDEN_CRATES = {"foil-gpui", "foil-ai"}


def forbidden_chains(graph, source):
    parents = {source: None}
    pending = deque([source])
    while pending:
        package = pending.popleft()
        if package in FORBIDDEN_CRATES:
            chain = []
            step = package
            while step is not None:
                chain.append(step)
                step = parents[step]
            yield " -> ".join(reversed(chain))
        for dependency in graph[package]:
            if dependency not in parents:
                parents[dependency] = package
                pending.append(dependency)


def violations(metadata):
    member_ids = set(metadata["workspace_members"])
    members = {
        Path(package["manifest_path"]).parent.resolve(): package
        for package in metadata["packages"]
        if package["id"] in member_ids
    }
    graph = {}
    for package in members.values():
        name = package["name"]
        graph[name] = []
        manifest = Path(package["manifest_path"])
        location = manifest.relative_to(ROOT)
        with manifest.open("rb") as file:
            if tomllib.load(file).get("lints", {}).get("workspace") is not True:
                yield f"{location}: add [lints] with workspace = true to inherit workspace lints."
        non_dev_aliases = set()
        for dependency in package["dependencies"]:
            kind = dependency["kind"]
            if kind == "dev":
                continue
            alias = dependency["rename"] or dependency["name"]
            non_dev_aliases.add(alias)
            if "test-support" in dependency["features"]:
                target = f" for {dependency['target']}" if dependency["target"] else ""
                yield (
                    f"{location}: {kind or 'normal'} dependency {alias!r}{target} enables "
                    "test-support. Remove the feature (including inherited workspace features) "
                    "or make the dependency dev-only."
                )
            if dependency.get("path"):
                member = members.get(Path(dependency["path"]).resolve())
                if member is not None:
                    graph[name].append(member["name"])

        for feature, entries in package["features"].items():
            for entry in entries:
                alias, _, forwarded = entry.partition("/")
                if forwarded == "test-support" and alias.removesuffix("?") in non_dev_aliases:
                    yield (
                        f"{location}: feature {feature!r} forwards {entry!r}. "
                        "Enable test-support only in dev-dependencies."
                    )

    for name in sorted((set(REALTIME_CRATES) | FORBIDDEN_CRATES) - graph.keys()):
        yield (
            f"Missing workspace member {name!r}. "
            "Restore it or update the dependency policy in script/check_workspace.py."
        )

    for source in REALTIME_CRATES:
        if source in graph:
            for chain in forbidden_chains(graph, source):
                yield f"Forbidden non-dev dependency chain: {chain}. Break this dependency path."


def main():
    try:
        result = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--locked", "--no-deps"],
            cwd=ROOT,
            stdout=subprocess.PIPE,
            check=True,
        )
    except subprocess.CalledProcessError as error:
        return error.returncode
    except OSError as error:
        print(f"Could not run cargo metadata: {error}", file=sys.stderr)
        return 1

    status = 0
    for violation in violations(json.loads(result.stdout)):
        print(violation, file=sys.stderr)
        status = 1
    return status


if __name__ == "__main__":
    sys.exit(main())
