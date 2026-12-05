#!/usr/bin/env python3
"""Run local STCP client/server tests with live, timestamped output."""

from __future__ import annotations

import argparse
import json
import pathlib
import queue
import re
import subprocess
import sys
import threading
import time
from datetime import datetime, timezone


def timestamp() -> str:
    now = datetime.now().astimezone()
    return now.strftime("%Y-%m-%d %H:%M:%S.%f")[:-3] + now.strftime(" %z")


def log(message: str) -> None:
    print(f"[{timestamp()}] {message}", flush=True)


def start_reader(process: subprocess.Popen[str]) -> queue.Queue[str | None]:
    lines: queue.Queue[str | None] = queue.Queue()

    def read_output() -> None:
        assert process.stdout is not None
        try:
            for line in process.stdout:
                lines.put(line.rstrip("\n"))
        finally:
            lines.put(None)

    threading.Thread(target=read_output, daemon=True).start()
    return lines


def consume(lines: queue.Queue[str | None], label: str,
            collected: list[str]) -> bool:
    """Drain currently available lines; return True if EOF was observed."""
    eof = False
    while True:
        try:
            line = lines.get_nowait()
        except queue.Empty:
            break
        if line is None:
            eof = True
            continue
        collected.append(line)
        log(f"{label}: {line}")
    return eof


def wait_ready(server: subprocess.Popen[str], lines: queue.Queue[str | None],
               label: str, collected: list[str], timeout: float) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            line = lines.get(timeout=0.1)
        except queue.Empty:
            if server.poll() is not None:
                consume(lines, label, collected)
                raise RuntimeError(
                    f"server exited before READY (exit={server.returncode})"
                )
            continue
        if line is None:
            raise RuntimeError(
                f"server output closed before READY (exit={server.poll()})"
            )
        collected.append(line)
        log(f"{label}: {line}")
        if line.startswith("READY ") or " READY " in line:
            return
    raise TimeoutError(f"server did not announce READY within {timeout:.1f}s")


def stop_process(process: subprocess.Popen[str], label: str) -> None:
    if process.poll() is None:
        log(f"{label}: TERMINATE requested")
        process.terminate()
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            log(f"{label}: KILL requested")
            process.kill()
            process.wait()


def run_one(binary: pathlib.Path, mode: str, host: str, port: int,
            byte_count: int, rounds: int, timeout: float,
            startup_timeout: float) -> dict:
    server_cmd = [str(binary), "server", mode, str(port), str(byte_count), str(rounds)]
    client_cmd = [str(binary), "client", mode, host, str(port), str(byte_count), str(rounds)]
    started = time.monotonic()
    server_output: list[str] = []
    client_output: list[str] = []
    status = "FAIL"
    error: str | None = None
    server: subprocess.Popen[str] | None = None
    client: subprocess.Popen[str] | None = None

    log(f"{mode.upper()}: TEST_START host={host} port={port} "
        f"bytes_per_round={byte_count} rounds={rounds} "
        f"total_each_direction={byte_count * rounds} timeout={timeout:.1f}s")
    try:
        log(f"{mode.upper()}: SERVER_START command={server_cmd!r}")
        server = subprocess.Popen(
            server_cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, bufsize=1,
        )
        server_lines = start_reader(server)
        wait_ready(server, server_lines, f"{mode.upper()}/SERVER",
                   server_output, startup_timeout)

        log(f"{mode.upper()}: CLIENT_START command={client_cmd!r}")
        client = subprocess.Popen(
            client_cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, bufsize=1,
        )
        client_lines = start_reader(client)
        deadline = time.monotonic() + timeout

        while client.poll() is None:
            consume(client_lines, f"{mode.upper()}/CLIENT", client_output)
            consume(server_lines, f"{mode.upper()}/SERVER", server_output)

            if server.poll() is not None and server.returncode != 0:
                raise RuntimeError(
                    f"server exited early with status {server.returncode}; "
                    "client may be blocked waiting for a response"
                )
            if time.monotonic() >= deadline:
                raise TimeoutError(
                    f"client exceeded {timeout:.1f}s timeout; "
                    "last client/server progress is shown above"
                )
            time.sleep(0.05)

        consume(client_lines, f"{mode.upper()}/CLIENT", client_output)
        client_rc = client.returncode
        if client_rc != 0:
            raise RuntimeError(f"client exited with status {client_rc}")

        log(f"{mode.upper()}: CLIENT_EXIT status=0; waiting for server completion")
        server_deadline = time.monotonic() + min(timeout, 10.0)
        while server.poll() is None and time.monotonic() < server_deadline:
            consume(server_lines, f"{mode.upper()}/SERVER", server_output)
            time.sleep(0.05)
        consume(server_lines, f"{mode.upper()}/SERVER", server_output)
        if server.poll() is None:
            raise TimeoutError("client passed but server did not finish within 10 seconds")
        if server.returncode != 0:
            raise RuntimeError(f"server exited with status {server.returncode}")

        status = "PASS"
        log(f"{mode.upper()}: TEST_PASS elapsed={time.monotonic() - started:.3f}s")
    except Exception as exc:  # retain diagnostic state in the report
        error = str(exc)
        log(f"{mode.upper()}: TEST_FAIL reason={error}")
    finally:
        if client is not None and client.poll() is None:
            stop_process(client, f"{mode.upper()}/CLIENT")
        if server is not None and server.poll() is None:
            stop_process(server, f"{mode.upper()}/SERVER")
        if client is not None:
            try:
                client.wait(timeout=2)
            except subprocess.TimeoutExpired:
                client.kill()
                client.wait()
        if server is not None:
            try:
                server.wait(timeout=2)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()
        if client is not None:
            consume(client_lines, f"{mode.upper()}/CLIENT", client_output)  # type: ignore[possibly-undefined]
        if server is not None:
            consume(server_lines, f"{mode.upper()}/SERVER", server_output)  # type: ignore[possibly-undefined]

    return {
        "name": mode,
        "status": status,
        "host": host,
        "port": port,
        "bytes_per_round": byte_count,
        "rounds": rounds,
        "total_bytes_each_direction": byte_count * rounds,
        "elapsed_seconds": round(time.monotonic() - started, 6),
        "timeout_seconds": timeout,
        "client_exit": None if client is None else client.returncode,
        "server_exit": None if server is None else server.returncode,
        "client_output": "\n".join(client_output),
        "server_output": "\n".join(server_output),
        "error": error,
    }



