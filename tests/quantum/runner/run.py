#!/usr/bin/env python3
"""Run local STCP client/server tests with live, timestamped output."""

from __future__ import annotations

import argparse
import math
import os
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


MEM_KEYS = ("MemTotal", "MemAvailable", "Slab", "SReclaimable", "SUnreclaim",
            "KernelStack", "PageTables", "SwapTotal", "SwapFree")


def read_kib(path, keys):
    values = {}
    for line in pathlib.Path(path).read_text().splitlines():
        key, sep, value = line.partition(":")
        if sep and key in keys:
            parts = value.split()
            if len(parts) == 2 and parts[1] == "kB":
                values[key] = int(parts[0])
    return values


class MemoryMonitor:
    def __init__(self, interval, processes):
        self.interval = interval
        self.processes = processes
        self.samples = []
        self.errors = []
        self.stop = threading.Event()
        self.started = time.monotonic()
        self.thread = threading.Thread(target=self.loop, daemon=True)

    def sample(self, phase):
        values = {}
        try:
            values.update(read_kib("/proc/meminfo", MEM_KEYS))
            for name, total, free in (("RAMUsed", "MemTotal", "MemAvailable"),
                                      ("SwapUsed", "SwapTotal", "SwapFree")):
                if total in values and free in values:
                    values[name] = values[total] - values[free]
        except (OSError, ValueError) as exc:
            self.errors.append(str(exc))
        for name, pid in self.processes().items():
            try:
                for key, value in read_kib(f"/proc/{pid}/status", ("VmRSS", "VmHWM")).items():
                    values[f"{name}.{key}"] = value
            except (FileNotFoundError, ProcessLookupError):
                pass  # process exited between discovery and sampling
            except (OSError, ValueError) as exc:
                self.errors.append(str(exc))
        self.samples.append({"timestamp_utc": datetime.now(timezone.utc).isoformat(),
                             "elapsed_seconds": round(time.monotonic()-self.started, 6),
                             "phase": phase, "values_kib": values})

    def loop(self):
        while not self.stop.wait(self.interval):
            self.sample("running")

    def start(self):
        self.sample("before")
        self.thread.start()

    def finish(self, settle=0):
        self.stop.set()
        self.thread.join()
        self.sample("after")
        if settle:
            time.sleep(settle)
        self.sample("settled")
        return self.summary()

    def summary(self):
        first = self.samples[0]["values_kib"]
        last = self.samples[-1]["values_kib"]
        after = next((s["values_kib"] for s in reversed(self.samples) if s["phase"] == "after"), {})
        metrics = {}
        for key in sorted({k for s in self.samples for k in s["values_kib"]}):
            observed = [s["values_kib"][key] for s in self.samples if key in s["values_kib"]]
            b, a, z = first.get(key), after.get(key), last.get(key)
            metrics[key] = {"before": b, "after": a, "settled": z,
                            "delta": z-b if z is not None and b is not None else None,
                            "min": min(observed), "peak": max(observed), "samples": len(observed)}
        return {"unit": "KiB", "interval_seconds": self.interval,
                "sample_count": len(self.samples), "errors": self.errors,
                "metrics": metrics, "samples": self.samples}


def print_memory(label, memory):
    log(f"{label} MEMORY SUMMARY (MiB; delta = settled - before)")
    log(f"  Samples: {memory['sample_count']}; read errors: {len(memory['errors'])}")
    log(f"  {'Metric':24} {'Before':>10} {'After':>10} {'Settled':>10} {'Delta':>10} {'Min':>10} {'Peak':>10}")
    def fmt(value, signed=False):
        return "n/a" if value is None else format(value/1024, "+.2f" if signed else ".2f")
    for key, row in memory["metrics"].items():
        cells = " ".join(f"{fmt(row[k], k == 'delta'):>10}" for k in ("before", "after", "settled", "delta", "min", "peak"))
        log(f"  {key:24} {cells}")


