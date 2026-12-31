import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
REQUIRED = (
    "foil-extensions", "foil-extension-host",
    "foil-project", "foil-dsp", "foil-registry", "foil-audio", "foil-ai", "foil-gpui", "foil-cli",
)
NORMAL_AND_DEV_KIT = """
[dependencies]
gpui-kit = { path = "../gpui-kit" }
[dev-dependencies]
gpui-kit = { path = "../gpui-kit", features = ["test-support"] }
"""
OPTIONAL_KIT = """
[dependencies]
kit = { package = "gpui-kit", path = "../gpui-kit", optional = true }
"""


class WorkspacePolicyTests(unittest.TestCase):
    def check(self, extra=None, *, missing=(), without_lints=(), shared="", external="", root_extra=""):
        extra = extra or {}
        with tempfile.TemporaryDirectory() as directory:
            area = Path(directory).resolve()
            root = area / "workspace"
            (root / "script").mkdir(parents=True)
            for path in ("script/check_workspace.py", "rust-toolchain.toml"):
                shutil.copyfile(ROOT / path, root / path)
            (root / "Cargo.toml").write_text(
                '[workspace]\nresolver = "3"\nmembers = ["crates/*"]\n'
                '[workspace.lints.clippy]\ntodo = "deny"\n'
                f'[workspace.dependencies]\n{shared}\n{root_extra}',
                encoding="utf-8",
            )
            for name in dict.fromkeys((*REQUIRED, "gpui-kit", *extra)):
                if name in missing:
                    continue
                crate = root / "crates" / name
                (crate / "src").mkdir(parents=True)
                (crate / "src/lib.rs").touch()
                manifest = (
                    f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2024"\n'
                )
                if name not in without_lints:
                    manifest += "[lints]\nworkspace = true\n"
                if name == "gpui-kit":
                    manifest += "[features]\ntest-support = []\ntest-support-extra = []\n"
                (crate / "Cargo.toml").write_text(manifest + extra.get(name, ""), encoding="utf-8")

            if external:
                crate = area / "external"
                (crate / "src").mkdir(parents=True)
                (crate / "src/lib.rs").touch()
                (crate / "Cargo.toml").write_text(
                    '[package]\nname = "external"\nversion = "0.1.0"\nedition = "2024"\n'
                    + external,
                    encoding="utf-8",
                )

            env = {**os.environ, "CARGO_NET_OFFLINE": "true"}
            subprocess.run(
                ["cargo", "generate-lockfile", "--offline"], cwd=root, env=env, check=True
            )
            return subprocess.run(
                [sys.executable, "script/check_workspace.py"],
                cwd=root, env=env, capture_output=True, text=True,
            )

    def assert_allowed(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")

    def assert_rejected(self, result, *diagnostics):
        self.assertEqual(result.returncode, 1, result.stderr)
        for diagnostic in diagnostics:
            self.assertIn(diagnostic, result.stderr)

    def test_roles_can_use_lower_layers(self):
        result = self.check(
            {
                "foil-audio": """
[dependencies]
project.workspace = true
foil-dsp.workspace = true
foil-registry.workspace = true
""",
                "foil-ai": """
[dependencies]
project.workspace = true
foil-registry.workspace = true
""",
                "foil-extensions": "[dependencies]\nfoil-registry.workspace = true",
                "foil-extension-host": "[dependencies]\nfoil-extensions.workspace = true",
                "foil-gpui": """
[dependencies]
foil-extensions.workspace = true
foil-extension-host.workspace = true
foil-ai.workspace = true
foil-audio.workspace = true
""",
                "foil-cli": """
[dependencies]
foil-ai.workspace = true
foil-audio.workspace = true
""",
            },
            shared="""
project = { package = "foil-project", path = "crates/foil-project" }
foil-dsp = { path = "crates/foil-dsp" }
foil-registry = { path = "crates/foil-registry" }
foil-extensions = { path = "crates/foil-extensions" }
foil-extension-host = { path = "crates/foil-extension-host" }
foil-ai = { path = "crates/foil-ai" }
foil-audio = { path = "crates/foil-audio" }
""",
        )
        self.assert_allowed(result)

    def test_extension_boundaries_through_build_helpers(self):
        for source, target in (
            ("foil-extensions", "foil-project"),
            ("foil-extension-host", "foil-project"),
            ("foil-ai", "foil-extension-host"),
            ("foil-cli", "foil-extension-host"),
            ("foil-extensions", "foil-extension-host"),
            ("foil-cli", "foil-extensions"),
            ("foil-audio", "foil-extensions"),
            ("foil-ai", "foil-extensions"),
        ):
            with self.subTest(source=source, target=target):
                result = self.check({
                    source: '[build-dependencies]\nhelper = { path = "../helper" }',
                    "helper": f'[dependencies]\n{target} = {{ path = "../{target}" }}',
                })
                self.assert_rejected(result, f"{source} -> helper -> {target}")

    def test_missing_lint_inheritance(self):
        result = self.check(without_lints=("foil-registry",))
        manifest = Path("crates") / "foil-registry" / "Cargo.toml"
        self.assert_rejected(result, str(manifest), "inherit workspace lints")

    def test_direct_test_support(self):
        result = self.check({"foil-gpui": """
[dependencies]
gpui-kit = { path = "../gpui-kit", features = ["test-support"] }
"""})
        self.assert_rejected(result, "normal dependency 'gpui-kit' enables test-support")

    def test_dev_dependencies_are_exempt(self):
        result = self.check({
            "foil-gpui": NORMAL_AND_DEV_KIT,
            "foil-dsp": '[dev-dependencies]\nfoil-ai = { path = "../foil-ai" }',
        })
        self.assert_allowed(result)

    def test_default_forwarding_on_shared_dependency(self):
        result = self.check({
            "foil-gpui": NORMAL_AND_DEV_KIT + '[features]\ndefault = ["gpui-kit/test-support"]',
        })
        self.assert_rejected(result, "feature 'default' forwards 'gpui-kit/test-support'")

    def test_forwarding_through_local_feature_and_alias(self):
        result = self.check({"foil-gpui": """
[dependencies]
kit = { package = "gpui-kit", path = "../gpui-kit" }
[features]
default = ["tools"]
tools = ["kit/test-support"]
"""})
        self.assert_rejected(result, "feature 'tools' forwards 'kit/test-support'")

    def test_weak_forwarding(self):
        result = self.check({
            "foil-gpui": OPTIONAL_KIT + '[features]\ntools = ["dep:kit", "kit?/test-support"]',
        })
        self.assert_rejected(result, "feature 'tools' forwards 'kit?/test-support'")

    def test_local_and_similarly_named_features(self):
        result = self.check({"foil-gpui": OPTIONAL_KIT + """
[features]
test-support = []
tools = ["dep:kit", "test-support", "kit/test-support-extra"]
"""})
        self.assert_allowed(result)

    def test_leaves_cannot_use_other_roles(self):
        result = self.check({
            "foil-project": '[dependencies]\nfoil-audio = { path = "../foil-audio" }',
            "foil-dsp": '[dependencies]\nfoil-ai = { path = "../foil-ai" }',
            "foil-registry": '[dependencies]\nfoil-project = { path = "../foil-project" }',
        })
        self.assert_rejected(
            result,
            "foil-project -> foil-audio",
            "foil-dsp -> foil-ai",
            "foil-registry -> foil-project",
        )

    def test_middle_roles_cannot_use_disallowed_roles_through_aliased_helpers(self):
        result = self.check(
            {
                "foil-audio": '[dependencies]\nreasoner.workspace = true',
                "foil-ai": '[dependencies]\nanalysis = { package = "helper", path = "../helper" }',
                "helper": '[dependencies]\nsignal = { package = "foil-dsp", path = "../foil-dsp" }',
            },
            shared='reasoner = { package = "foil-ai", path = "crates/foil-ai" }\n',
        )
        self.assert_rejected(result, "foil-audio -> foil-ai", "foil-ai -> helper -> foil-dsp")

    def test_helpers_can_have_allowed_transitive_role_dependencies(self):
        result = self.check({
            "foil-audio": '[dependencies]\nhelper = { path = "../helper" }',
            "helper": '[dependencies]\nfoil-dsp = { path = "../foil-dsp" }',
        })
        self.assert_allowed(result)

    def test_ui_and_cli_cannot_depend_on_each_other(self):
        for source, target in (("foil-gpui", "foil-cli"), ("foil-cli", "foil-gpui")):
            with self.subTest(source=source):
                result = self.check({source: f'[dependencies]\n{target} = {{ path = "../{target}" }}'})
                self.assert_rejected(result, f"{source} -> {target}")

    def test_missing_required_member(self):
        result = self.check(missing=REQUIRED)
        self.assert_rejected(result, *(f"Missing workspace member {name!r}" for name in REQUIRED))

    def test_missing_members_do_not_hide_other_violations(self):
        result = self.check(
            {"foil-dsp": '[dependencies]\nfoil-ai = { path = "../foil-ai" }'},
            missing=("foil-audio", "foil-gpui"),
        )
        self.assert_rejected(
            result,
            "Missing workspace member 'foil-audio'",
            "Missing workspace member 'foil-gpui'",
            "foil-dsp -> foil-ai",
        )

    def test_optional_target_specific_build_dependencies(self):
        result = self.check({"foil-audio": """
[target.'cfg(windows)'.build-dependencies]
model = { package = "foil-ai", path = "../foil-ai", optional = true }
gpui-kit = { path = "../gpui-kit", features = ["test-support"] }
"""})
        self.assert_rejected(
            result,
            "foil-audio -> foil-ai",
            "build dependency 'gpui-kit' for cfg(windows) enables test-support",
            "Only foil-gpui may depend on gpui-kit",
        )

    def test_external_path_cannot_hide_role_dependency(self):
        result = self.check(
            {"foil-project": '[dependencies]\nexternal = { path = "../../../external" }'},
            external='[dependencies]\nfoil-ai = { path = "../workspace/crates/foil-ai" }\n',
        )
        self.assert_rejected(result, "normal dependency 'external' uses a local path outside the workspace")

    def test_path_override_cannot_hide_role_dependency(self):
        result = self.check(
            {"foil-project": '[dependencies]\nexternal = "0.1.0"'},
            external='[dependencies]\nfoil-ai = { path = "../workspace/crates/foil-ai" }\n',
            root_extra='[patch.crates-io]\nexternal = { path = "../external" }\n',
        )
        self.assert_rejected(result, "[patch.'crates-io'] 'external' uses a local path override")

    def test_dev_only_external_path_is_allowed(self):
        result = self.check(
            {"foil-dsp": '[dev-dependencies]\nexternal = { path = "../../../external" }'},
            external='[dependencies]\nfoil-ai = { path = "../workspace/crates/foil-ai" }\n',
        )
        self.assert_allowed(result)

    def test_direct_gpui_is_forbidden_even_through_a_dev_alias(self):
        result = self.check({
            "foil-gpui": '[dev-dependencies]\nplatform = { package = "gpui", path = "../gpui" }',
            "gpui": "",
        })
        self.assert_rejected(result, "dev dependency 'platform' depends on gpui directly")

    def test_gpui_kit_is_restricted_even_in_a_helper(self):
        result = self.check({
            "foil-cli": '[dependencies]\nhelper = { path = "../helper" }',
            "helper": '[dependencies]\nkit = { package = "gpui-kit", path = "../gpui-kit" }',
        })
        self.assert_rejected(result, "normal dependency 'kit' depends on gpui-kit. Only foil-gpui")

    def test_gpui_kit_is_restricted_even_in_dev_dependencies(self):
        result = self.check({
            "foil-dsp": '[dev-dependencies]\nkit = { package = "gpui-kit", path = "../gpui-kit" }',
        })
        self.assert_rejected(result, "dev dependency 'kit' depends on gpui-kit. Only foil-gpui")

    def test_unused_workspace_dependency_and_gpui_declarations(self):
        result = self.check(
            {"gpui": ""},
            shared="""
abandoned = "1"
platform = { package = "gpui", path = "crates/gpui" }
""",
        )
        self.assert_rejected(
            result,
            "unused [workspace.dependencies] entry 'abandoned'",
            "unused [workspace.dependencies] entry 'platform'",
            "[workspace.dependencies] 'platform' declares gpui directly",
        )

    def test_inherited_target_build_and_dev_dependencies_count_as_used(self):
        result = self.check(
            {
                "foil-audio": "[target.'cfg(windows)'.build-dependencies]\nhelper.workspace = true",
                "foil-gpui": "[dev-dependencies]\nkit.workspace = true",
                "helper": "",
            },
            shared="""
helper = { path = "crates/helper" }
kit = { package = "gpui-kit", path = "crates/gpui-kit", features = ["test-support"] }
""",
        )
        self.assert_allowed(result)

    def test_inherited_test_support_is_rejected_for_non_dev_dependency(self):
        result = self.check(
            {"foil-gpui": "[dependencies]\nkit.workspace = true"},
            shared='kit = { package = "gpui-kit", path = "crates/gpui-kit", features = ["test-support"] }\n',
        )
        self.assert_rejected(result, "normal dependency 'kit' enables test-support")

    def test_direct_alias_cannot_bypass_workspace_inheritance(self):
        result = self.check(
            {
                "foil-audio": '[dependencies]\nhelper.workspace = true',
                "foil-cli": '[dependencies]\nutility = { package = "helper", path = "../helper" }',
                "helper": "",
            },
            shared='helper = { path = "crates/helper" }\n',
        )
        self.assert_rejected(result, "dependency 'utility' must inherit 'helper'")

    def test_normal_dependency_must_inherit_even_if_dev_dependency_does(self):
        result = self.check(
            {
                "foil-audio": """
[dependencies]
helper = { path = "../helper" }
[dev-dependencies]
helper.workspace = true
""",
                "helper": "",
            },
            shared='helper = { path = "crates/helper" }\n',
        )
        self.assert_rejected(result, "[dependencies] dependency 'helper' must inherit 'helper'")
        self.assertNotIn("unused [workspace.dependencies]", result.stderr)

    def test_dependency_used_by_two_members_must_be_shared(self):
        result = self.check({
            "foil-dsp": '[dev-dependencies]\nsupport = { package = "helper", path = "../helper" }',
            "foil-cli": '[dependencies]\nhelper = { path = "../helper" }',
            "helper": "",
        })
        self.assert_rejected(
            result,
            "[dev-dependencies] dependency 'support' must inherit 'helper'",
            "[dependencies] dependency 'helper' must inherit 'helper'",
        )


if __name__ == "__main__":
    unittest.main()
