"""Offline unit tests for CortexHarborAgent, BFCL runner, and Terminal-Bench slice."""

from __future__ import annotations

import asyncio
import json
from pathlib import Path
import tempfile
import unittest

from harbor.environments.base import ExecResult
from harbor.models.agent.context import AgentContext
from harbor.models.task.config import TaskConfig
from harbor.models.trajectories import Trajectory

from benchmarks.bfcl_eval_runner import (
    MockDriver,
    VirtualSandbox,
    ast_match_expected_calls,
    evaluate_bfcl_suite,
)
from benchmarks.harbor_cortex_agent import (
    CortexHarborAgent,
    build_atif_trajectory,
    parse_cortex_cli_json_output,
)

REPO_ROOT = Path(__file__).resolve().parent.parent


class FakeLocalEnv:
    """Minimal environment matching LocalEnvironment workspace attribute."""

    def __init__(self, workspace_dir: Path) -> None:
        self.workspace_dir = workspace_dir
        self.environment_dir = workspace_dir

    async def exec(self, command: str, cwd: str | None = None, env=None, timeout_sec=None, user=None):
        return ExecResult(stdout="ok\n", stderr="", return_code=0)


class BenchmarkInfraTests(unittest.TestCase):
    def test_parse_cortex_cli_json_and_build_atif_trajectory(self) -> None:
        sample = json.dumps(
            {
                "session_id": "01a265f0-176a-72ed-a420-8f4325a2ea31",
                "output_id": "01a265f0-176a-72ed-a420-8f4325a2ea32",
                "model_id": "bonsai25-uncensored",
                "answer": "Done.",
                "tool_calls": [
                    {
                        "kind": "run_command",
                        "target": "ls -la",
                        "status": "ok",
                        "elapsed_ms": 14,
                    }
                ],
                "errors": [],
                "input_tokens": 120,
                "output_tokens": 35,
                "total_ms": 420,
                "exit_status": "complete",
            }
        )
        parsed = parse_cortex_cli_json_output("warning noise\n" + sample)
        self.assertEqual(parsed["exit_status"], "complete")
        traj = build_atif_trajectory(
            session_id=parsed["session_id"],
            model_name=parsed["model_id"],
            instruction="List workspace",
            answer=parsed["answer"],
            tool_calls=parsed["tool_calls"],
            input_tokens=parsed["input_tokens"],
            output_tokens=parsed["output_tokens"],
            total_ms=parsed["total_ms"],
            errors=parsed["errors"],
            mode="cli",
        )
        validated = Trajectory.model_validate(traj.model_dump())
        self.assertEqual(validated.final_metrics.total_prompt_tokens, 120)
        self.assertEqual(validated.final_metrics.total_completion_tokens, 35)
        self.assertEqual(len(validated.steps), 3)

    def test_harbor_agent_run_writes_atif_and_15_metrics_with_stub_cli(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            stub = tmp_path / "cortex_stub.py"
            stub.write_text(
                "#!/usr/bin/env python3\n"
                "import json\n"
                "print(json.dumps({"
                "'session_id':'01a265f0-0000-7000-8000-000000000001',"
                "'output_id':'01a265f0-0000-7000-8000-000000000002',"
                "'model_id':'bonsai25-uncensored',"
                "'answer':'TB01 complete',"
                "'tool_calls':[{'kind':'run_command','target':'stat','status':'ok','elapsed_ms':12}],"
                "'errors':[],"
                "'input_tokens':200,'output_tokens':40,'total_ms':250,'exit_status':'complete'"
                "}))\n",
                encoding="utf-8",
            )
            stub.chmod(0o755)
            logs_dir = tmp_path / "logs"
            ws_dir = tmp_path / "ws"
            ws_dir.mkdir()
            agent = CortexHarborAgent(
                logs_dir=logs_dir,
                model_name="bonsai25-uncensored",
                cortex_bin=str(stub),
                mode="cli",
                expected_tools=["run_command"],
            )
            ctx = AgentContext()
            asyncio.run(agent.setup(FakeLocalEnv(ws_dir)))  # type: ignore[arg-type]
            asyncio.run(agent.run("Count files", FakeLocalEnv(ws_dir), ctx))  # type: ignore[arg-type]

            self.assertEqual(ctx.n_input_tokens, 200)
            self.assertEqual(ctx.n_output_tokens, 40)
            self.assertTrue((logs_dir / "trajectory.json").exists())
            metrics = json.loads((logs_dir / "metrics_15.json").read_text(encoding="utf-8"))
            self.assertEqual(metrics["success_rate"], 1.0)
            self.assertEqual(metrics["tool_selection_accuracy"], 1.0)
            self.assertEqual(metrics["command_exec_success_rate"], 1.0)
            self.assertIn("supplementary_model_overhead", metrics)

    def test_terminal_bench_slice_has_5_valid_tasks_and_splits(self) -> None:
        slice_dir = REPO_ROOT / "benchmarks" / "terminal_bench_slice"
        task_dirs = sorted(p for p in slice_dir.iterdir() if p.is_dir())
        self.assertEqual(len(task_dirs), 5)
        splits = {"dev": 0, "held_out": 0}
        for td in task_dirs:
            self.assertTrue((td / "instruction.md").is_file(), td)
            self.assertTrue((td / "tests" / "test.sh").is_file(), td)
            self.assertTrue((td / "solution" / "solve.sh").is_file(), td)
            self.assertTrue((td / "environment" / "Dockerfile").is_file(), td)
            cfg = TaskConfig.model_validate_toml((td / "task.toml").read_text(encoding="utf-8"))
            splits[cfg.metadata["split"]] += 1
        self.assertEqual(splits, {"dev": 3, "held_out": 2})

    def test_bfcl_16_tasks_and_mock_runner(self) -> None:
        tasks_path = REPO_ROOT / "benchmarks" / "bfcl_tasks.json"
        tasks = json.loads(tasks_path.read_text(encoding="utf-8"))
        self.assertEqual(len(tasks), 16)
        cats: dict[str, int] = {}
        splits: dict[str, int] = {}
        for t in tasks:
            cats[t["category"]] = cats.get(t["category"], 0) + 1
            splits[t["split"]] = splits.get(t["split"], 0) + 1
        self.assertEqual(
            cats,
            {
                "multi_turn_base": 4,
                "multi_turn_miss_func": 4,
                "multi_turn_miss_param": 4,
                "multi_turn_long_context": 4,
            },
        )
        self.assertEqual(splits, {"dev": 8, "held_out": 8})

        report = evaluate_bfcl_suite(tasks, MockDriver())
        agg = report["aggregate"]
        self.assertEqual(agg["tasks_total"], 16)
        self.assertEqual(agg["tasks_passed"], 16)
        self.assertEqual(agg["success_rate"], 1.0)
        self.assertEqual(report["bfcl_summary"]["ast_accuracy"], 1.0)
        self.assertEqual(report["bfcl_summary"]["abstention_accuracy"], 1.0)
        self.assertEqual(agg["false_completion_rate"], 0.0)

        sb = VirtualSandbox({"files": {"/a.txt": "x"}})
        _, ok = sb.execute("archive_file", {"src": "/a.txt", "dst": "/a.gz"}, offered=["read_file"])
        self.assertFalse(ok)
        matched, expected = ast_match_expected_calls(
            [{"name": "read_file", "arguments": {"path": "/a.txt"}}],
            [{"name": "read_file", "required_args": {"path": "/a.txt"}}],
        )
        self.assertEqual((matched, expected), (1, 1))


if __name__ == "__main__":
    unittest.main()
