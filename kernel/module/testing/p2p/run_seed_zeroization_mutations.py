#!/usr/bin/env python3
"""Verify Noise identity seed zeroization by negative mutation."""

import argparse
import hashlib
import os
import re
import shutil
import subprocess
import tempfile
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--profile",
        choices=("debug", "release"),
        required=True,
    )
    args = parser.parse_args()

    root = Path(__file__).resolve().parents[2]
    source = root / "rust/src/p2p/noise.rs"

    original = source.read_bytes()
    digest = hashlib.sha256(original).hexdigest()

    env = os.environ.copy()
    env["CARGO_NET_OFFLINE"] = "true"

    for key in (
        "H2A_FFI_OOM_AT",
        "H2A_CONSTRUCTOR_OOM_AT",
        "H2A_HANDSHAKE_INVENTORY",
        "H2A_HANDSHAKE_OOM_AT",
    ):
        env.pop(key, None)

    def run(base, stage, negative=False):
        cmd = [
            "python3",
            str(base / "testing/p2p/run.py"),
            "--test-filter",
            "h2a_seed_",
        ]

        if args.profile == "release":
            cmd.append("--release")

        result = subprocess.run(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            env=env,
            timeout=480,
        )

        print(result.stdout, flush=True)

        if negative:
            assert result.returncode != 0

            assert re.search(
                r"0 passed; 6 failed",
                result.stdout,
            ), "Unexpected mutation failure count"

            assert result.stdout.count(
                "seed was not zeroized"
            ) >= 6, "Unexpected mutation failure reason"

        else:
            assert result.returncode == 0

            assert re.search(
                r"6 passed; 0 failed",
                result.stdout,
            ), "Unexpected baseline test count"

        print(
            f"[PASS] {args.profile.upper()}-{stage}",
            flush=True,
        )

    try:
        with tempfile.TemporaryDirectory(
            prefix="stcp-seed-mutation-"
        ) as tmp:
            base = Path(tmp) / "kernel/module"

            shutil.copytree(
                root / "rust",
                base / "rust",
                ignore=shutil.ignore_patterns(
                    "target", ".git", "*.bak"
                ),
            )

            shutil.copytree(
                root / "testing/p2p",
                base / "testing/p2p",
                ignore=shutil.ignore_patterns(
                    "target", "__pycache__", ".git"
                ),
            )

            mutant = base / "rust/src/p2p/noise.rs"

            assert mutant.read_bytes() == original

            run(base, "BASELINE")

            text = original.decode()

            start = text.index(
                "impl Drop for Secret32 {"
            )

            end = text.index("\n}\n", start) + 3
            block = text[start:end]

            assert block.count(
                "        self.clear();"
            ) == 1

            block = block.replace(
                "        self.clear();",
                "        // H2A negative mutation",
            )

            mutant.write_text(
                text[:start] + block + text[end:]
            )

            run(base, "MUTATION", negative=True)

            mutant.write_bytes(original)

            assert mutant.read_bytes() == original

            run(base, "RECOVERY")

    finally:
        assert source.read_bytes() == original, (
            "Production source changed"
        )

        print("[OK] Original production SHA256 unchanged")
        print("SHA256=" + digest)

    print("[PASS] F07 SEED MUTATIONS COMPLETE")


if __name__ == "__main__":
    main()
