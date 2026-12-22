#!/usr/bin/env python3
"""Verify that AEAD zeroization regressions detect missing wipes."""

import argparse
import hashlib
import re
import shutil
import subprocess
import sys
import tempfile

from pathlib import Path


HERE = Path(__file__).resolve().parent
MODULE = HERE.parents[1]

NOISE = Path("rust/src/p2p/noise.rs")
WIPE = "wipe_secret(out.as_mut_slice());"

ENC = "h2a_noise_aead_encrypt_nonce_failure"
DEC = "h2a_noise_aead_decrypt_nonce_failure"

ENC_FAILURES = {
    ENC,
    "h2a_noise_aead_responder_message2_encrypt_failure",
    "h2a_noise_aead_initiator_message3_encrypt_failure",
}

DEC_FAILURES = {
    DEC,
    "h2a_noise_aead_initiator_message2_decrypt_failure",
    "h2a_noise_aead_responder_message3_decrypt_failure",
}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def mutate(original, encrypt, decrypt):
    start = original.index("impl CipherState {")
    end = original.index("impl Drop for CipherState", start)

    block = original[start:end]

    require(
        block.count(WIPE) == 2,
        "Expected exactly two AEAD output wipes"
    )

    for name, enabled in (
        ("encrypt_with_ad", encrypt),
        ("decrypt_with_ad", decrypt),
    ):
        if not enabled:
            continue

        pattern = (
            r"(?m)^[ \t]*fn "
            + name
            + r"\("
        )

        match = re.search(pattern, block)

        require(
            match is not None,
            f"Missing function: {name}"
        )

        pos = block.index(WIPE, match.start())

        block = (
            block[:pos]
            + "/* H2A negative mutation: wipe removed */"
            + block[pos + len(WIPE):]
        )

    require(
        block.count(WIPE) == 2 - int(encrypt) - int(decrypt),
        "Unexpected mutation count"
    )

    return original[:start] + block + original[end:]


EXPECTED_TEST_COUNT = 65


def run_case(copy, label, release, expected_failures):
    command = [
        sys.executable,
        str(copy / "testing/p2p/run.py"),
    ]

    if release:
        command.append("--release")

    result = subprocess.run(
        command,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        timeout=480,
    )

    output = result.stdout
    print(output, flush=True)

    require(
        f"running {EXPECTED_TEST_COUNT} tests" in output,
        f"{label}: tests did not execute"
    )

    failed = set(re.findall(
        r"(?m)^test (\S+) \.\.\. FAILED\s*$",
        output
    ))

    failed = {name.split("::")[-1] for name in failed}

    if not expected_failures:
        require(
            result.returncode == 0,
            f"{label}: baseline/recovery failed"
        )

        require(
            f"{EXPECTED_TEST_COUNT} passed; 0 failed" in output,
            f"{label}: incomplete test run"
        )

        require(not failed, f"{label}: unexpected failures")

    else:
        require(
            result.returncode != 0,
            f"{label}: mutation escaped detection"
        )

        require(
            expected_failures == failed,
            f"{label}: failure set mismatch; "
            f"missing={expected_failures - failed}; "
            f"unexpected={failed - expected_failures}"
        )

        # A compiler error or unrelated assertion failure
        # must not count as successful mutation detection.
        for name in expected_failures:
            pattern = (
                r"(?ms)^---- [^\n]*"
                + re.escape(name)
                + r" stdout ----\n"
                + r"(.*?)(?=^---- |^failures:\s*$|\Z)"
            )

            match = re.search(pattern, output)

            require(
                match is not None,
                f"{label}: missing failure detail for {name}"
            )

            detail = match.group(1)

            require(
                "left: 1" in detail
                and "right: 0" in detail,
                f"{label}: unexpected assertion for {name}"
            )

        expected_summary = (
            f"{EXPECTED_TEST_COUNT - len(expected_failures)} passed; "
            f"{len(expected_failures)} failed"
        )

        require(
            expected_summary in output,
            f"{label}: unexpected test result counts"
        )

        require(
            "test result: FAILED" in output,
            f"{label}: not a Rust test failure"
        )

    print(f"[PASS] {label}", flush=True)


def main():
    parser = argparse.ArgumentParser()

    parser.add_argument(
        "--profile",
        choices=("debug", "release"),
    )

    parser.add_argument(
        "--case",
        choices=(
            "BASELINE",
            "M01-ENCRYPT",
            "M02-DECRYPT",
            "M03-BOTH",
            "RECOVERY",
        ),
    )

    args = parser.parse_args()

    original_path = MODULE / NOISE
    original = original_path.read_text()
    original_hash = digest(original_path)

    # Check that the dirty-buffer assertion is still present.
    require(
        "assert_eq!(stcp_test_aead_wipe_dirty(), 0);"
        in original,
        "Missing dirty-buffer assertion"
    )

    cases = [
        ("BASELINE", False, False, set()),
        ("M01-ENCRYPT", True, False, ENC_FAILURES),
        ("M02-DECRYPT", False, True, DEC_FAILURES),
        ("M03-BOTH", True, True, ENC_FAILURES | DEC_FAILURES),
        ("RECOVERY", False, False, set()),
    ]

    if args.case is not None:
        cases = [
            case for case in cases
            if case[0] == args.case
        ]

    profiles = (False, True)

    if args.profile is not None:
        profiles = (args.profile == "release",)

    try:
        with tempfile.TemporaryDirectory(
            prefix="stcp-aead-mutations-"
        ) as tmp:
            copy = Path(tmp) / "module"

            # Preserve the directory structure expected
            # by the existing host runner.
            shutil.copytree(
                MODULE / "rust/src",
                copy / "rust/src"
            )

            shutil.copytree(
                MODULE / "rust/vendor",
                copy / "rust/vendor",
            )
            shutil.copy2(
                MODULE / "rust/Cargo.lock",
                copy / "rust/Cargo.lock"
            )

            shutil.copytree(
                HERE,
                copy / "testing/p2p",
                ignore=shutil.ignore_patterns(
                    "__pycache__", "target", ".git"
                )
            )

            copied_noise = copy / NOISE

            for release in profiles:
                profile = "RELEASE" if release else "DEBUG"

                for name, enc, dec, failures in cases:
                    print(
                        f"[RUN] {profile}-{name}",
                        flush=True,
                    )

                    copied_noise.write_text(
                        mutate(original, enc, dec)
                    )

                    run_case(
                        copy,
                        f"{profile}-{name}",
                        release,
                        failures,
                    )

                    require(
                        digest(original_path) == original_hash,
                        "Original production source changed"
                    )

    finally:
        require(
            digest(original_path) == original_hash,
            "Original production source changed"
        )

    print("[OK] Original production SHA256 unchanged")
    positive = sum(
        not failures
        for _, _, _, failures in cases
    ) * len(profiles)

    negative = sum(
        bool(failures)
        for _, _, _, failures in cases
    ) * len(profiles)

    print(f"[OK] {positive} positive test runs")
    print(f"[OK] {negative} negative mutation runs")
    print("[PASS] F07 AEAD MUTATIONS COMPLETE")


if __name__ == "__main__":
    main()
