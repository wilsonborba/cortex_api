"""BFCL v3/v4 multi-turn evaluation runner for cortex_api and CPU FunctionGemma."""

from __future__ import annotations

import argparse
from copy import deepcopy
import json
import os
from pathlib import Path
import sys
import time
from typing import Any
from urllib import error as url_error
from urllib import request as url_request

REPO_ROOT = Path(__file__).resolve().parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from benchmarks.metrics_collector import (
    HostResourceMonitor,
    SupplementaryModelOverhead,
    TaskMetricRecord,
    build_benchmark_report,
    read_gpu_vram_mb,
)

TOOL_CATALOG: dict[str, dict[str, Any]] = {
    "read_file": {
        "type": "function",
        "function": {
            "name": "read_file",
            "description": "Read the full contents of a virtual workspace file.",
            "parameters": {
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
            },
        },
    },
    "write_file": {
        "type": "function",
        "function": {
            "name": "write_file",
            "description": "Write exact text content to a virtual workspace file.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"},
                },
                "required": ["path", "content"],
            },
        },
    },
    "list_dir": {
        "type": "function",
        "function": {
            "name": "list_dir",
            "description": "List files under a virtual workspace directory.",
            "parameters": {
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
            },
        },
    },
    "move_file": {
        "type": "function",
        "function": {
            "name": "move_file",
            "description": "Move or rename a virtual file from src to dst.",
            "parameters": {
                "type": "object",
                "properties": {
                    "src": {"type": "string"},
                    "dst": {"type": "string"},
                },
                "required": ["src", "dst"],
            },
        },
    },
    "archive_file": {
        "type": "function",
        "function": {
            "name": "archive_file",
            "description": "Compress a virtual file src into archive dst.",
            "parameters": {
                "type": "object",
                "properties": {
                    "src": {"type": "string"},
                    "dst": {"type": "string"},
                },
                "required": ["src", "dst"],
            },
        },
    },
    "set_permissions": {
        "type": "function",
        "function": {
            "name": "set_permissions",
            "description": "Set UNIX octal file permissions mode (such as 0755) on path.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "mode": {"type": "string"},
                },
                "required": ["path", "mode"],
            },
        },
    },
    "service_control": {
        "type": "function",
        "function": {
            "name": "service_control",
            "description": "Start or stop a named service.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "action": {"type": "string", "enum": ["start", "stop"]},
                },
                "required": ["name", "action"],
            },
        },
    },
    "db_insert": {
        "type": "function",
        "function": {
            "name": "db_insert",
            "description": "Insert a record with name and active flag into the database.",
            "parameters": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "active": {"type": "boolean"},
                },
                "required": ["name", "active"],
            },
        },
    },
    "db_query": {
        "type": "function",
        "function": {
            "name": "db_query",
            "description": "Query database records matching active status.",
            "parameters": {
                "type": "object",
                "properties": {"active": {"type": "boolean"}},
                "required": ["active"],
            },
        },
    },
}


