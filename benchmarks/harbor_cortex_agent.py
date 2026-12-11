"""Harbor BaseAgent adapter integrating Cortex CLI and Cortex API SSE execution."""

from __future__ import annotations

import asyncio
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import shlex
import shutil
import tempfile
import time
from typing import Any
from urllib import error as url_error
from urllib import request as url_request
import uuid

from harbor.agents.base import AgentCapabilities, BaseAgent
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext
from harbor.models.trajectories import (
    Agent,
    FinalMetrics,
    Metrics,
    Observation,
    ObservationResult,
    Step,
    ToolCall,
    Trajectory,
)

from benchmarks.metrics_collector import (
    HostResourceMonitor,
    TaskMetricRecord,
    aggregate_fifteen_metrics,
)

DEFAULT_CORTEX_BIN = "/home/main-server/.local/bin/cortex"
DEFAULT_API_BASE = "http://127.0.0.1:18080"


def _utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def parse_cortex_cli_json_output(raw_stdout: str) -> dict[str, Any]:
    """Extract the headless JSON summary payload printed by cortex --print --format json."""
    text = raw_stdout.strip()
    if not text:
        return {
            "session_id": None,
            "output_id": None,
            "model_id": None,
            "answer": "",
            "tool_calls": [],
            "errors": ["empty stdout from cortex CLI"],
            "input_tokens": None,
            "output_tokens": None,
            "total_ms": 0,
            "exit_status": "error",
        }
    for candidate in reversed([line.strip() for line in text.splitlines() if line.strip()]):
        if candidate.startswith("{") and candidate.endswith("}"):
            try:
                parsed = json.loads(candidate)
                if isinstance(parsed, dict) and "exit_status" in parsed:
                    return parsed
            except json.JSONDecodeError:
                continue
    return json.loads(text)


def build_atif_trajectory(
    *,
    session_id: str,
    model_name: str,
    instruction: str,
    answer: str,
    tool_calls: list[dict[str, Any]],
    input_tokens: int | None,
    output_tokens: int | None,
    total_ms: int,
    errors: list[str],
    mode: str,
) -> Trajectory:
    """Construct and validate an ATIF-v1.8 Trajectory from a Cortex execution."""
    steps: list[Step] = [
        Step(
            step_id=1,
            timestamp=_utc_now(),
            source="user",
            message=instruction,
        )
    ]
    step_id = 2
    for idx, call in enumerate(tool_calls, start=1):
        call_id = str(call.get("call_id") or f"call_{idx}")
        fn_name = str(call.get("kind") or call.get("name") or "tool")
        raw_args = call.get("arguments")
        if isinstance(raw_args, dict):
            args_dict = raw_args
        else:
            args_dict = {"target": str(call.get("target") or "")}
        status_text = str(call.get("status") or "ok")
        obs_text = str(call.get("observation") or status_text)
        steps.append(
            Step(
                step_id=step_id,
                timestamp=_utc_now(),
                source="agent",
                model_name=model_name,
                message=f"Executed {fn_name}",
                tool_calls=[
                    ToolCall(
                        tool_call_id=call_id,
                        function_name=fn_name,
                        arguments=args_dict,
                    )
                ],
                observation=Observation(
                    results=[
                        ObservationResult(
                            source_call_id=call_id,
                            content=obs_text,
                        )
                    ]
                ),
                extra={
                    "status": status_text,
                    "elapsed_ms": call.get("elapsed_ms", 0),
                },
            )
        )
        step_id += 1

    steps.append(
        Step(
            step_id=step_id,
            timestamp=_utc_now(),
            source="agent",
            model_name=model_name,
            message=answer or ("Error: " + "; ".join(errors) if errors else ""),
            metrics=Metrics(
                prompt_tokens=input_tokens,
                completion_tokens=output_tokens,
            ),
            extra={"total_ms": total_ms, "mode": mode, "errors": errors},
        )
    )
    trajectory = Trajectory(
        session_id=session_id,
        agent=Agent(
            name="cortex",
            version="2.21.0",
            model_name=model_name,
            extra={"mode": mode},
        ),
        steps=steps,
        final_metrics=FinalMetrics(
            total_prompt_tokens=input_tokens,
            total_completion_tokens=output_tokens,
            total_steps=len(steps),
            extra={"total_ms": total_ms, "errors": errors},
        ),
    )
    return Trajectory.model_validate(trajectory.model_dump())


