#!/usr/bin/env python3
"""Run native Clippy, including non-suppressible checks with bounded legacy exceptions."""
import json
from pathlib import Path
import subprocess
import sys


# Per-file ceilings, not blanket exemptions. Ratchet down as sites disappear.
LIMITS = {
    "clippy::dbg_macro": {},
    "clippy::todo": {},
    "clippy::unimplemented": {},
    "clippy::unwrap_in_result": {
        "crates/foil-ai/src/credentials/tests.rs": 4,
        "crates/foil-ai/src/provider/codex/tests.rs": 3,
        "crates/foil-ai/src/provider/tests.rs": 3,
        "crates/foil-audio/src/engine/threaded_tests.rs": 5,
        "crates/foil-audio/src/piano.rs": 2,
        "crates/foil-gpui/src/connections/tests.rs": 3,
        "crates/foil-gpui/src/tests/audio/editing/automation.rs": 1,
        "crates/foil-gpui/tests/au_host.rs": 1,
        "crates/foil-gpui/tests/clap_host.rs": 1,
        "crates/foil-project/src/session/editing/fades.rs": 1,
        "crates/foil-project/src/session/storage.rs": 1,
        "crates/foil-project/src/session/storage/fx.rs": 2,
    },
    # The isolated AU host test polls a child process, not the GPUI test dispatcher.
    "clippy::disallowed_methods": {
        "crates/foil-gpui/tests/au_host.rs": 1,
        "crates/foil-gpui/tests/clap_host.rs": 1,
    },
    "unsafe_code": {
        "crates/foil-audio/src/plugin/process.rs": 2,
        # Loading another program's code has no safe form.
        "crates/foil-audio/src/plugin/clap/unit.rs": 1,
        # Handing a window to a plug-in crosses the same boundary.
        "crates/foil-audio/src/plugin/clap/view.rs": 1,
        "crates/foil-gpui/tests/clap_fixture/lib.rs": 1,
        # VST3 has only raw COM interfaces: calling a plug-in, the objects it calls back and
        # loading its file. All of it stays in these files.
        "crates/foil-audio/src/plugin/vst3/com.rs": 39,
        "crates/foil-audio/src/plugin/vst3/module.rs": 5,
        "crates/foil-audio/src/plugin/vst3/objects.rs": 76,
        "crates/foil-audio/src/plugin/vst3/view.rs": 10,
        "crates/foil-gpui/tests/vst3_fixture/lib.rs": 111,
        "crates/foil-audio/src/device.rs": 6,
        "crates/foil-audio/src/recording/permission.rs": 3,
        "crates/foil-audio/src/callback_allocator.rs": 9,
    },
    "clippy::allow_attributes": {"crates/foil-ai/src/provider/codex/tests.rs": 1},
    "clippy::allow_attributes_without_reason": {"crates/foil-ai/src/provider/codex/tests.rs": 1},
    "clippy::let_underscore_must_use": {
        "crates/foil-audio/src/engine.rs": 2,
        "crates/foil-audio/src/plugin/host/window.rs": 1,
        "crates/foil-audio/src/routing/editor.rs": 3,
        "crates/foil-audio/src/routing/realtime.rs": 1,
        "crates/foil-gpui/src/clip_edit/menu/audio.rs": 1,
        "crates/foil-gpui/src/messages/timeline.rs": 1,
        "crates/foil-gpui/src/timeline/automation/surface.rs": 2,
    },
}


def main():
    command = ["cargo", "clippy", "--locked", "--workspace", "--all-targets",
               "--message-format=json", "--", "-D", "warnings"]
    # --force-warn survives source-level allow/expect. Count each span once across targets.
    for lint in LIMITS:
        command.extend(["--force-warn", lint])
    sites = {}
    failed = False
    with subprocess.Popen(command, stdout=subprocess.PIPE) as process:
        for line in process.stdout:
            event = json.loads(line)
            if event["reason"] != "compiler-message":
                continue
            message = event["message"]
            lint = (message["code"] or {}).get("code")
            if message["level"] == "warning" and lint in LIMITS:
                span = next(s for s in message["spans"] if s["is_primary"])
                path = Path(span["file_name"]).as_posix()
                offsets = sites.setdefault((lint, path), set())
                offsets.add(span["byte_start"])
                if len(offsets) <= LIMITS[lint].get(path, 0):
                    continue
                failed = True
            print(message["rendered"], file=sys.stderr, end="")
        status = process.wait()
    for (lint, path), spans in sorted(sites.items()):
        print(f"{lint} {path}: {len(spans)}/{LIMITS[lint].get(path, 0)}")
    if failed:
        print("New Rust exception: resolve the diagnostic instead of raising its file limit.",
              file=sys.stderr)
    return status or int(failed)


if __name__ == "__main__":
    sys.exit(main())