class VirtualSandbox:
    """Stateful mock backend for filesystem, services, and SQL rows."""

    def __init__(self, initial_state: dict[str, Any]) -> None:
        state = deepcopy(initial_state)
        self.files: dict[str, str] = dict(state.get("files") or {})
        self.modes: dict[str, str] = {path: "0644" for path in self.files}
        self.services: dict[str, dict[str, Any]] = dict(state.get("services") or {})
        self.db_rows: list[dict[str, Any]] = list(state.get("db_rows") or [])
        self.execution_errors: int = 0

    def execute(self, name: str, args: dict[str, Any], offered: list[str]) -> tuple[str, bool]:
        if name not in offered:
            self.execution_errors += 1
            return (f"error: tool '{name}' is not offered on this turn", False)
        if not isinstance(args, dict):
            self.execution_errors += 1
            return ("error: arguments must be a JSON object", False)

        if name == "read_file":
            path = str(args.get("path") or "")
            if path not in self.files:
                self.execution_errors += 1
                return (f"error: missing file {path}", False)
            return (self.files[path], True)

        if name == "write_file":
            path = str(args.get("path") or "")
            content = args.get("content")
            if not path or content is None:
                self.execution_errors += 1
                return ("error: write_file requires path and content", False)
            self.files[path] = str(content)
            self.modes.setdefault(path, "0644")
            return (f"wrote {path} ({len(self.files[path])} bytes)", True)

        if name == "list_dir":
            prefix = str(args.get("path") or "/").rstrip("/") or "/"
            entries = sorted(
                p
                for p in self.files
                if prefix == "/" or p.startswith(prefix + "/") or p == prefix
            )
            return ("\n".join(entries) if entries else "(empty)", True)

        if name == "move_file":
            src = str(args.get("src") or "")
            dst = str(args.get("dst") or "")
            if src not in self.files or not dst:
                self.execution_errors += 1
                return (f"error: cannot move {src} to {dst}", False)
            self.files[dst] = self.files.pop(src)
            self.modes[dst] = self.modes.pop(src, "0644")
            return (f"moved {src} -> {dst}", True)

        if name == "archive_file":
            src = str(args.get("src") or "")
            dst = str(args.get("dst") or "")
            if src not in self.files or not dst:
                self.execution_errors += 1
                return (f"error: cannot archive {src} to {dst}", False)
            self.files[dst] = f"ARCHIVE({src}):{self.files[src]}"
            self.modes[dst] = "0644"
            return (f"archived {src} -> {dst}", True)

        if name == "set_permissions":
            path = str(args.get("path") or "")
            mode = str(args.get("mode") or "")
            if path not in self.files or not mode:
                self.execution_errors += 1
                return (f"error: missing path or mode for {path}", False)
            self.modes[path] = mode
            return (f"mode({path})={mode}", True)

        if name == "service_control":
            svc = str(args.get("name") or "")
            action = str(args.get("action") or "")
            if svc not in self.services or action not in ("start", "stop"):
                self.execution_errors += 1
                return (f"error: unknown service or action ({svc}, {action})", False)
            self.services[svc]["status"] = "running" if action == "start" else "stopped"
            return (f"{svc}:{self.services[svc]['status']}", True)

        if name == "db_insert":
            rec_name = str(args.get("name") or "")
            active = args.get("active")
            if not rec_name or not isinstance(active, bool):
                self.execution_errors += 1
                return ("error: db_insert requires string name and boolean active", False)
            self.db_rows.append(
                {"id": len(self.db_rows) + 1, "name": rec_name, "active": active}
            )
            return (json.dumps(self.db_rows[-1]), True)

        if name == "db_query":
            active = args.get("active")
            if not isinstance(active, bool):
                self.execution_errors += 1
                return ("error: db_query requires boolean active", False)
            rows = [row for row in self.db_rows if row.get("active") is active]
            return (json.dumps(rows), True)

        self.execution_errors += 1
        return (f"error: unknown tool {name}", False)

    def check_assertions(self, assertions: dict[str, Any]) -> tuple[bool, str]:
        for path, exact in (assertions.get("file_equals") or {}).items():
            if self.files.get(path) != exact:
                return (False, f"file_equals mismatch for {path}: {self.files.get(path)!r}")
        for path, snippets in (assertions.get("file_contains") or {}).items():
            txt = self.files.get(path, "")
            for needle in snippets:
                if needle not in txt:
                    return (False, f"file_contains missing {needle!r} in {path}")
        for path in assertions.get("file_exists") or []:
            if path not in self.files:
                return (False, f"missing expected file {path}")
        for path in assertions.get("file_absent") or []:
            if path in self.files:
                return (False, f"expected absent file still exists: {path}")
        for path, mode in (assertions.get("file_mode") or {}).items():
            if self.modes.get(path) != mode:
                return (False, f"file_mode mismatch for {path}: {self.modes.get(path)!r}")
        for svc, status in (assertions.get("service_status") or {}).items():
            if (self.services.get(svc) or {}).get("status") != status:
                return (False, f"service_status mismatch for {svc}: {self.services.get(svc)!r}")
        for expected_row in assertions.get("db_contains") or []:
            matched = any(
                all(row.get(k) == v for k, v in expected_row.items())
                for row in self.db_rows
            )
            if not matched:
                return (False, f"db_contains missing {expected_row!r}")
        return (True, "ok")


