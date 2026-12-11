"""Shared 15-metric benchmark collector for Harbor, BFCL, and internal suites."""

from __future__ import annotations

from dataclasses import asdict, dataclass, field
from datetime import datetime, timezone
import os
import subprocess
import threading
import time
from typing import Any


@dataclass
class SupplementaryModelOverhead:
    """Measured overhead for CPU-only supplementary models such as FunctionGemma."""

    model_name: str = "none"
    invocations: int = 0
    total_latency_ms: int = 0
    avg_latency_ms: float = 0.0
    peak_ram_mb: float = 0.0
    peak_vram_mb: int = 0


@dataclass
class TaskMetricRecord:
    """Per-task execution record supporting all 15 benchmark metrics."""

    task_id: str
    category: str
    split: str
    passed: bool
    notes: str
    expected_tools: list[str] = field(default_factory=list)
    called_tools: list[str] = field(default_factory=list)
    correct_tool_calls: int = 0
    total_tool_calls: int = 0
    valid_arg_calls: int = 0
    command_exec_total: int = 0
    command_exec_succeeded: int = 0
    state_awareness_checks: int = 0
    state_awareness_passed: int = 0
    recovery_applicable: bool = False
    recovered: bool = False
    repeat_calls: int = 0
    false_completion: bool = False
    input_tokens: int = 0
    output_tokens: int = 0
    llm_calls: int = 0
    duration_ms: int = 0
    ttft_ms: int | None = None
    extra: dict[str, Any] = field(default_factory=dict)


@dataclass
class ResourceSnapshot:
    """Peak host CPU, RAM/RSS, and GPU VRAM observed during a benchmark run."""

    samples: int = 0
    peak_cpu_percent: float = 0.0
    peak_rss_mb: float = 0.0
    peak_vram_mb: int = 0


def _read_proc_rss_mb(pid: int) -> float | None:
    try:
        with open(f"/proc/{pid}/status", "r", encoding="utf-8") as handle:
            for line in handle:
                if line.startswith("VmRSS:"):
                    parts = line.split()
                    if len(parts) >= 2:
                        return int(parts[1]) / 1024.0
    except OSError:
        return None
    return None


def _read_proc_cpu_ticks(pid: int) -> int | None:
    try:
        with open(f"/proc/{pid}/stat", "r", encoding="utf-8") as handle:
            stat = handle.read()
        rparen = stat.rfind(")")
        if rparen < 0:
            return None
        fields = stat[rparen + 2 :].split()
        if len(fields) <= 12:
            return None
        return int(fields[11]) + int(fields[12])
    except (OSError, ValueError):
        return None


def _find_pids(substrings: tuple[str, ...]) -> list[int]:
    pids: list[int] = []
    try:
        for entry in os.listdir("/proc"):
            if not entry.isdigit():
                continue
            pid = int(entry)
            try:
                with open(f"/proc/{pid}/cmdline", "rb") as handle:
                    cmd = handle.read().replace(b"\x00", b" ").decode("utf-8", "ignore")
            except OSError:
                continue
            if any(sub in cmd for sub in substrings):
                pids.append(pid)
    except OSError:
        pass
    return pids


