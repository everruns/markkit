"""The one process-timing method for every Python-hosted Markkit benchmark.

Decision (benchmarks/README.md, "Timing"): an engine that runs as a process is
timed as one untimed warm-up plus RUNS fresh processes, sequentially; the
reported time is the median wall time, process start included. Output must be
identical across all runs (non-determinism is an error, not noise). In-process
engines (markkit-eval, the Wasm timer) use the batch method instead; both report
the same metric names: time_ms, time_ms_min, time_ms_max, timed_runs.
"""
import statistics
import subprocess
import time

WARMUP = 1
RUNS = 3
TIMEOUT = 120


def run_process(argv, timeout=TIMEOUT, runs=RUNS, warmup=WARMUP):
    """Return {"output", "metrics"} or {"error"}; argv is a full command list."""
    output, durations = None, []
    for i in range(warmup + runs):
        start = time.perf_counter_ns()
        try:
            process = subprocess.run(argv, capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            return {"error": f"timeout after {timeout} s"}
        elapsed = time.perf_counter_ns() - start
        if process.returncode:
            tail = (process.stderr.strip().splitlines() or [f"exit {process.returncode}"])[-1]
            return {"error": tail[:200]}
        if output is not None and process.stdout != output:
            return {"error": "non-deterministic output"}
        output = process.stdout
        if i >= warmup:
            durations.append(elapsed / 1e6)
    return {"output": output, "metrics": metrics(durations)}


def metrics(durations_ms):
    return {"time_ms": statistics.median(durations_ms), "time_ms_min": min(durations_ms),
            "time_ms_max": max(durations_ms), "timed_runs": float(len(durations_ms))}
