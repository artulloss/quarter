#!/usr/bin/env python3
"""Benchmark Quarter: idle cost, scripted-use latency, post-use memory.

Usage: python3 -I scripts/bench.py [--app PATH] [--runs N] [--rounds N]

For each run, against a fresh temporary data directory:
  1. idle   — launch, let it settle, then measure memory (phys_footprint, RSS)
              and CPU time consumed over an idle window; terminate.
  2. active — launch with QUARTER_AUTOPILOT, collect the app's [bench] probes,
              then measure memory/CPU while it holds idle after the session.

Writes raw logs to bench-results/raw/<stamp>/ and a summary to
bench-results/<stamp>.md (+ .json). Needs no special permissions.
"""

import argparse
import json
import os
import re
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SETTLE_S = 3.0
IDLE_WINDOW_S = 10.0
HOLD_S = 12


def footprint_bytes(pid: int) -> int | None:
    out = subprocess.run(["footprint", "-p", str(pid)], capture_output=True, text=True).stdout
    m = re.search(r"Footprint:\s*([\d.]+)\s*(B|KB|MB|GB)", out)
    if not m:
        return None
    scale = {"B": 1, "KB": 1 << 10, "MB": 1 << 20, "GB": 1 << 30}[m.group(2)]
    return int(float(m.group(1)) * scale)


def ps_sample(pid: int) -> tuple[int, float] | None:
    """(rss_bytes, cumulative_cpu_seconds) or None if the process is gone."""
    out = subprocess.run(["ps", "-o", "rss=,time=", "-p", str(pid)], capture_output=True, text=True).stdout.split()
    if len(out) != 2:
        return None
    rss_kb, cpu = out
    secs = 0.0
    for part in cpu.split(":"):
        secs = secs * 60 + float(part)
    return int(rss_kb) * 1024, secs


def measure(pid: int, window: float) -> dict:
    """Memory now, plus CPU used over `window` seconds of wall time."""
    before = ps_sample(pid)
    t0 = time.monotonic()
    time.sleep(window)
    after = ps_sample(pid)
    elapsed = time.monotonic() - t0
    if not before or not after:
        raise RuntimeError("process exited during measurement")
    return {
        "footprint_mb": (footprint_bytes(pid) or 0) / (1 << 20),
        "rss_mb": after[0] / (1 << 20),
        "cpu_pct": 100.0 * (after[1] - before[1]) / elapsed,
    }


def launch(app: Path, data_dir: Path, log: Path, extra_env: dict) -> subprocess.Popen:
    # Fresh data directories default to the local provider, which has no tasks.
    env = {
        **os.environ,
        "QUARTER_DATA_DIR": str(data_dir),
        "QUARTER_BENCH_LOG": "1",
        "QUARTER_PROVIDER": "mock",
        **extra_env,
    }
    return subprocess.Popen([str(app)], env=env, stdout=subprocess.DEVNULL, stderr=open(log, "w"))


def stop(proc: subprocess.Popen) -> None:
    if proc.poll() is None:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def wait_for_line(log: Path, pattern: str, proc: subprocess.Popen, timeout: float) -> str:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        for line in log.read_text().splitlines():
            if re.search(pattern, line):
                return line
        if proc.poll() is not None:
            raise RuntimeError(f"app exited ({proc.returncode}) before {pattern!r}; see {log}")
        time.sleep(0.1)
    raise RuntimeError(f"timed out waiting for {pattern!r}; see {log}")


def probes(log: Path) -> dict[str, list[float]]:
    found: dict[str, list[float]] = {}
    for line in log.read_text().splitlines():
        if line.startswith("[bench]"):
            for key, value in re.findall(r"(\w+)=([\d.]+)", line):
                found.setdefault(key, []).append(float(value))
    return found


def run_once(app: Path, rounds: int, raw: Path, n: int) -> dict:
    result: dict = {}
    with tempfile.TemporaryDirectory(prefix="quarter-bench-") as tmp:
        data = Path(tmp)

        log = raw / f"run{n}-idle.log"
        proc = launch(app, data / "idle", log, {})
        try:
            wait_for_line(log, r"startup_ready_ms", proc, 20)
            time.sleep(SETTLE_S)
            result["idle"] = measure(proc.pid, IDLE_WINDOW_S)
        finally:
            stop(proc)

        log = raw / f"run{n}-active.log"
        env = {"QUARTER_AUTOPILOT": str(rounds), "QUARTER_AUTOPILOT_HOLD": str(HOLD_S)}
        proc = launch(app, data / "active", log, env)
        try:
            wait_for_line(log, r"\[autopilot\] holding", proc, 30 + rounds * 5)
            time.sleep(1.0)
            result["after_use"] = measure(proc.pid, min(IDLE_WINDOW_S, HOLD_S - 2))
            proc.wait(HOLD_S + 10)
        finally:
            stop(proc)
        if proc.returncode != 0:
            raise RuntimeError(f"autopilot run exited {proc.returncode}; see {log}")
        result["probes"] = probes(log)
        result["startup_ready_ms"] = probes(raw / f"run{n}-idle.log").get("startup_ready_ms", [None])[0]
    return result