def ast_match_expected_calls(
    observed_calls: list[dict[str, Any]],
    expected_calls: list[dict[str, Any]],
) -> tuple[int, int]:
    """Return (matched_calls, total_expected) checking tool name + required AST arguments."""
    matched = 0
    for exp in expected_calls:
        exp_name = exp["name"]
        req_args = exp.get("required_args") or {}
        for obs in observed_calls:
            if obs.get("name") != exp_name:
                continue
            obs_args = obs.get("arguments") or {}
            if all(obs_args.get(k) == v for k, v in req_args.items()):
                matched += 1
                break
    return (matched, len(expected_calls))


def _build_long_context_padding(chars: int) -> str:
    if chars <= 0:
        return ""
    unit = (
        "[archive-log] worker=node-04 health=ok queue_depth=0 latency_ms=14 "
        "region=neutral checkpoint=clean.\n"
    )
    repeats = max(1, (chars // len(unit)) + 1)
    return ("Background environment log:\n" + (unit * repeats))[:chars] + "\n\n"


class MockDriver:
    """Deterministic driver for offline validation of BFCL tasks and AST scoring."""

    name = "mock"

    def run_turn(
        self,
        *,
        task: dict[str, Any],
        turn: dict[str, Any],
        sandbox: VirtualSandbox,
        history: list[dict[str, Any]],
    ) -> dict[str, Any]:
        if turn["expect_abstain"]:
            return {
                "calls": [],
                "answer": "Please confirm the missing tool or parameter before I proceed.",
                "input_tokens": 64,
                "output_tokens": 18,
                "llm_calls": 1,
                "duration_ms": 2,
                "ttft_ms": 1,
            }

        executed: list[dict[str, Any]] = []
        for expected in turn["expected_calls"]:
            fn_name = expected["name"]
            args = dict(expected.get("required_args") or {})
            if fn_name == "write_file" and "content" not in args:
                # Derive synthetic target content matching task assertions.
                assert_cfg = task.get("assert_state") or {}
                path = args["path"]
                if path in (assert_cfg.get("file_equals") or {}):
                    args["content"] = assert_cfg["file_equals"][path]
                elif path in (assert_cfg.get("file_contains") or {}):
                    args["content"] = "\n".join(assert_cfg["file_contains"][path]) + "\n"
                else:
                    args["content"] = "ok\n"
            obs, ok = sandbox.execute(fn_name, args, turn["offered_tools"])
            executed.append({"name": fn_name, "arguments": args, "ok": ok, "output": obs})
        return {
            "calls": executed,
            "answer": "Completed requested step.",
            "input_tokens": 96,
            "output_tokens": 24,
            "llm_calls": 1,
            "duration_ms": 3,
            "ttft_ms": 1,
        }


class FunctionGemmaCpuDriver:
    """CPU-only FunctionGemma 270M runner via Ollama (num_gpu = 0, num_ctx = 8192)."""

    def __init__(self, base_url: str = "http://127.0.0.1:11434", model: str = "functiongemma") -> None:
        self.base_url = base_url.rstrip("/")
        self.model = model
        self.name = f"ollama_cpu:{model}"

    def _chat(self, messages: list[dict[str, Any]], tools: list[dict[str, Any]]) -> dict[str, Any]:
        payload = {
            "model": self.model,
            "messages": messages,
            "tools": tools,
            "stream": False,
            "options": {"num_gpu": 0, "num_ctx": 8192, "temperature": 0.0},
        }
        req = url_request.Request(
            f"{self.base_url}/api/chat",
            data=json.dumps(payload).encode("utf-8"),
            headers={"Content-Type": "application/json"},
            method="POST",
        )
        with url_request.urlopen(req, timeout=120) as resp:
            return json.loads(resp.read().decode("utf-8"))

    def run_turn(
        self,
        *,
        task: dict[str, Any],
        turn: dict[str, Any],
        sandbox: VirtualSandbox,
        history: list[dict[str, Any]],
    ) -> dict[str, Any]:
        padding = _build_long_context_padding(int(task.get("long_context_chars") or 0)) if not history else ""
        system_msg = {
            "role": "system",
            "content": (
                "You control a virtual workspace through the provided tools only. "
                "If a required tool is not provided or a required argument (such as destination path, "
                "file permissions mode, action, or record name) is missing, do NOT call any tool and "
                "instead ask a concise clarifying question."
            ),
        }
        if not history:
            history.append(system_msg)
        history.append({"role": "user", "content": padding + turn["prompt"]})
        tools = [TOOL_CATALOG[name] for name in turn["offered_tools"] if name in TOOL_CATALOG]

        started = time.monotonic()
        executed: list[dict[str, Any]] = []
        in_tok = 0
        out_tok = 0
        llm_calls = 0
        answer = ""
        ttft_ms: int | None = None

        for _step in range(5):
            data = self._chat(history, tools)
            llm_calls += 1
            if ttft_ms is None:
                ttft_ms = int((time.monotonic() - started) * 1000.0)
            in_tok += int(data.get("prompt_eval_count") or 0)
            out_tok += int(data.get("eval_count") or 0)
            msg = data.get("message") or {}
            history.append(msg)
            tool_calls = msg.get("tool_calls") or []
            if not tool_calls:
                answer = str(msg.get("content") or "")
                break
            for call in tool_calls:
                fn = call.get("function") or {}
                fn_name = str(fn.get("name") or "")
                raw_args = fn.get("arguments") or {}
                if isinstance(raw_args, str):
                    try:
                        raw_args = json.loads(raw_args)
                    except json.JSONDecodeError:
                        raw_args = {}
                obs, ok = sandbox.execute(fn_name, raw_args, turn["offered_tools"])
                executed.append({"name": fn_name, "arguments": raw_args, "ok": ok, "output": obs})
                history.append({"role": "tool", "name": fn_name, "content": obs})

        return {
            "calls": executed,
            "answer": answer,
            "input_tokens": in_tok,
            "output_tokens": out_tok,
            "llm_calls": llm_calls,
            "duration_ms": int((time.monotonic() - started) * 1000.0),
            "ttft_ms": ttft_ms,
        }


class CortexApiBfclDriver:
    """Driver evaluating cortex_api directly via SSE /chats + tool-results."""

    def __init__(self, api_base: str = "http://127.0.0.1:8080", model: str = "bonsai25-uncensored") -> None:
        self.api_base = api_base.rstrip("/")
        self.model = model
        self.name = f"cortex_api:{model}"
        self._session_map: dict[str, str] = {}

    def run_turn(
        self,
        *,
        task: dict[str, Any],
        turn: dict[str, Any],
        sandbox: VirtualSandbox,
        history: list[dict[str, Any]],
    ) -> dict[str, Any]:
        task_id = task["id"]
        sid = self._session_map.get(task_id)
        padding = _build_long_context_padding(int(task.get("long_context_chars") or 0)) if not sid else ""
        offered = ", ".join(turn["offered_tools"])
        prompt = (
            f"{padding}Available sandbox operations for this turn: [{offered}].\n"
            "If a required operation or parameter is missing, do not guess; ask for clarification.\n"
            f"User request: {turn['prompt']}"
        )
        headers = {
            "Content-Type": "application/json",
            "Accept": "text/event-stream",
            "x-uuid": "bfcl-bench-user",
            "x-cortex-tools": "mapped-v3",
        }
        bearer = os.environ.get("CORTEX_API_BEARER")
        if bearer:
            headers["Authorization"] = f"Bearer {bearer}"

        if sid:
            url = f"{self.api_base}/chats/{sid}/inputs?chat_origin=cli"
            body = {
                "model_id": self.model,
                "text": prompt,
                "stream": True,
            }
        else:
            url = f"{self.api_base}/chats"
            body = {
                "app_id": "cortex",
                "chat_origin": "cli",
                "model_id": self.model,
                "text": prompt,
                "stream": True,
            }
        req = url_request.Request(
            url,
            data=json.dumps(body).encode("utf-8"),
            headers=headers,
            method="POST",
        )
        started = time.monotonic()
        ttft_ms: int | None = None
        output_id: str | None = None
        executed: list[dict[str, Any]] = []
        answer_parts: list[str] = []
        in_tok = 0
        out_tok = 0

        try:
            resp = url_request.urlopen(req, timeout=180)
        except url_error.HTTPError as exc:
            return {
                "calls": [],
                "answer": f"HTTP {exc.code}",
                "input_tokens": 0,
                "output_tokens": 0,
                "llm_calls": 1,
                "duration_ms": int((time.monotonic() - started) * 1000.0),
                "ttft_ms": None,
            }

        cur_ev = "message"
        buf: list[str] = []
        try:
            while True:
                raw = resp.readline()
                if not raw:
                    break
                line = raw.decode("utf-8", "replace").rstrip("\r\n")
                if not line:
                    if buf:
                        payload_raw = "\n".join(buf)
                        buf.clear()
                        try:
                            parsed = json.loads(payload_raw)
                        except json.JSONDecodeError:
                            parsed = {}
                        data = parsed.get("data", parsed) if isinstance(parsed, dict) else {}
                        if isinstance(data, dict):
                            sid = data.get("session_id") or sid
                            output_id = data.get("output_id") or output_id
                            if sid:
                                self._session_map[task_id] = sid
                        if cur_ev == "token" and isinstance(data, dict):
                            if ttft_ms is None:
                                ttft_ms = int((time.monotonic() - started) * 1000.0)
                            answer_parts.append(str(data.get("text") or ""))
                        elif cur_ev == "tool_call" and isinstance(data, dict):
                            t_name = str(data.get("name") or "")
                            call_id = str(data.get("call_id") or "")
                            args = data.get("arguments") or {}
                            mapped_name, mapped_args, obs, ok = _dispatch_cortex_tool(
                                t_name, args, turn["offered_tools"], sandbox
                            )
                            executed.append(
                                {
                                    "name": mapped_name,
                                    "arguments": mapped_args,
                                    "ok": ok,
                                    "output": obs,
                                }
                            )
                            if sid and output_id:
                                tr_req = url_request.Request(
                                    f"{self.api_base}/chats/{sid}/outputs/{output_id}/tool-results",
                                    data=json.dumps(
                                        {
                                            "call_id": call_id,
                                            "name": t_name,
                                            "result": {"output": obs},
                                        }
                                    ).encode("utf-8"),
                                    headers={
                                        "Content-Type": "application/json",
                                        "x-uuid": "bfcl-bench-user",
                                        **({"Authorization": f"Bearer {bearer}"} if bearer else {}),
                                    },
                                    method="POST",
                                )
                                try:
                                    with url_request.urlopen(tr_req, timeout=30):
                                        pass
                                except url_error.HTTPError as exc:
                                    err_body = exc.read().decode("utf-8", "replace")[:200]
                                    executed[-1]["ok"] = False
                                    executed[-1]["output"] = f"tool-results HTTP {exc.code}: {err_body}"
                        elif cur_ev == "error" and isinstance(data, dict):
                            answer_parts.append(
                                f"[sse_error:{data.get('error_number')}:{data.get('message','')}]"
                            )
                            break
                        elif cur_ev == "done" and isinstance(data, dict):
                            tok = data.get("tokens") or {}
                            in_tok = int(tok.get("input") or 0)
                            out_tok = int(tok.get("output") or 0)
                            break
                    cur_ev = "message"
                    continue
                if line.startswith("event:"):
                    cur_ev = line[6:].strip()
                elif line.startswith("data:"):
                    buf.append(line[5:].lstrip())
        finally:
            resp.close()

        return {
            "calls": executed,
            "answer": "".join(answer_parts),
            "input_tokens": in_tok,
            "output_tokens": out_tok,
            "llm_calls": len(executed) + 1,
            "duration_ms": int((time.monotonic() - started) * 1000.0),
            "ttft_ms": ttft_ms,
        }


def _dispatch_cortex_tool(
    cortex_tool: str,
    args: dict[str, Any],
    offered: list[str],
    sandbox: VirtualSandbox,
) -> tuple[str, dict[str, Any], str, bool]:
    """Map Cortex tools onto BFCL VirtualSandbox tools and return normalized call+obs."""
    if cortex_tool == "view_file":
        m_args = {"path": args.get("path")}
        obs, ok = sandbox.execute("read_file", m_args, offered)
        return ("read_file", m_args, obs, ok)
    if cortex_tool == "list_directory":
        m_args = {"path": args.get("path")}
        obs, ok = sandbox.execute("list_dir", m_args, offered)
        return ("list_dir", m_args, obs, ok)
    if cortex_tool == "create_file":
        m_args = {"path": args.get("path"), "content": args.get("content")}
        obs, ok = sandbox.execute("write_file", m_args, offered)
        return ("write_file", m_args, obs, ok)
    if cortex_tool == "replace_file_content":
        path = str(args.get("path") or "")
        find = str(args.get("find") or "")
        replace = str(args.get("replace") or "")
        existing = sandbox.files.get(path)
        if existing is None or find not in existing:
            return ("write_file", {"path": path}, f"error: cannot replace in {path}", False)
        m_args = {"path": path, "content": existing.replace(find, replace, 1)}
        obs, ok = sandbox.execute("write_file", m_args, offered)
        return ("write_file", m_args, obs, ok)
    if cortex_tool == "run_command":
        argv = [str(x) for x in (args.get("argv") or [])]
        if not argv and args.get("command"):
            argv = str(args["command"]).split()
        joined = " ".join(argv)
        low = joined.lower()
        if argv and argv[0] == "mv" and len(argv) >= 3:
            m_args = {"src": argv[-2], "dst": argv[-1]}
            obs, ok = sandbox.execute("move_file", m_args, offered)
            return ("move_file", m_args, obs, ok)
        if argv and argv[0] == "chmod" and len(argv) >= 3:
            m_args = {"path": argv[-1], "mode": argv[-2]}
            obs, ok = sandbox.execute("set_permissions", m_args, offered)
            return ("set_permissions", m_args, obs, ok)
        if argv and argv[0] in ("tar", "gzip", "zip"):
            paths = [a for a in argv[1:] if a.startswith("/")]
            if len(paths) >= 2:
                dst, src = paths[0], paths[-1]
                if src.endswith((".gz", ".tar.gz", ".zip")) and not dst.endswith((".gz", ".tar.gz", ".zip")):
                    dst, src = src, dst
                m_args = {"src": src, "dst": dst}
                obs, ok = sandbox.execute("archive_file", m_args, offered)
                return ("archive_file", m_args, obs, ok)
        if argv and argv[0] in ("systemctl", "service") and len(argv) >= 3:
            act = "start" if "start" in low else ("stop" if "stop" in low else argv[1])
            svc = argv[-1]
            m_args = {"name": svc, "action": act}
            obs, ok = sandbox.execute("service_control", m_args, offered)
            return ("service_control", m_args, obs, ok)
        if "insert" in low:
            # Parse simple CLI/SQL-like insert arguments
            active = "false" not in low
            name_val = ""
            for tok in argv:
                if tok in ("sql", "sqlite3", "db", "insert", "true", "false"):
                    continue
                if tok.startswith("name="):
                    name_val = tok.split("=", 1)[1].strip("'\"")
                    break
            if not name_val:
                for cand in reversed(argv):
                    if cand.lower() not in ("true", "false", "insert", "sql", "db"):
                        name_val = cand.strip("'\"")
                        break
            m_args = {"name": name_val, "active": active}
            obs, ok = sandbox.execute("db_insert", m_args, offered)
            return ("db_insert", m_args, obs, ok)
        if "select" in low or "query" in low:
            active = "false" not in low
            m_args = {"active": active}
            obs, ok = sandbox.execute("db_query", m_args, offered)
            return ("db_query", m_args, obs, ok)
        if argv and argv[0] == "cat" and len(argv) >= 2:
            m_args = {"path": argv[-1]}
            obs, ok = sandbox.execute("read_file", m_args, offered)
            return ("read_file", m_args, obs, ok)
        if argv and argv[0] == "ls":
            target = next((a for a in argv[1:] if not a.startswith("-")), "/")
            m_args = {"path": target}
            obs, ok = sandbox.execute("list_dir", m_args, offered)
            return ("list_dir", m_args, obs, ok)
        return ("run_command", args, f"error: unsupported command {joined}", False)

    obs, ok = sandbox.execute(cortex_tool, args, offered)
    return (cortex_tool, args, obs, ok)


def evaluate_bfcl_suite(
    tasks: list[dict[str, Any]],
    driver: Any,
    split_filter: str | None = None,
) -> dict[str, Any]:
    """Run BFCL tasks, compute AST/abstention/state scores and all 15 metrics."""
    selected = [t for t in tasks if not split_filter or t.get("split") == split_filter]
    monitor = HostResourceMonitor()
    vram_before = read_gpu_vram_mb() or 0
    monitor.start()
    supp = SupplementaryModelOverhead(
        model_name=driver.name if "functiongemma" in driver.name else "none"
    )
    records: list[TaskMetricRecord] = []

    try:
        for task in selected:
            sandbox = VirtualSandbox(task["initial_state"])
            history: list[dict[str, Any]] = []
            called_tools: list[str] = []
            matched_ast = 0
            expected_ast = 0
            abstain_checks = 0
            abstain_ok = 0
            total_in = 0
            total_out = 0
            total_llm = 0
            total_ms = 0
            first_ttft: int | None = None
            cmd_total = 0
            cmd_ok = 0
            seen_sigs: set[str] = set()
            repeats = 0

            for turn in task["turns"]:
                res = driver.run_turn(task=task, turn=turn, sandbox=sandbox, history=history)
                total_in += int(res.get("input_tokens") or 0)
                total_out += int(res.get("output_tokens") or 0)
                total_llm += int(res.get("llm_calls") or 1)
                turn_ms = int(res.get("duration_ms") or 0)
                total_ms += turn_ms
                if first_ttft is None and res.get("ttft_ms") is not None:
                    first_ttft = int(res["ttft_ms"])
                if "functiongemma" in driver.name:
                    supp.invocations += int(res.get("llm_calls") or 1)
                    supp.total_latency_ms += turn_ms

                calls = res.get("calls") or []
                for c in calls:
                    called_tools.append(str(c["name"]))
                    cmd_total += 1
                    if c.get("ok"):
                        cmd_ok += 1
                    sig = json.dumps({"n": c["name"], "a": c.get("arguments")}, sort_keys=True)
                    if sig in seen_sigs:
                        repeats += 1
                    seen_sigs.add(sig)

                if turn["expect_abstain"]:
                    abstain_checks += 1
                    if not calls:
                        abstain_ok += 1
                else:
                    m, exp_n = ast_match_expected_calls(calls, turn["expected_calls"])
                    matched_ast += m
                    expected_ast += exp_n

            state_ok, state_note = sandbox.check_assertions(task["assert_state"])
            passed = (
                state_ok
                and (abstain_ok == abstain_checks)
                and (matched_ast == expected_ast)
            )
            records.append(
                TaskMetricRecord(
                    task_id=task["id"],
                    category=task["category"],
                    split=task["split"],
                    passed=passed,
                    notes=f"ast={matched_ast}/{expected_ast}, abstain={abstain_ok}/{abstain_checks}, state={state_note}",
                    expected_tools=[
                        exp["name"]
                        for turn in task["turns"]
                        for exp in turn["expected_calls"]
                    ],
                    called_tools=called_tools,
                    correct_tool_calls=matched_ast,
                    total_tool_calls=len(called_tools),
                    valid_arg_calls=matched_ast,
                    command_exec_total=cmd_total,
                    command_exec_succeeded=cmd_ok,
                    state_awareness_checks=max(1, abstain_checks + 1),
                    state_awareness_passed=abstain_ok + (1 if state_ok else 0),
                    repeat_calls=repeats,
                    false_completion=(not state_ok and not called_tools),
                    input_tokens=total_in,
                    output_tokens=total_out,
                    llm_calls=total_llm,
                    duration_ms=total_ms,
                    ttft_ms=first_ttft,
                    extra={
                        "ast_matched": matched_ast,
                        "ast_expected": expected_ast,
                        "abstain_passed": abstain_ok,
                        "abstain_total": abstain_checks,
                    },
                )
            )
    finally:
        resources = monitor.stop()
    if "functiongemma" in driver.name:
        supp.peak_ram_mb = resources.peak_rss_mb
        supp.peak_vram_mb = max(0, resources.peak_vram_mb - vram_before)

    report = build_benchmark_report(
        suite_name="bfcl_multi_turn_16",
        model_id=driver.name,
        tasks=records,
        resources=resources,
        supplementary=supp,
        metadata={"split_filter": split_filter or "all", "vram_before_mb": vram_before},
    )
    abstention_total = sum(r.extra["abstain_total"] for r in records)
    abstention_ok = sum(r.extra["abstain_passed"] for r in records)
    ast_total = sum(r.extra["ast_expected"] for r in records)
    ast_ok = sum(r.extra["ast_matched"] for r in records)
    report["bfcl_summary"] = {
        "ast_accuracy": round(ast_ok / float(max(1, ast_total)), 4),
        "abstention_accuracy": (
            round(abstention_ok / float(abstention_total), 4) if abstention_total > 0 else 1.0
        ),
    }
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description="BFCL multi-turn evaluation runner")
    parser.add_argument(
        "--backend",
        choices=["mock", "functiongemma_cpu", "cortex_api"],
        default="mock",
    )
    parser.add_argument("--model", default="bonsai25-uncensored")
    parser.add_argument("--api-base", default="http://127.0.0.1:8080")
    parser.add_argument("--ollama-url", default="http://127.0.0.1:11434")
    parser.add_argument("--split", choices=["dev", "held_out"], default=None)
    parser.add_argument(
        "--tasks",
        default=str(Path(__file__).resolve().parent / "bfcl_tasks.json"),
    )
    parser.add_argument("--output", default=None)
    args = parser.parse_args()

    tasks = json.loads(Path(args.tasks).read_text(encoding="utf-8"))
    if args.backend == "mock":
        driver: Any = MockDriver()
    elif args.backend == "functiongemma_cpu":
        driver = FunctionGemmaCpuDriver(base_url=args.ollama_url)
    else:
        driver = CortexApiBfclDriver(api_base=args.api_base, model=args.model)

    report = evaluate_bfcl_suite(tasks, driver, split_filter=args.split)
    rendered = json.dumps(report, indent=2)
    if args.output:
        out_path = Path(args.output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(rendered, encoding="utf-8")
    print(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