class CortexHarborAgent(BaseAgent):
    """Harbor BaseAgent adapter running Cortex CLI or container-bridged Cortex API turns."""

    capabilities = AgentCapabilities(
        atif=True,
        resume=True,
        native_config=True,
    )

    def __init__(
        self,
        logs_dir: Path,
        model_name: str | None = None,
        cortex_bin: str | None = None,
        api_base: str | None = None,
        mode: str | None = None,
        expected_tools: list[str] | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(logs_dir=logs_dir, model_name=model_name, **kwargs)
        self.cortex_bin = cortex_bin or os.environ.get("CORTEX_HARBOR_BIN", DEFAULT_CORTEX_BIN)
        self.api_base = (api_base or os.environ.get("CORTEX_API_BASE", DEFAULT_API_BASE)).rstrip("/")
        self.mode = mode or os.environ.get("CORTEX_HARBOR_MODE", "auto")
        self.expected_tools = expected_tools or []
        self._last_session_id: str | None = None

    @staticmethod
    def name() -> str:
        return "cortex"

    def version(self) -> str | None:
        return "2.21.0"

    async def setup(self, environment: BaseEnvironment) -> None:
        self.logs_dir.mkdir(parents=True, exist_ok=True)

    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        await self._execute_turn(instruction, environment, context, resume_session_id=None)

    async def resume(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        await self._execute_turn(
            instruction,
            environment,
            context,
            resume_session_id=self._last_session_id,
        )

    def _effective_mode(self, environment: BaseEnvironment) -> str:
        if self.mode in ("cli", "cli_sync", "container_sse"):
            return self.mode
        env_cls = type(environment).__name__.lower()
        if "local" in env_cls or hasattr(environment, "workspace_dir"):
            return "cli"
        return "container_sse"

    async def _execute_turn(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
        resume_session_id: str | None,
    ) -> None:
        monitor = HostResourceMonitor()
        monitor.start()
        started = time.monotonic()
        chosen_mode = self._effective_mode(environment)

        try:
            if chosen_mode in ("cli", "cli_sync"):
                payload = await self._run_cli_turn(
                    instruction=instruction,
                    environment=environment,
                    resume_session_id=resume_session_id,
                    sync_container=(chosen_mode == "cli_sync" or "docker" in type(environment).__name__.lower()),
                )
            else:
                payload = await self._run_container_sse_turn(
                    instruction=instruction,
                    environment=environment,
                    resume_session_id=resume_session_id,
                )
        finally:
            resources = monitor.stop()

        duration_ms = int(payload.get("total_ms") or ((time.monotonic() - started) * 1000.0))
        session_id = str(payload.get("session_id") or resume_session_id or uuid.uuid4())
        self._last_session_id = session_id
        resolved_model = str(payload.get("model_id") or self.model_name or "bonsai25-uncensored")
        input_tokens = payload.get("input_tokens")
        output_tokens = payload.get("output_tokens")
        tool_calls: list[dict[str, Any]] = list(payload.get("tool_calls") or [])
        errors: list[str] = list(payload.get("errors") or [])
        answer = str(payload.get("answer") or "")

        trajectory = build_atif_trajectory(
            session_id=session_id,
            model_name=resolved_model,
            instruction=instruction,
            answer=answer,
            tool_calls=tool_calls,
            input_tokens=input_tokens,
            output_tokens=output_tokens,
            total_ms=duration_ms,
            errors=errors,
            mode=chosen_mode,
        )
        self.logs_dir.mkdir(parents=True, exist_ok=True)
        (self.logs_dir / "trajectory.json").write_text(
            trajectory.model_dump_json(indent=2),
            encoding="utf-8",
        )
        (self.logs_dir / "cortex_raw.json").write_text(
            json.dumps(payload, indent=2),
            encoding="utf-8",
        )

        called_names = [str(c.get("kind") or c.get("name") or "") for c in tool_calls]
        cmd_calls = [c for c in tool_calls if str(c.get("kind") or c.get("name") or "") == "run_command"]
        cmd_ok = sum(
            1
            for c in cmd_calls
            if str(c.get("status") or "ok").lower() not in ("error", "failed")
        )
        seen: set[str] = set()
        repeats = 0
        for c in tool_calls:
            sig = f"{c.get('kind') or c.get('name')}:{c.get('target') or c.get('arguments')}"
            if sig in seen:
                repeats += 1
            seen.add(sig)
        expected_set = set(self.expected_tools)
        correct_tools = (
            sum(1 for name in called_names if name in expected_set)
            if expected_set
            else len(called_names)
        )
        metric_row = TaskMetricRecord(
            task_id=session_id,
            category="harbor",
            split=os.environ.get("CORTEX_HARBOR_SPLIT", "dev"),
            passed=(payload.get("exit_status") == "complete" and not errors),
            notes=answer[:200],
            expected_tools=list(self.expected_tools),
            called_tools=called_names,
            correct_tool_calls=correct_tools,
            total_tool_calls=len(called_names),
            valid_arg_calls=sum(
                1 for c in tool_calls if str(c.get("status") or "ok").lower() != "error"
            ),
            command_exec_total=len(cmd_calls),
            command_exec_succeeded=cmd_ok,
            repeat_calls=repeats,
            input_tokens=int(input_tokens or 0),
            output_tokens=int(output_tokens or 0),
            llm_calls=int(payload.get("llm_calls") or max(1, len(tool_calls) + 1)),
            duration_ms=duration_ms,
            ttft_ms=payload.get("ttft_ms"),
        )
        summary = aggregate_fifteen_metrics([metric_row], resources)
        (self.logs_dir / "metrics_15.json").write_text(
            json.dumps(summary, indent=2),
            encoding="utf-8",
        )

        context.n_input_tokens = int(input_tokens) if input_tokens is not None else None
        context.n_output_tokens = int(output_tokens) if output_tokens is not None else None
        context.metadata = {
            "session_id": session_id,
            "output_id": payload.get("output_id"),
            "mode": chosen_mode,
            "metrics_15": summary,
            "errors": errors,
        }

    async def _run_cli_turn(
        self,
        *,
        instruction: str,
        environment: BaseEnvironment,
        resume_session_id: str | None,
        sync_container: bool,
    ) -> dict[str, Any]:
        cmd = [
            self.cortex_bin,
            "--print",
            instruction,
            "--dangerously-skip-permissions",
            "--format",
            "json",
        ]
        if resume_session_id:
            cmd.extend(["--conversation", resume_session_id])

        if sync_container:
            with tempfile.TemporaryDirectory(prefix="cortex_harbor_ws_") as tmp_dir:
                ws = Path(tmp_dir)
                await environment.download_dir("/workspace", ws)
                result = await self._spawn_cli(cmd, cwd=ws)
                await environment.upload_dir(ws, "/workspace")
                return result

        host_cwd = getattr(environment, "workspace_dir", None) or getattr(
            environment, "environment_dir", Path.cwd()
        )
        return await self._spawn_cli(cmd, cwd=Path(host_cwd))

    async def _spawn_cli(self, cmd: list[str], cwd: Path) -> dict[str, Any]:
        proc = await asyncio.create_subprocess_exec(
            *cmd,
            cwd=str(cwd),
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
        )
        stdout_b, stderr_b = await proc.communicate()
        stdout_s = stdout_b.decode("utf-8", "replace")
        stderr_s = stderr_b.decode("utf-8", "replace").strip()
        try:
            payload = parse_cortex_cli_json_output(stdout_s)
        except Exception as exc:
            payload = {
                "session_id": None,
                "output_id": None,
                "model_id": self.model_name,
                "answer": stdout_s,
                "tool_calls": [],
                "errors": [f"json_parse_error: {exc}", stderr_s] if stderr_s else [str(exc)],
                "input_tokens": None,
                "output_tokens": None,
                "total_ms": 0,
                "exit_status": "error",
            }
        if proc.returncode != 0 and payload.get("exit_status") != "error":
            payload["exit_status"] = "error"
            if stderr_s:
                payload.setdefault("errors", []).append(stderr_s)
        return payload

    async def _run_container_sse_turn(
        self,
        *,
        instruction: str,
        environment: BaseEnvironment,
        resume_session_id: str | None,
    ) -> dict[str, Any]:
        """Run a full SSE turn against cortex_api while executing every tool inside Harbor."""
        probe = await environment.exec("uname -s && pwd && ls -la /workspace")
        probe_out = (probe.stdout or "") + (probe.stderr or "")
        user_uuid = os.environ.get("CORTEX_BENCH_USER", "harbor-bench-user")
        model_id = self.model_name or os.environ.get("CORTEX_BENCH_MODEL", "bonsai25-uncensored")

        exec_env = {
            "schema_version": 2,
            "profile_digest": "harbor-docker-v2",
            "executor": {
                "kind": "docker_sandbox",
                "os": "linux",
                "distro": "debian",
                "arch": "x86_64",
                "cwd": "/workspace",
                "home": "/root",
                "temp_dir": "/tmp",
                "shell_family": "sh",
                "path_separator": "/",
                "userland": "gnu",
                "package_manager": "apt",
                "available_bins": ["python3", "sh", "grep", "find", "stat", "sort"],
                "permissions_mode": "dangerously_skip_permissions",
            },
            "backend_host": {
                "role": "cortex_api",
                "os": "linux",
                "same_machine_as_executor": False,
                "note": "Harbor isolated Docker sandbox",
            },
        }
        if resume_session_id:
            url = f"{self.api_base}/chats/{resume_session_id}/inputs?chat_origin=cli"
            body = {
                "model_id": model_id,
                "text": instruction,
                "stream": True,
                "execution_environment": exec_env,
            }
        else:
            url = f"{self.api_base}/chats"
            body = {
                "app_id": "cortex",
                "chat_origin": "cli",
                "model_id": model_id,
                "text": (
                    f"[Sandbox probe]\n{probe_out[:800]}\n\n{instruction}"
                    if probe_out.strip()
                    else instruction
                ),
                "stream": True,
                "execution_environment": exec_env,
            }
        headers = {
            "Content-Type": "application/json",
            "Accept": "text/event-stream",
            "x-uuid": user_uuid,
            "x-cortex-tools": "mapped-v3",
        }
        token = os.environ.get("CORTEX_API_BEARER")
        if token:
            headers["Authorization"] = f"Bearer {token}"

        started = time.monotonic()
        ttft_ms: int | None = None
        session_id: str | None = resume_session_id
        output_id: str | None = None
        answer_parts: list[str] = []
        tool_calls: list[dict[str, Any]] = []
        errors: list[str] = []
        tokens_in: int | None = None
        tokens_out: int | None = None

        req = url_request.Request(
            url,
            data=json.dumps(body).encode("utf-8"),
            headers=headers,
            method="POST",
        )
        loop = asyncio.get_running_loop()

        def _open_stream():
            return url_request.urlopen(req, timeout=240)

        try:
            resp = await loop.run_in_executor(None, _open_stream)
        except url_error.HTTPError as exc:
            err_body = exc.read().decode("utf-8", "replace")[:400]
            return {
                "session_id": session_id,
                "output_id": output_id,
                "model_id": model_id,
                "answer": "",
                "tool_calls": [],
                "errors": [f"HTTP {exc.code}: {err_body}"],
                "input_tokens": None,
                "output_tokens": None,
                "total_ms": int((time.monotonic() - started) * 1000.0),
                "ttft_ms": None,
                "exit_status": "error",
            }

        def _next_line() -> bytes:
            return resp.readline()

        current_event = "message"
        data_lines: list[str] = []
        try:
            while True:
                raw_line = await loop.run_in_executor(None, _next_line)
                if not raw_line:
                    break
                line = raw_line.decode("utf-8", "replace").rstrip("\r\n")
                if not line:
                    if data_lines:
                        raw_data = "\n".join(data_lines)
                        data_lines.clear()
                        try:
                            parsed = json.loads(raw_data)
                        except json.JSONDecodeError:
                            parsed = {"raw": raw_data}
                        data = parsed.get("data", parsed) if isinstance(parsed, dict) else {}
                        if isinstance(data, dict):
                            session_id = data.get("session_id") or session_id
                            output_id = data.get("output_id") or output_id
                        if current_event == "token" and isinstance(data, dict):
                            if ttft_ms is None:
                                ttft_ms = int((time.monotonic() - started) * 1000.0)
                            answer_parts.append(str(data.get("text") or ""))
                        elif current_event == "tool_call" and isinstance(data, dict):
                            if ttft_ms is None:
                                ttft_ms = int((time.monotonic() - started) * 1000.0)
                            t_started = time.monotonic()
                            t_name = str(data.get("name") or "")
                            call_id = str(data.get("call_id") or "")
                            t_args = data.get("arguments") or {}
                            obs_text, ok = await _exec_tool_in_environment(
                                environment, t_name, t_args
                            )
                            tool_calls.append(
                                {
                                    "call_id": call_id,
                                    "kind": t_name,
                                    "target": str(
                                        t_args.get("path")
                                        or " ".join(t_args.get("argv") or [])
                                        or t_args.get("command")
                                        or ""
                                    )[:160],
                                    "arguments": t_args,
                                    "status": "ok" if ok else "error",
                                    "observation": obs_text[:1000],
                                    "elapsed_ms": int((time.monotonic() - t_started) * 1000.0),
                                }
                            )
                            if session_id and output_id:
                                await _post_tool_result(
                                    loop=loop,
                                    api_base=self.api_base,
                                    user_uuid=user_uuid,
                                    bearer=token,
                                    session_id=session_id,
                                    output_id=output_id,
                                    call_id=call_id,
                                    tool_name=t_name,
                                    output_text=obs_text,
                                )
                        elif current_event == "error" and isinstance(data, dict):
                            errors.append(
                                f"error_{data.get('error_number', 'unknown')}: "
                                f"{data.get('message', '')}"
                            )
                        elif current_event == "done" and isinstance(data, dict):
                            tok = data.get("tokens") or {}
                            tokens_in = tok.get("input")
                            tokens_out = tok.get("output")
                            break
                    current_event = "message"
                    continue
                if line.startswith("event:"):
                    current_event = line[6:].strip()
                elif line.startswith("data:"):
                    data_lines.append(line[5:].lstrip())
        finally:
            resp.close()

        return {
            "session_id": session_id,
            "output_id": output_id,
            "model_id": model_id,
            "answer": "".join(answer_parts),
            "tool_calls": tool_calls,
            "errors": errors,
            "input_tokens": tokens_in,
            "output_tokens": tokens_out,
            "total_ms": int((time.monotonic() - started) * 1000.0),
            "ttft_ms": ttft_ms,
            "llm_calls": len(tool_calls) + 1,
            "exit_status": "error" if errors else "complete",
        }


async def _post_tool_result(
    *,
    loop: asyncio.AbstractEventLoop,
    api_base: str,
    user_uuid: str,
    bearer: str | None,
    session_id: str,
    output_id: str,
    call_id: str,
    tool_name: str,
    output_text: str,
) -> None:
    headers = {"Content-Type": "application/json", "x-uuid": user_uuid}
    if bearer:
        headers["Authorization"] = f"Bearer {bearer}"
    req = url_request.Request(
        f"{api_base}/chats/{session_id}/outputs/{output_id}/tool-results",
        data=json.dumps(
            {
                "call_id": call_id,
                "name": tool_name,
                "result": {"output": output_text},
            }
        ).encode("utf-8"),
        headers=headers,
        method="POST",
    )

    def _send():
        with url_request.urlopen(req, timeout=30) as r:
            return r.status

    await loop.run_in_executor(None, _send)


async def _exec_tool_in_environment(
    environment: BaseEnvironment,
    tool_name: str,
    args: dict[str, Any],
) -> tuple[str, bool]:
    """Execute one Cortex tool request inside a Harbor BaseEnvironment."""
    if tool_name == "run_command":
        argv = args.get("argv")
        if isinstance(argv, list) and argv:
            cmd = " ".join(shlex.quote(str(x)) for x in argv)
        else:
            cmd = str(args.get("command") or "")
        cwd = str(args.get("cwd") or "/workspace")
        res = await environment.exec(cmd, cwd=cwd, timeout_sec=30)
        combined = (res.stdout or "") + (res.stderr or "")
        if res.return_code == 0:
            return (combined or "(no output)", True)
        return (f"exit={res.return_code}\n{combined}", False)

    if tool_name == "list_directory":
        path = str(args.get("path") or "/workspace")
        res = await environment.exec(f"ls -la {shlex.quote(path)}", cwd="/workspace", timeout_sec=15)
        out = (res.stdout or "") + (res.stderr or "")
        return (out, res.return_code == 0)

    if tool_name == "grep_search":
        query = str(args.get("query") or "")
        paths = [str(p) for p in (args.get("paths") or ["/workspace"])]
        quoted = " ".join(shlex.quote(p) for p in paths)
        res = await environment.exec(
            f"grep -rn {shlex.quote(query)} {quoted}",
            cwd="/workspace",
            timeout_sec=15,
        )
        out = (res.stdout or "") + (res.stderr or "")
        return (out or "No matches found.", res.return_code in (0, 1))

    if tool_name == "view_file":
        path = str(args.get("path") or "")
        start = int(args.get("start_line") or 1)
        end = int(args.get("end_line") or 400)
        py = (
            "import sys; p, s, e = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]); "
            "lines = open(p, 'r', encoding='utf-8', errors='replace').read().splitlines(); "
            "print('\\n'.join(f'{i}: {l}' for i, l in enumerate(lines, 1) if s <= i <= e))"
        )
        res = await environment.exec(
            f"python3 -c {shlex.quote(py)} {shlex.quote(path)} {start} {end}",
            cwd="/workspace",
            timeout_sec=15,
        )
        out = (res.stdout or "") + (res.stderr or "")
        return (out, res.return_code == 0)

    if tool_name == "create_file":
        path = str(args.get("path") or "")
        content = str(args.get("content") or "")
        py = (
            "import os, sys, json; p = sys.argv[1]; c = json.loads(sys.argv[2]); "
            "os.makedirs(os.path.dirname(os.path.abspath(p)), exist_ok=True); "
            "open(p, 'w', encoding='utf-8').write(c); print(f'created {p} ({len(c)} bytes)')"
        )
        res = await environment.exec(
            f"python3 -c {shlex.quote(py)} {shlex.quote(path)} {shlex.quote(json.dumps(content))}",
            cwd="/workspace",
            timeout_sec=15,
        )
        out = (res.stdout or "") + (res.stderr or "")
        return (out, res.return_code == 0)

    if tool_name in ("edit_file", "replace_file_content"):
        path = str(args.get("path") or "")
        old_text = str(args.get("find") if tool_name == "replace_file_content" else (args.get("old_text") or ""))
        new_text = str(args.get("replace") if tool_name == "replace_file_content" else (args.get("new_text") or ""))
        py = (
            "import sys, json; p = sys.argv[1]; old = json.loads(sys.argv[2]); "
            "new = json.loads(sys.argv[3]); "
            "txt = open(p, 'r', encoding='utf-8').read(); "
            "assert old in txt, 'target snippet not found'; "
            "open(p, 'w', encoding='utf-8').write(txt.replace(old, new, 1)); "
            "print(f'edited {p}')"
        )
        res = await environment.exec(
            f"python3 -c {shlex.quote(py)} {shlex.quote(path)} "
            f"{shlex.quote(json.dumps(old_text))} {shlex.quote(json.dumps(new_text))}",
            cwd="/workspace",
            timeout_sec=15,
        )
        out = (res.stdout or "") + (res.stderr or "")
        return (out, res.return_code == 0)

    return (f"unsupported tool {tool_name}", False)
