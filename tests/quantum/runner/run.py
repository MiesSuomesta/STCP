#!/usr/bin/env python3
"""Run local STCP TCP and UDP client/server echo tests."""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import subprocess
import sys
import time
from datetime import datetime, timezone


def wait_ready(server: subprocess.Popen[str], timeout: float) -> str:
    deadline = time.monotonic() + timeout
    lines: list[str] = []
    while time.monotonic() < deadline:
        if server.poll() is not None:
            output = server.stdout.read() if server.stdout else ""
            raise RuntimeError(f"server exited before READY ({server.returncode}): {output}")
        assert server.stdout is not None
        line = server.stdout.readline()
        if line:
            lines.append(line.rstrip())
            if line.startswith("READY "):
                return "\n".join(lines)
        else:
            time.sleep(0.02)
    raise TimeoutError("server did not announce READY before timeout")


def run_one(binary: pathlib.Path, mode: str, host: str, port: int,
            byte_count: int, rounds: int, timeout: float) -> dict:
    server_cmd = [str(binary), "server", mode, str(port), str(byte_count), str(rounds)]
    client_cmd = [str(binary), "client", mode, host, str(port), str(byte_count), str(rounds)]
    server = subprocess.Popen(server_cmd, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, bufsize=1)
    started = time.monotonic()
    server_output = ""
    client_output = ""
    status = "FAIL"
    error = None

    try:
        ready_output = wait_ready(server, timeout)
        client = subprocess.run(client_cmd, capture_output=True, text=True,
                                timeout=timeout, check=False)
        client_output = (client.stdout + client.stderr).strip()
        if client.returncode != 0:
            raise RuntimeError(f"client exit={client.returncode}: {client_output}")
        try:
            server_output, _ = server.communicate(timeout=timeout)
        except subprocess.TimeoutExpired as exc:
            server.kill()
            server_output, _ = server.communicate()
            raise TimeoutError(f"server timed out: {server_output}") from exc
        if server.returncode != 0:
            raise RuntimeError(f"server exit={server.returncode}: {server_output}")
        status = "PASS"
        server_output = ready_output + "\n" + server_output
    except Exception as exc:  # noqa: BLE001 - retain per-test failure in report
        error = str(exc)
        if server.poll() is None:
            server.kill()
        tail, _ = server.communicate()
        server_output = (server_output + "\n" + tail).strip()

    return {
        "name": mode,
        "status": status,
        "host": host,
        "port": port,
        "bytes_per_round": byte_count,
        "rounds": rounds,
        "total_bytes_each_direction": byte_count * rounds,
        "elapsed_seconds": round(time.monotonic() - started, 6),
        "client_output": client_output,
        "server_output": server_output,
        "error": error,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=pathlib.Path,
                        default=pathlib.Path(__file__).resolve().parents[1] / "build/stcp-local")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=19753)
    parser.add_argument("--tcp-bytes", type=int, default=1024 * 1024)
    parser.add_argument("--udp-bytes", type=int, default=64 * 1024)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--timeout", type=float, default=45.0)
    parser.add_argument("--json", type=pathlib.Path,
                        default=pathlib.Path("stcp-local-report.json"))
    args = parser.parse_args()

    binary = args.binary.resolve()
    if not binary.is_file():
        print(f"[FAIL] binary not found: {binary}; run make first", file=sys.stderr)
        return 2
    if args.port < 1024 or args.port > 65534:
        parser.error("--port must be between 1024 and 65534 (UDP uses port+1)")
    if args.tcp_bytes <= 0 or args.udp_bytes <= 0 or args.rounds <= 0:
        parser.error("byte counts and rounds must be positive")

    results = [
        run_one(binary, "tcp", args.host, args.port,
                args.tcp_bytes, args.rounds, args.timeout),
        run_one(binary, "udp", args.host, args.port + 1,
                args.udp_bytes, args.rounds, args.timeout),
    ]
    report = {
        "suite": "STCP Quantum Local Test",
        "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "binary": str(binary),
        "abi": {"family": 45, "protocol": 253,
                "tcp_type": "SOCK_STREAM", "udp_type": "SOCK_DGRAM"},
        "results": results,
        "result": "PASS" if all(item["status"] == "PASS" for item in results) else "FAIL",
    }
    args.json.parent.mkdir(parents=True, exist_ok=True)
    args.json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    print("\nSTCP QUANTUM LOCAL TEST")
    print("=======================")
    for item in results:
        print(f"{item['name'].upper():<8} {item['status']:<4} "
              f"bytes/round={item['bytes_per_round']} rounds={item['rounds']} "
              f"elapsed={item['elapsed_seconds']:.3f}s")
        if item["error"]:
            print(f"  ERROR: {item['error']}")
    print(f"\nRESULT: {report['result']}")
    print(f"JSON:   {args.json}")
    return 0 if report["result"] == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