def run_one(binary: pathlib.Path, mode: str, host: str, port: int,
            byte_count: int, rounds: int, threads: int, timeout: float,
            startup_timeout: float, udp_gap_us: int = 0,
            memory_interval: float = 1.0, memory_settle: float = 5.0) -> dict:
    server_cmd = [str(binary), "server", mode, str(port), str(byte_count), str(rounds), str(threads)]
    client_cmd = [str(binary), "client", mode, host, str(port), str(byte_count), str(rounds), str(threads),
                  str(udp_gap_us if mode == "udp" else 0)]
    started = time.monotonic()
    server_output: list[str] = []
    client_output: list[str] = []
    status = "FAIL"
    error: str | None = None
    server: subprocess.Popen[str] | None = None
    client: subprocess.Popen[str] | None = None

    def processes():
        result = {"runner": os.getpid()}
        for name, proc in (("server", server), ("client", client)):
            if proc is not None and proc.returncode is None:
                result[name] = proc.pid
        return result

    monitor = MemoryMonitor(memory_interval, processes)
    monitor.start()
    log(f"{mode.upper()}: TEST_START host={host} port={port} "
        f"bytes_per_round={byte_count} rounds={rounds} "
        f"threads={threads} total_each_direction={byte_count * rounds * threads} "
        f"timeout={timeout:.1f}s")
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

    elapsed = time.monotonic() - started
    memory = monitor.finish(memory_settle)
    return {
        "name": mode,
        "memory": memory,
        "status": status,
        "host": host,
        "port": port,
        "bytes_per_round": byte_count,
        "rounds": rounds,
        "threads": threads,
        "udp_gap_us": udp_gap_us if mode == "udp" else 0,
        "total_bytes_each_direction": byte_count * rounds * threads,
        "elapsed_seconds": round(elapsed, 6),
        "timeout_seconds": timeout,
        "client_exit": None if client is None else client.returncode,
        "server_exit": None if server is None else server.returncode,
        "client_output": "\n".join(client_output),
        "server_output": "\n".join(server_output),
        "error": error,
    }



def extract_progress(output: str, progress_key: str) -> tuple[int, int]:
    """Sum the latest progress for every (worker, round) pair."""
    per_worker_round_bytes: dict[tuple[int, int], int] = {}
    per_worker_round_datagrams: dict[tuple[int, int], int] = {}
    pattern = re.compile(
        rf"worker=(\d+).*?round=(\d+)/(\d+).*?datagrams=(\d+).*?{progress_key}=(\d+)/(\d+) bytes"
    )
    tcp_pattern = re.compile(
        rf"worker=(\d+).*?round=(\d+)/(\d+).*?{progress_key}=(\d+)/(\d+) bytes"
    )
    for line in output.splitlines():
        match = pattern.search(line)
        if match:
            worker = int(match.group(1))
            round_number = int(match.group(2))
            key = (worker, round_number)
            per_worker_round_datagrams[key] = max(
                per_worker_round_datagrams.get(key, 0), int(match.group(4))
            )
            per_worker_round_bytes[key] = max(
                per_worker_round_bytes.get(key, 0), int(match.group(5))
            )
            continue
        match = tcp_pattern.search(line)
        if match:
            key = (int(match.group(1)), int(match.group(2)))
            per_worker_round_bytes[key] = max(
                per_worker_round_bytes.get(key, 0), int(match.group(4))
            )
    return sum(per_worker_round_bytes.values()), sum(per_worker_round_datagrams.values())