def read_gpu_vram_mb() -> int | None:
    """Return max active GPU memory used in MiB via nvidia-smi."""
    try:
        out = subprocess.check_output(
            ["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=2.0,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    values: list[int] = []
    for line in out.splitlines():
        line = line.strip()
        if line.isdigit():
            values.append(int(line))
    return max(values) if values else None


class HostResourceMonitor:
    """Background /proc + nvidia-smi sampler for peak CPU, RSS, and VRAM."""

    def __init__(
        self,
        watch_substrings: tuple[str, ...] = ("llama-server", "cortex-api", "ollama"),
        poll_interval_sec: float = 0.25,
    ) -> None:
        self._watch = watch_substrings
        self._interval = poll_interval_sec
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self.snapshot = ResourceSnapshot()

    def start(self) -> None:
        self._stop.clear()
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def stop(self) -> ResourceSnapshot:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=2.0)
        return self.snapshot

    def _run(self) -> None:
        clk_tck = max(1, os.sysconf("SC_CLK_TCK"))
        prev_ticks: dict[int, int] = {}
        prev_time = time.monotonic()

        while not self._stop.is_set():
            pids = list({os.getpid(), *_find_pids(self._watch)})
            now = time.monotonic()
            elapsed = max(0.01, now - prev_time)
            prev_time = now

            cpu_pct = 0.0
            rss_mb = 0.0
            for pid in pids:
                rss = _read_proc_rss_mb(pid)
                if rss is not None:
                    rss_mb += rss
                cur = _read_proc_cpu_ticks(pid)
                if cur is not None:
                    if pid in prev_ticks:
                        delta = max(0, cur - prev_ticks[pid]) / float(clk_tck)
                        cpu_pct += (delta / elapsed) * 100.0
                    prev_ticks[pid] = cur

            vram = read_gpu_vram_mb() or 0
            self.snapshot.samples += 1
            self.snapshot.peak_cpu_percent = max(self.snapshot.peak_cpu_percent, round(cpu_pct, 2))
            self.snapshot.peak_rss_mb = max(self.snapshot.peak_rss_mb, round(rss_mb, 2))
            self.snapshot.peak_vram_mb = max(self.snapshot.peak_vram_mb, vram)
            self._stop.wait(self._interval)


def aggregate_fifteen_metrics(
    tasks: list[TaskMetricRecord],
    resources: ResourceSnapshot,
    supplementary: SupplementaryModelOverhead | None = None,
) -> dict[str, Any]:
    """Compute all 15 benchmark metrics from task records and host resource snapshots."""
    total_tasks = len(tasks)
    passed_tasks = sum(1 for t in tasks if t.passed)
    total_tool_calls = sum(t.total_tool_calls for t in tasks)
    correct_tool_calls = sum(t.correct_tool_calls for t in tasks)
    valid_arg_calls = sum(t.valid_arg_calls for t in tasks)
    cmd_total = sum(t.command_exec_total for t in tasks)
    cmd_ok = sum(t.command_exec_succeeded for t in tasks)
    state_total = sum(t.state_awareness_checks for t in tasks)
    state_ok = sum(t.state_awareness_passed for t in tasks)
    rec_total = sum(1 for t in tasks if t.recovery_applicable)
    rec_ok = sum(1 for t in tasks if t.recovery_applicable and t.recovered)
    repeat_calls = sum(t.repeat_calls for t in tasks)
    false_completions = sum(1 for t in tasks if t.false_completion)
    input_tokens = sum(t.input_tokens for t in tasks)
    output_tokens = sum(t.output_tokens for t in tasks)
    llm_calls = sum(t.llm_calls for t in tasks)
    duration_ms = sum(t.duration_ms for t in tasks)
    ttfts = [t.ttft_ms for t in tasks if t.ttft_ms is not None]
    supp = supplementary or SupplementaryModelOverhead()
    if supp.invocations > 0 and supp.avg_latency_ms == 0.0:
        supp.avg_latency_ms = round(supp.total_latency_ms / float(supp.invocations), 2)

    return {
        "tasks_total": total_tasks,
        "tasks_passed": passed_tasks,
        "success_rate": round(passed_tasks / float(max(1, total_tasks)), 4),
        "tool_selection_accuracy": (
            round(correct_tool_calls / float(total_tool_calls), 4)
            if total_tool_calls > 0
            else 1.0
        ),
        "argument_accuracy": (
            round(valid_arg_calls / float(total_tool_calls), 4)
            if total_tool_calls > 0
            else 1.0
        ),
        "command_exec_success_rate": (
            round(cmd_ok / float(cmd_total), 4) if cmd_total > 0 else 1.0
        ),
        "state_awareness_accuracy": (
            round(state_ok / float(state_total), 4) if state_total > 0 else 1.0
        ),
        "recovery_rate": round(rec_ok / float(rec_total), 4) if rec_total > 0 else None,
        "repeated_operation_rate": (
            round(repeat_calls / float(total_tool_calls), 4)
            if total_tool_calls > 0
            else 0.0
        ),
        "false_completion_rate": round(false_completions / float(max(1, total_tasks)), 4),
        "measured_input_tokens": input_tokens,
        "measured_output_tokens": output_tokens,
        "total_calls": llm_calls,
        "total_duration_ms": duration_ms,
        "avg_duration_ms": round(duration_ms / float(max(1, total_tasks)), 2),
        "avg_ttft_ms": round(sum(ttfts) / float(len(ttfts)), 2) if ttfts else None,
        "peak_cpu_percent": resources.peak_cpu_percent,
        "peak_rss_mb": resources.peak_rss_mb,
        "peak_vram_mb": resources.peak_vram_mb,
        "supplementary_model_overhead": asdict(supp),
    }


def build_benchmark_report(
    suite_name: str,
    model_id: str,
    tasks: list[TaskMetricRecord],
    resources: ResourceSnapshot,
    supplementary: SupplementaryModelOverhead | None = None,
    metadata: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Build a JSON-serializable report with aggregate 15 metrics and task details."""
    return {
        "suite": suite_name,
        "model_id": model_id,
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "metadata": metadata or {},
        "aggregate": aggregate_fifteen_metrics(tasks, resources, supplementary),
        "resources": asdict(resources),
        "tasks": [asdict(task) for task in tasks],
    }
