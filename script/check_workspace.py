#!/usr/bin/env python3
import json
from collections import defaultdict, deque
from pathlib import Path
import subprocess
import sys
import tomllib


ROOT = Path(__file__).resolve().parents[1]
LOWER_ROLES = ("foil-project", "foil-dsp", "foil-registry", "foil-audio", "foil-ai")
ALLOWED_ROLES = {
    "foil-project": (),
    "foil-dsp": (),
    "foil-registry": (),
    "foil-audio": ("foil-project", "foil-dsp", "foil-registry"),
    "foil-ai": ("foil-project", "foil-registry"),
    "foil-extensions": ("foil-registry",),
    "foil-extension-host": ("foil-extensions", "foil-registry"),
    "foil-gpui": LOWER_ROLES + ("foil-extensions", "foil-extension-host"),
    "foil-cli": LOWER_ROLES,
}
DEPENDENCY_TABLES = (
    "dependencies", "build-dependencies", "dev-dependencies",
    "build_dependencies", "dev_dependencies",
)


def forbidden_chains(graph, source):
    parents = {source: None}
    pending = deque([source])
    while pending:
        package = pending.popleft()
        if package != source and package in ALLOWED_ROLES and package not in ALLOWED_ROLES[source]:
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


def dependency_name(alias, declaration):
    return declaration.get("package", alias) if isinstance(declaration, dict) else alias


def manifest_dependencies(document):
    for table in DEPENDENCY_TABLES:
        for alias, declaration in document.get(table, {}).items():
            yield table, alias, declaration
    for target, tables in document.get("target", {}).items():
        for table in DEPENDENCY_TABLES:
            for alias, declaration in tables.get(table, {}).items():
                yield f"target.{target!r}.{table}", alias, declaration


def violations(metadata):
    with (ROOT / "Cargo.toml").open("rb") as file:
        root = tomllib.load(file)
    shared = root.get("workspace", {}).get("dependencies", {})
    unused = set(shared)
    shared_names = set()
    for alias, declaration in shared.items():
        name = dependency_name(alias, declaration)
        shared_names.add(name)
        if name == "gpui":
            yield f"Cargo.toml: [workspace.dependencies] {alias!r} declares gpui directly. Use gpui-kit instead."

    # Path overrides do not appear as local edges in the declared dependency graph.
    overrides = {f"patch.{source!r}": entries for source, entries in root.get("patch", {}).items()}
    overrides["replace"] = root.get("replace", {})
    for table, entries in overrides.items():
        for alias, declaration in entries.items():
            if isinstance(declaration, dict) and "path" in declaration:
                yield (
                    f"Cargo.toml: [{table}] {alias!r} uses a local path override. "
                    "Declare local dependencies as workspace members instead."
                )

    member_ids = set(metadata["workspace_members"])
    members = {}
    for package in metadata["packages"]:
        if package["id"] in member_ids:
            manifest = Path(package["manifest_path"]).resolve()
            if manifest.is_relative_to(ROOT):
                members[manifest] = package
            else:
                yield f"{manifest}: workspace member {package['name']!r} is outside the repository."

    member_names = {manifest.parent: package["name"] for manifest, package in members.items()}
    graph = {name: [] for name in member_names.values()}
    users = defaultdict(set)
    direct = []
    for manifest, package in members.items():
        name = package["name"]
        location = manifest.relative_to(ROOT)
        with manifest.open("rb") as file:
            document = tomllib.load(file)
        if document.get("lints", {}).get("workspace") is not True:
            yield f"{location}: add [lints] with workspace = true to inherit workspace lints."
        for table, alias, declaration in manifest_dependencies(document):
            if isinstance(declaration, dict) and declaration.get("workspace") is True:
                unused.discard(alias)
            else:
                direct.append((location, table, alias, dependency_name(alias, declaration)))

        # Cargo provides effective inherited features and actual package names, independent of aliases.
        non_dev_aliases = set()
        for dependency in package["dependencies"]:
            kind = dependency["kind"]
            dep_name = dependency["name"]
            alias = dependency["rename"] or dep_name
            target = f" for {dependency['target']}" if dependency["target"] else ""
            subject = f"{location}: {kind or 'normal'} dependency {alias!r}{target}"
            users[dep_name].add(name)
            if dep_name == "gpui":
                yield f"{subject} depends on gpui directly. Use gpui-kit instead."
            elif dep_name == "gpui-kit" and name != "foil-gpui":
                yield f"{subject} depends on gpui-kit. Only foil-gpui may depend on gpui-kit."
            if kind == "dev":
                continue
            non_dev_aliases.add(alias)
            if "test-support" in dependency["features"]:
                yield (
                    f"{subject} enables test-support. Remove the feature "
                    "(including inherited workspace features) or make the dependency dev-only."
                )
            if path := dependency.get("path"):
                member_name = member_names.get(Path(path).resolve())
                if member_name is None:
                    yield (
                        f"{subject} uses a local path outside the workspace: {path}. "
                        "Use an in-repository workspace member or make the dependency dev-only."
                    )
                else:
                    graph[name].append(member_name)
            elif dep_name in ALLOWED_ROLES:
                yield f"{subject} must refer to the workspace member {dep_name!r}, not an external package."

        for feature, entries in package["features"].items():
            for entry in entries:
                alias, _, forwarded = entry.partition("/")
                if forwarded == "test-support" and alias.removesuffix("?") in non_dev_aliases:
                    yield (
                        f"{location}: feature {feature!r} forwards {entry!r}. "
                        "Enable test-support only in dev-dependencies."
                    )

    for alias in sorted(unused):
        yield (
            f"Cargo.toml: unused [workspace.dependencies] entry {alias!r}. "
            "Remove it or inherit it in a workspace member."
        )
    shared_names.update(name for name, packages in users.items() if len(packages) > 1)
    for location, table, alias, name in direct:
        if name in shared_names:
            yield (
                f"{location}: [{table}] dependency {alias!r} must inherit {name!r} "
                "from [workspace.dependencies] with workspace = true."
            )

    for name in sorted(ALLOWED_ROLES.keys() - graph.keys()):
        yield (
            f"Missing workspace member {name!r}. "
            "Restore it or update the dependency policy in script/check_workspace.py."
        )

    for source in ALLOWED_ROLES:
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