def pct(values: list[float], p: float) -> float:
    s = sorted(values)
    return s[min(len(s) - 1, max(0, round(p / 100 * (len(s) - 1))))]


def summarize(runs: list[dict], meta: dict) -> tuple[dict, str]:
    summary: dict = {"meta": meta, "latency": {}, "resources": {}}
    pooled: dict[str, list[float]] = {}
    for r in runs:
        for k, v in r["probes"].items():
            pooled.setdefault(k, []).extend(v)
    pooled["startup_ready_ms"] = [r["startup_ready_ms"] for r in runs if r["startup_ready_ms"] is not None]
    for key in ("startup_ready_ms", "palette_open_ms", "keystroke_to_frame_ms", "search_us", "persist_us"):
        v = pooled.get(key)
        if v:
            summary["latency"][key] = {"n": len(v), "p50": pct(v, 50), "p95": pct(v, 95), "max": max(v)}
    for phase in ("idle", "after_use"):
        for metric in ("footprint_mb", "rss_mb", "cpu_pct"):
            v = [r[phase][metric] for r in runs]
            summary["resources"][f"{phase}.{metric}"] = {"median": statistics.median(v), "max": max(v)}

    lines = [
        f"# Quarter benchmark — {meta['stamp']}",
        "",
        f"- Binary: `{meta['app']}` ({meta['binary_mb']:.1f} MB)",
        f"- Machine: {meta['machine']}, macOS {meta['macos']}",
        f"- {meta['runs']} runs × {meta['rounds']} autopilot rounds; 1000 mock tasks",
        "",
        "## Latency",
        "",
        "| probe | n | p50 | p95 | max |",
        "|---|---:|---:|---:|---:|",
    ]
    for key, s in summary["latency"].items():
        lines.append(f"| {key} | {s['n']} | {s['p50']:.2f} | {s['p95']:.2f} | {s['max']:.2f} |")
    lines += ["", "## Resources", "", "| metric | median | max |", "|---|---:|---:|"]
    for key, s in summary["resources"].items():
        lines.append(f"| {key} | {s['median']:.2f} | {s['max']:.2f} |")
    lines += [
        "",
        "`idle` = fresh launch, no windows, after a settle period; `after_use` = same process "
        "after the autopilot session with all windows closed. CPU is CPU time over a "
        f"{IDLE_WINDOW_S:.0f}s wall-clock window.",
        "",
    ]
    return summary, "\n".join(lines)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--app", default=str(ROOT / "dist/Quarter.app/Contents/MacOS/quarter"))
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--rounds", type=int, default=16)
    args = ap.parse_args()

    app = Path(args.app)
    if not app.exists():
        print(f"{app} not found — run scripts/bundle.sh first", file=sys.stderr)
        return 1
    stamp = time.strftime("%Y%m%d-%H%M%S")
    out = ROOT / "bench-results"
    raw = out / "raw" / stamp
    raw.mkdir(parents=True, exist_ok=True)

    runs = []
    for n in range(1, args.runs + 1):
        print(f"run {n}/{args.runs} …", file=sys.stderr, flush=True)
        runs.append(run_once(app, args.rounds, raw, n))

    sysctl = lambda k: subprocess.run(["sysctl", "-n", k], capture_output=True, text=True).stdout.strip()
    meta = {
        "stamp": stamp,
        "app": str(app.relative_to(ROOT) if app.is_relative_to(ROOT) else app),
        "binary_mb": app.stat().st_size / (1 << 20),
        "machine": sysctl("machdep.cpu.brand_string") or sysctl("hw.model"),
        "macos": subprocess.run(["sw_vers", "-productVersion"], capture_output=True, text=True).stdout.strip(),
        "runs": args.runs,
        "rounds": args.rounds,
    }
    summary, report = summarize(runs, meta)
    (out / f"{stamp}.json").write_text(json.dumps({"summary": summary, "runs": runs}, indent=2))
    (out / f"{stamp}.md").write_text(report)
    print(report)
    return 0


if __name__ == "__main__":
    sys.exit(main())
