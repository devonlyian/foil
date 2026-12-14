import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
REQUIRED = ("foil-dsp", "foil-audio", "foil-gpui", "foil-ai")
SHARED_KIT = """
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
    def check(self, extra=None, *, missing=(), without_lints=()):
        extra = extra or {}
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "script").mkdir()
            for path in ("script/check_workspace.py", "rust-toolchain.toml"):
                shutil.copyfile(ROOT / path, root / path)
            (root / "Cargo.toml").write_text(
                '[workspace]\nresolver = "3"\nmembers = ["crates/*"]\n'
                '[workspace.lints.clippy]\ntodo = "deny"\n',
                encoding="utf-8",
            )
            for name in (*REQUIRED, "foil-registry", "gpui-kit"):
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

    def test_audio_can_use_dsp(self):
        result = self.check({"foil-audio": '[dependencies]\nfoil-dsp = { path = "../foil-dsp" }'})
        self.assert_allowed(result)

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
            "foil-gpui": SHARED_KIT,
            "foil-dsp": '[dev-dependencies]\nfoil-ai = { path = "../foil-ai" }',
        })
        self.assert_allowed(result)

    def test_default_forwarding_on_shared_dependency(self):
        result = self.check({
            "foil-gpui": SHARED_KIT + '[features]\ndefault = ["gpui-kit/test-support"]',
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

    def test_direct_forbidden_dependency(self):
        result = self.check({"foil-audio": '[dependencies]\nfoil-ai = { path = "../foil-ai" }'})
        self.assert_rejected(result, "foil-audio -> foil-ai")

    def test_transitive_forbidden_dependency_through_alias(self):
        result = self.check({
            "foil-dsp": '[dependencies]\nbridge = { package = "foil-registry", path = "../foil-registry" }',
            "foil-registry": '[dependencies]\nfoil-gpui = { path = "../foil-gpui" }',
        })
        self.assert_rejected(result, "foil-dsp -> foil-registry -> foil-gpui")

    def test_missing_required_member(self):
        for name in REQUIRED:
            with self.subTest(name=name):
                result = self.check(missing=(name,))
                self.assert_rejected(result, f"Missing workspace member {name!r}")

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

    def test_target_specific_build_dependencies(self):
        result = self.check({"foil-audio": """
[target.'cfg(windows)'.build-dependencies]
foil-ai = { path = "../foil-ai" }
gpui-kit = { path = "../gpui-kit", features = ["test-support"] }
"""})
        self.assert_rejected(
            result,
            "foil-audio -> foil-ai",
            "build dependency 'gpui-kit' for cfg(windows) enables test-support",
        )


if __name__ == "__main__":
    unittest.main()