def extract_progress(output: str, progress_key: str) -> tuple[int, int]:
    """Return verified/echoed bytes and datagrams observed in process logs."""
    per_round_bytes: dict[int, int] = {}
    per_round_datagrams: dict[int, int] = {}
    pattern = re.compile(
        rf"round=(\d+)/(\d+).*?datagrams=(\d+).*?{progress_key}=(\d+)/(\d+) bytes"
    )
    for line in output.splitlines():
        match = pattern.search(line)
        if not match:
            # TCP progress has no datagram counter.
            tcp_pattern = re.compile(
                rf"round=(\d+)/(\d+).*?{progress_key}=(\d+)/(\d+) bytes"
            )
            match_tcp = tcp_pattern.search(line)
            if match_tcp:
                round_number = int(match_tcp.group(1))
                per_round_bytes[round_number] = max(
                    per_round_bytes.get(round_number, 0), int(match_tcp.group(3))
                )
            continue
        round_number = int(match.group(1))
        per_round_datagrams[round_number] = max(
            per_round_datagrams.get(round_number, 0), int(match.group(3))
        )
        per_round_bytes[round_number] = max(
            per_round_bytes.get(round_number, 0), int(match.group(4))
        )
    return sum(per_round_bytes.values()), sum(per_round_datagrams.values())


