#!/usr/bin/env python3
"""16-Capability Cortex Reliability and Controlled Ablation Harness.

Executes clean offline or live probes across all 16 Cortex capabilities and
config ablations (A..G, effort low vs high, web off vs fast, local vs global).
Outputs structured JSON reports strictly under project-local .cache/.
"""
import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path

CAPABILITIES = [
    ("C01", "role_separated_history_recall", "Conversation history passed as user/assistant messages"),
    ("C02", "global_memory_bypass_shield", "Global memory scope + Hippocampus non-erasure"),
    ("C03", "list_account_conversations", "Caller-scoped conversation listing across CLI/Web/Android"),
    ("C04", "list_account_files", "Caller-scoped file listing across chats"),
    ("C05", "public_web_search_backends", "Google News RSS / Bing News RSS / Wikipedia Search / DDG Instant"),
    ("C06", "web_search_off_vs_fast_gating", "Capability Manifest & web_search tool gating"),
    ("C07", "background_process_ledger", "Cross-turn active_processes PID/port persistence"),
    ("C08", "json_exit1_failure_classification", "Exit-1 JSON failure never reported as running"),
    ("C09", "multistep_tmp_http_task_progress", "lsof exit-1 NoMatches + background server + TaskProgress"),
    ("C10", "midturn_pause_and_steer", "Pause/resume and ReplanAbortPending steering"),
    ("C11", "queue_release_after_background_start", "Scheduler queue permit release independence"),
    ("C12", "malformed_tool_self_correction", "Ollama/Prism ToolValidationError retry convergence"),
    ("C13", "high_effort_verifier_continuation", "EffortTier::High deliverable continuation loop"),
    ("C14", "bonsai_vs_t0_profile_matrix", "16K Bonsai compact schemas vs 8K Cortex T0"),
    ("C15", "security_1014_restore_safety", "Prompt Guard 2 1014 never pairs blocked input with wrong answer"),
    ("C16", "error_class_audit_and_ablations", "Error numbers 1003/1012/1014/1061/1062 and A..G ablation toggles"),
]


def run_rust_capability_matrix(repo_root: Path, target_dir: Path) -> dict:
    started = time.time()
    cmd = [
        "nice",
        "-n",
        "15",
        "cargo",
        "test",
        "--jobs",
        "3",
        "--test",
        "capability16_harness",
        "--",
        "--nocapture",
    ]
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env["CMAKE_BUILD_PARALLEL_LEVEL"] = "2"
    env["MAKEFLAGS"] = "-j2"
    env["CARGO_BUILD_JOBS"] = "3"
    proc = subprocess.run(cmd, cwd=str(repo_root), env=env, capture_output=True, text=True)
    return {
        "returncode": proc.returncode,
        "duration_s": round(time.time() - started, 3),
        "passed": proc.returncode == 0,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
    }


def main() -> int:
    repo_root = Path(__file__).resolve().parent.parent
    default_out = repo_root / ".cache" / "v2.23.0-reliability" / "cortex-capability16-report.json"

    parser = argparse.ArgumentParser(description="16-capability Cortex benchmark runner")
    parser.add_argument(
        "--output",
        default=str(default_out),
        help="Path under project-local .cache/ for JSON report output",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Validate suite definition without launching cargo build",
    )
    args = parser.parse_args()

    out_path = Path(args.output).resolve()
    cache_root = (repo_root / ".cache").resolve()
    if cache_root not in out_path.parents:
        print(f"Output path must reside under {cache_root}/", file=sys.stderr)
        return 2
    out_path.parent.mkdir(parents=True, exist_ok=True)

    target_dir = repo_root / "var" / "build-target"

    if args.dry_run:
        report = {
            "suite": "cortex_capability16",
            "mode": "dry_run",
            "capabilities_defined": len(CAPABILITIES),
            "capabilities": [
                {"id": cid, "name": name, "description": desc}
                for cid, name, desc in CAPABILITIES
            ],
        }
    else:
        res = run_rust_capability_matrix(repo_root, target_dir)
        report = {
            "suite": "cortex_capability16",
            "mode": "rust_integration",
            "capabilities_defined": len(CAPABILITIES),
            "result": res,
        }

    out_path.write_text(json.dumps(report, indent=2))
    print(f"Saved report to {out_path}")
    return 0 if args.dry_run or report["result"]["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
