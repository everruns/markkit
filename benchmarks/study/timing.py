"""The one process-timing method for every Python-hosted Markkit benchmark.

Decision (knowledge/operations/performance-results.md, "Timing"): an engine that
runs as a process is timed as WARMUP untimed runs plus `runs` fresh processes,
sequentially; the reported time is the median wall time, process start
included. Output must be identical across all runs (non-determinism is an
error, not noise). In-process engines (markkit-eval's timing.rs, the Wasm timer)
use the batch method instead; both report the same metric names: time_ms,
time_ms_min, time_ms_max, timed_runs.

Peak memory is `peak_rss_bytes`: the largest resident set of the process or
any descendant it waited for (wait4 rusage, max not sum), over the timed runs.
Read from the kernel at exit, so measuring it never slows the process.
"""
import os
import statistics
import subprocess
import sys
import tempfile
import threading
import time

WARMUP = 1
RUNS = 3
TIMEOUT = 120


def runs_from_env(env=os.environ):
    """MARKKIT_BENCH_RUNS overrides RUNS (e.g. 1 for a quality-only CI gate)."""
    value = int(env.get("MARKKIT_BENCH_RUNS", RUNS))
    if value < 1:
        raise ValueError("MARKKIT_BENCH_RUNS must be positive")
    return value


def spawn(argv, timeout=TIMEOUT, env=None):
    """Run one fresh process: (returncode, stdout bytes, stderr bytes, seconds, peak_rss_bytes)."""
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        start = time.perf_counter_ns()
        process = subprocess.Popen(argv, stdout=out, stderr=err, env=env)
        timer = threading.Timer(timeout, process.kill)
        timer.start()
        try:
            _, status, usage = os.wait4(process.pid, 0)
        finally:
            timer.cancel()
        elapsed = (time.perf_counter_ns() - start) / 1e9
        process.returncode = os.waitstatus_to_exitcode(status)
        if elapsed >= timeout and process.returncode < 0:
            raise TimeoutError(f"timeout after {timeout} s")
        out.seek(0)
        err.seek(0)
        # ru_maxrss is KiB on Linux, bytes on macOS.
        rss = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
        return process.returncode, out.read(), err.read(), elapsed, rss


def run_process(argv, timeout=TIMEOUT, runs=None, warmup=WARMUP, env=None):
    """Return {"output", "metrics"} or {"error"}; argv is a full command list; output is text."""
    runs = runs_from_env() if runs is None else runs
    output, durations, peaks = None, [], []
    for i in range(warmup + runs):
        try:
            code, stdout, stderr, seconds, rss = spawn(argv, timeout, env)
        except TimeoutError as error:
            return {"error": str(error)}
        if code:
            tail = (stderr.decode(errors="replace").strip().splitlines() or [f"exit {code}"])[-1]
            return {"error": tail[:200]}
        if output is not None and stdout != output:
            return {"error": "non-deterministic output"}
        output = stdout
        if i >= warmup:
            durations.append(seconds * 1e3)
            peaks.append(rss)
    return {"output": output.decode(errors="replace"), "metrics": {**metrics(durations),
                                                                  "peak_rss_bytes": float(max(peaks))}}


def metrics(durations_ms):
    return {"time_ms": statistics.median(durations_ms), "time_ms_min": min(durations_ms),
            "time_ms_max": max(durations_ms), "timed_runs": float(len(durations_ms))}