def extract_pacing_stats(output: str, requested_gap_us: int = 0) -> dict:
    """Collect per-worker UDP send-interval measurements from client logs."""
    pattern = re.compile(
        r"worker=(\d+).*?PACING_SUMMARY requested_gap_us=(\d+) "
        r"intervals=(\d+) min_us=([0-9.]+) avg_us=([0-9.]+) max_us=([0-9.]+)"
    )
    workers = []
    total_samples = 0
    weighted_sum = 0.0
    min_interval = None
    max_interval = None
    requested_gap = requested_gap_us
    for line in output.splitlines():
        match = pattern.search(line)
        if not match:
            continue
        worker_id, gap, samples, minimum, average, maximum = match.groups()
        samples_i = int(samples)
        min_f = float(minimum)
        avg_f = float(average)
        max_f = float(maximum)
        requested_gap = int(gap)
        workers.append({
            "worker_id": int(worker_id),
            "requested_gap_us": requested_gap,
            "interval_samples": samples_i,
            "min_interval_us": min_f,
            "avg_interval_us": avg_f,
            "max_interval_us": max_f,
        })
        if samples_i:
            total_samples += samples_i
            weighted_sum += avg_f * samples_i
            min_interval = min(min_interval, min_f) if min_interval is not None else min_f
            max_interval = max(max_interval, max_f) if max_interval is not None else max_f
    return {
        "requested_gap_us": requested_gap,
        "interval_samples": total_samples,
        "min_interval_us": min_interval,
        "avg_interval_us": weighted_sum / total_samples if total_samples else None,
        "max_interval_us": max_interval,
        "workers": workers,
    }