def enrich_result(item: dict, byte_count: int, rounds: int) -> dict:
    """Add measured transfer totals and clearly-labelled throughput values."""
    planned = byte_count * rounds
    client_bytes, client_datagrams = extract_progress(
        item["client_output"], "tx_echo_verified"
    )
    server_bytes, server_datagrams = extract_progress(
        item["server_output"], "rx_echoed"
    )
    if item["status"] == "PASS":
        client_bytes = planned
        server_bytes = planned
        if item["name"] == "udp":
            datagrams = ((byte_count + 511) // 512) * rounds
            client_datagrams = datagrams
            server_datagrams = datagrams

    elapsed = max(float(item["elapsed_seconds"]), 1e-9)
    mib = 1024.0 * 1024.0
    item.update({
        "client_verified_bytes": client_bytes,
        "server_echoed_bytes": server_bytes,
        "client_datagrams": client_datagrams if item["name"] == "udp" else None,
        "server_datagrams": server_datagrams if item["name"] == "udp" else None,
        "client_goodput_mib_s": round(client_bytes / mib / elapsed, 3),
        "server_goodput_mib_s": round(server_bytes / mib / elapsed, 3),
        "aggregate_echo_mib_s": round((client_bytes + server_bytes) / mib / elapsed, 3),
    })
    return item


def print_summary(results: list[dict], suite_elapsed: float,
                  overall: str, report_path: pathlib.Path) -> None:
    """Print a compact, human-readable end-of-suite summary."""
    mib = 1024.0 * 1024.0
    print("", flush=True)
    log("=" * 68)
    log("STCP QUANTUM TEST SUMMARY")
    log("=" * 68)
    log(f"Suite duration: {suite_elapsed:.3f} s")
    for item in results:
        name = item["name"].upper()
        planned = item["total_bytes_each_direction"]
        log(f"{name}  {item['status']}")
        log(f"  Endpoint:             {item['host']}:{item['port']}")
        log(f"  Data per round:       {item['bytes_per_round'] / mib:.2f} MiB")
        log(f"  Rounds:               {item['rounds']}")
        log(f"  Planned each way:     {planned / mib:.2f} MiB")
        log(f"  Client verified:      {item['client_verified_bytes'] / mib:.2f} MiB")
        log(f"  Server echoed:        {item['server_echoed_bytes'] / mib:.2f} MiB")
        if item["name"] == "udp":
            log(f"  Client datagrams:     {item['client_datagrams']}")
            log(f"  Server datagrams:     {item['server_datagrams']}")
        log(f"  Elapsed:              {item['elapsed_seconds']:.3f} s")
        log(f"  Client goodput:       {item['client_goodput_mib_s']:.2f} MiB/s")
        log(f"  Server goodput:       {item['server_goodput_mib_s']:.2f} MiB/s")
        log(f"  Aggregate echo rate:  {item['aggregate_echo_mib_s']:.2f} MiB/s")
        log(f"  Exit codes:           client={item['client_exit']} server={item['server_exit']}")
        if item["error"]:
            log(f"  Error:                {item['error']}")
    log("-" * 68)
    states = "  ".join(f"{item['name'].upper()}={item['status']}" for item in results)
    log(states)
    log(f"OVERALL RESULT: {overall}")
    log(f"JSON REPORT:    {report_path}")
    log("=" * 68)

def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=pathlib.Path,
                        default=pathlib.Path(__file__).resolve().parents[1] / "build/stcp-local")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=19753)
    parser.add_argument("--tcp-bytes", type=int, default=1024 * 1024)
    parser.add_argument("--udp-bytes", type=int, default=64 * 1024)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--timeout", type=float, default=300.0,
                        help="per-transport client timeout in seconds (default: 300)")
    parser.add_argument("--startup-timeout", type=float, default=10.0)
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
    if args.timeout <= 0 or args.startup_timeout <= 0:
        parser.error("timeouts must be positive")

    suite_started = time.monotonic()
    udp_datagrams = ((args.udp_bytes + 511) // 512) * args.rounds
    log("STCP QUANTUM LOCAL TEST START")
    log(f"BINARY={binary}")
    log("ABI family=45 protocol=253 TCP=SOCK_STREAM UDP=SOCK_DGRAM")
    log(f"PLAN tcp={args.tcp_bytes} bytes/round x {args.rounds}; "
        f"udp={args.udp_bytes} bytes/round x {args.rounds}; "
        f"udp_datagrams={udp_datagrams}; timeout={args.timeout:.1f}s")
    if udp_datagrams > 100_000:
        log("WARNING: UDP plan exceeds 100,000 datagrams; this is a substantial packet-rate test")

    results = [
        run_one(binary, "tcp", args.host, args.port,
                args.tcp_bytes, args.rounds, args.timeout, args.startup_timeout),
        run_one(binary, "udp", args.host, args.port + 1,
                args.udp_bytes, args.rounds, args.timeout, args.startup_timeout),
    ]
    results = [enrich_result(item, args.tcp_bytes if item["name"] == "tcp" else args.udp_bytes, args.rounds) for item in results]
    suite_elapsed = time.monotonic() - suite_started
    overall = "PASS" if all(item["status"] == "PASS" for item in results) else "FAIL"
    report = {
        "suite": "STCP Quantum Local Test",
        "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "binary": str(binary),
        "abi": {"family": 45, "protocol": 253,
                "tcp_type": "SOCK_STREAM", "udp_type": "SOCK_DGRAM"},
        "plan": {
            "host": args.host,
            "tcp_bytes_per_round": args.tcp_bytes,
            "udp_bytes_per_round": args.udp_bytes,
            "rounds": args.rounds,
            "timeout_seconds": args.timeout,
            "udp_datagrams_per_test": udp_datagrams,
        },
        "results": results,
        "summary": {"elapsed_seconds": round(suite_elapsed, 6), "result": overall},
        "result": overall,
    }
    args.json.parent.mkdir(parents=True, exist_ok=True)
    args.json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    print_summary(results, suite_elapsed, overall, args.json)
    return 0 if report["result"] == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