def enrich_result(item: dict, byte_count: int, rounds: int, threads: int) -> dict:
    """Add measured transfer totals and clearly-labelled throughput values."""
    planned = byte_count * rounds * threads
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
            datagrams = ((byte_count + 511) // 512) * rounds * threads
            client_datagrams = datagrams
            server_datagrams = datagrams

    elapsed = max(float(item["elapsed_seconds"]), 1e-9)
    mib = 1024.0 * 1024.0
    if item["name"] == "udp":
        item["udp_pacing"] = extract_pacing_stats(
            item["client_output"], item.get("udp_gap_us", 0)
        )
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
    if results:
        log(f"Concurrent sessions per transport: {results[0]['threads']}")
    for item in results:
        name = item["name"].upper()
        planned = item["total_bytes_each_direction"]
        log(f"{name}  {item['status']}")
        log(f"  Endpoint:             {item['host']}:{item['port']}")
        log(f"  Data per round:       {item['bytes_per_round'] / mib:.2f} MiB")
        log(f"  Rounds per worker:    {item['rounds']}")
        log(f"  Concurrent workers:  {item['threads']}")
        log(f"  Total sessions:       {item['threads']}")
        log(f"  Planned each way:     {planned / mib:.2f} MiB")
        log(f"  Client verified:      {item['client_verified_bytes'] / mib:.2f} MiB")
        log(f"  Server echoed:        {item['server_echoed_bytes'] / mib:.2f} MiB")
        if item["name"] == "udp":
            log(f"  Client datagrams:     {item['client_datagrams']}")
            log(f"  Server datagrams:     {item['server_datagrams']}")
            pacing = item.get("udp_pacing", {})
            log(f"  Requested UDP gap:    {pacing.get('requested_gap_us', item.get('udp_gap_us', 0))} us")
            if pacing.get("avg_interval_us") is not None:
                log(f"  Actual send interval: min={pacing['min_interval_us']:.3f} us "
                    f"avg={pacing['avg_interval_us']:.3f} us "
                    f"max={pacing['max_interval_us']:.3f} us")
        log(f"  Elapsed:              {item['elapsed_seconds']:.3f} s")
        log(f"  Client goodput:       {item['client_goodput_mib_s']:.2f} MiB/s")
        log(f"  Server goodput:       {item['server_goodput_mib_s']:.2f} MiB/s")
        log(f"  Aggregate echo rate:  {item['aggregate_echo_mib_s']:.2f} MiB/s")
        log(f"  Exit codes:           client={item['client_exit']} server={item['server_exit']}")
        print_memory(name, item["memory"])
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
    parser.add_argument("--threads", type=int, default=1,
                        help="number of simultaneous independent client/server sessions (1-128)")
    parser.add_argument("--udp-gap-us", type=int, default=0,
                        help="minimum target interval between UDP client sends per worker in microseconds (0 disables pacing; max 60000000)")
    parser.add_argument("--timeout", type=float, default=300.0,
                        help="per-transport client timeout in seconds (default: 300)")
    parser.add_argument("--startup-timeout", type=float, default=10.0)
    parser.add_argument("--json", type=pathlib.Path,
                        default=pathlib.Path("stcp-local-report.json"))
    parser.add_argument("--memory-interval", type=float, default=1.0)
    parser.add_argument("--memory-settle", type=float, default=5.0)
    parser.add_argument("--transport", choices=("all", "tcp", "udp"), default="all")
    args = parser.parse_args()
    if not math.isfinite(args.memory_interval) or args.memory_interval <= 0 or not math.isfinite(args.memory_settle) or args.memory_settle < 0:
        parser.error("memory interval must be positive and settle non-negative (finite)")

    binary = args.binary.resolve()
    if not binary.is_file():
        print(f"[FAIL] binary not found: {binary}; run make first", file=sys.stderr)
        return 2
    if args.port < 1024 or args.port > 65534:
        parser.error("--port must be between 1024 and 65534 (UDP uses port+1)")
    if args.tcp_bytes <= 0 or args.udp_bytes <= 0 or args.rounds <= 0:
        parser.error("byte counts and rounds must be positive")
    if args.threads < 1 or args.threads > 128:
        parser.error("--threads must be between 1 and 128")
    if args.timeout <= 0 or args.startup_timeout <= 0:
        parser.error("timeouts must be positive")
    if args.udp_gap_us < 0 or args.udp_gap_us > 60_000_000:
        parser.error("--udp-gap-us must be between 0 and 60000000")

    suite_started = time.monotonic()
    udp_datagrams = ((args.udp_bytes + 511) // 512) * args.rounds
    log("STCP QUANTUM LOCAL TEST START")
    log(f"BINARY={binary}")
    log("ABI family=45 protocol=253 TCP=SOCK_STREAM UDP=SOCK_DGRAM")
    log(f"PLAN tcp={args.tcp_bytes} bytes/round x {args.rounds}; "
        f"udp={args.udp_bytes} bytes/round x {args.rounds}; "
        f"threads={args.threads}; total_sessions_per_transport={args.threads}; "
        f"udp_datagrams={udp_datagrams * args.threads}; udp_gap_us={args.udp_gap_us}; "
        f"timeout={args.timeout:.1f}s")
    if udp_datagrams * args.threads > 100_000:
        log("WARNING: UDP plan exceeds 100,000 datagrams; this is a substantial packet-rate test")

    suite_memory = MemoryMonitor(args.memory_interval, lambda: {"runner": os.getpid()})
    suite_memory.start()
    results = []
    for mode in ("tcp", "udp"):
        if args.transport not in ("all", mode):
            continue
        results.append(run_one(binary, mode, args.host,
            args.port + (mode == "udp"),
            args.tcp_bytes if mode == "tcp" else args.udp_bytes,
            args.rounds, args.threads, args.timeout, args.startup_timeout,
            args.udp_gap_us if mode == "udp" else 0,
            args.memory_interval, args.memory_settle))
    suite_memory_report = suite_memory.finish()
    results = [enrich_result(item, args.tcp_bytes if item["name"] == "tcp" else args.udp_bytes, args.rounds, args.threads) for item in results]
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
            "threads": args.threads,
            "sessions_per_transport": args.threads,
            "timeout_seconds": args.timeout,
            "udp_datagrams_per_session": udp_datagrams,
            "udp_datagrams_per_test": udp_datagrams * args.threads,
            "udp_gap_us": args.udp_gap_us,
        },
        "results": results,
        "memory": suite_memory_report,
        "summary": {"elapsed_seconds": round(suite_elapsed, 6), "result": overall},
        "result": overall,
    }
    args.json.parent.mkdir(parents=True, exist_ok=True)
    tmp = args.json.with_name(args.json.name + ".tmp")
    with tmp.open("w", encoding="utf-8") as f:
        json.dump(report, f, indent=2)
        f.write("\n")
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, args.json)

    print_memory("SUITE", suite_memory_report)
    print_summary(results, suite_elapsed, overall, args.json)
    return 0 if report["result"] == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
