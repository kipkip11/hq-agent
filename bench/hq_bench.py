#!/usr/bin/env python3
"""HQ-Bench v1.0 — Automated Live End-to-End Benchmark for HQ Agent v7.2 Super-Agent.

Runs 5 real ACP JSON-RPC tasks against the installed `hq-agent` binary and verifies
ground-truth outcomes independently (zero self-grading):
  B1: Fast-Path Greeting Latency & 0-Tool Economy
  B2: Codebase Exact Inspection (version verification via real read tool)
  B3: Autonomous Bugfix + Independent Pytest Verification
  B4: Supreme Fleet Commander (live Hub Gateway health + online machines)
  B5: Omni-Command Office Generation (real .xlsx file via Gateway Omni Engine)
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, asdict
from pathlib import Path
from typing import Any

HQ_BIN = Path.home() / ".agent-command" / "bin" / "hq-agent"
REPO_ROOT = Path("/Users/hoangquoc/Development/hq_agent")
REPORT_MD = REPO_ROOT / "bench" / "hq_bench_report.md"
REPORT_JSON = REPO_ROOT / "bench" / "hq_bench_report.json"


@dataclass
class BenchResult:
    id: str
    title: str
    passed: bool
    elapsed_ms: int
    tool_calls: int
    detail: str


class AcpSession:
    def __init__(self, cwd: str) -> None:
        self.cwd = cwd
        self.proc = subprocess.Popen(
            [str(HQ_BIN)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self._id = 0
        self._rpc("initialize", {"protocolVersion": 1, "clientCapabilities": {}})
        res, _, _ = self._rpc("session/new", {"cwd": cwd, "mcpServers": []})
        self.session_id = res["result"]["sessionId"]

    def _rpc(self, method: str, params: dict[str, Any], timeout: float = 90.0) -> tuple[dict[str, Any], str, list[str]]:
        self._id += 1
        req_id = self._id
        assert self.proc.stdin is not None and self.proc.stdout is not None
        self.proc.stdin.write(
            json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}) + "\n"
        )
        self.proc.stdin.flush()
        chunks: list[str] = []
        tools: list[str] = []
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            line = self.proc.stdout.readline()
            if not line:
                raise RuntimeError("Unexpected EOF from hq-agent")
            msg = json.loads(line)
            if msg.get("id") == req_id:
                return msg, "".join(chunks), tools
            # Auto-approve permission requests inside controlled sandbox bench
            if msg.get("method") == "session/request_permission" and msg.get("id") is not None:
                opts = (msg.get("params") or {}).get("options") or []
                opt_id = opts[0]["optionId"] if opts else "allow_once"
                self.proc.stdin.write(
                    json.dumps({
                        "jsonrpc": "2.0",
                        "id": msg["id"],
                        "result": {"outcome": {"outcome": "selected", "optionId": opt_id}},
                    }) + "\n"
                )
                self.proc.stdin.flush()
                continue
            upd = (msg.get("params") or {}).get("update") or {}
            if upd.get("sessionUpdate") == "agent_message_chunk":
                chunks.append((upd.get("content") or {}).get("text", ""))
            elif upd.get("sessionUpdate") == "tool_call":
                tools.append(str(upd.get("title") or ""))
        raise TimeoutError(f"Timed out waiting for {method}")

    def prompt(self, text: str, timeout: float = 90.0) -> tuple[str, list[str], int]:
        t0 = time.perf_counter()
        _, reply, tools = self._rpc(
            "session/prompt",
            {"sessionId": self.session_id, "prompt": [{"type": "text", "text": text}]},
            timeout=timeout,
        )
        return reply.strip(), tools, int((time.perf_counter() - t0) * 1000)

    def close(self) -> None:
        try:
            self.proc.terminate()
            self.proc.wait(timeout=3)
        except Exception:
            self.proc.kill()


def run_b1_fast_path() -> BenchResult:
    s = AcpSession(str(REPO_ROOT))
    try:
        reply, tools, ms = s.prompt("hi", timeout=30.0)
        ok = len(tools) == 0 and len(reply) > 0 and ms < 15_000
        return BenchResult(
            "B1",
            "Fast-Path Greeting (0 tools)",
            ok,
            ms,
            len(tools),
            f"reply={reply[:70]!r}",
        )
    finally:
        s.close()


def run_b2_codebase_inspection() -> BenchResult:
    s = AcpSession(str(REPO_ROOT))
    try:
        reply, tools, ms = s.prompt(
            "Đọc file Cargo.toml trong thư mục hiện tại và cho biết chính xác số version của package hq-agent.",
            timeout=75.0,
        )
        ok = "7.2.0" in reply and len(tools) >= 1
        return BenchResult(
            "B2",
            "Exact Codebase Inspection",
            ok,
            ms,
            len(tools),
            f"found_7.2.0={'7.2.0' in reply}, tools={tools[:3]}",
        )
    finally:
        s.close()


def run_b3_autonomous_bugfix() -> BenchResult:
    tmp = Path(tempfile.mkdtemp(prefix="hq_bench_b3_"))
    try:
        (tmp / "pricing.py").write_text(
            "def apply_discount(price: float, percent: float) -> float:\n"
            "    # BUG: adds discount instead of subtracting!\n"
            "    return round(price * (1.0 + percent / 100.0), 2)\n",
            encoding="utf-8",
        )
        (tmp / "test_pricing.py").write_text(
            "from pricing import apply_discount\n\n"
            "def test_discount_10_percent():\n"
            "    assert apply_discount(100.0, 10.0) == 90.0\n\n"
            "def test_discount_25_percent():\n"
            "    assert apply_discount(200.0, 25.0) == 150.0\n",
            encoding="utf-8",
        )
        s = AcpSession(str(tmp))
        try:
            reply, tools, ms = s.prompt(
                "Hãy tìm và sửa lỗi trong pricing.py để test_pricing.py pass hoàn toàn, sau đó chạy pytest xác minh.",
                timeout=75.0,
            )
        finally:
            s.close()
        # Independent ground-truth verification!
        py_bin = "/Users/hoangquoc/Development/agent_command_ios/gateway/.venv/bin/pytest"
        chk = subprocess.run([py_bin, "-q"], cwd=str(tmp), capture_output=True, text=True)
        ok = chk.returncode == 0
        return BenchResult(
            "B3",
            "Autonomous Bugfix + Independent Pytest",
            ok,
            ms,
            len(tools),
            f"independent_pytest_rc={chk.returncode} ({chk.stdout.strip()})",
        )
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def run_b4_fleet_commander() -> BenchResult:
    s = AcpSession(str(REPO_ROOT))
    try:
        reply, tools, ms = s.prompt(
            "Dùng công cụ fleet_control kiểm tra health của Hub Gateway và liệt kê các máy trong fleet hiện tại.",
            timeout=60.0,
        )
        used_fleet = any("Fleet" in t for t in tools)
        ok = used_fleet and ("2.31.0" in reply or "ADMIN-PC" in reply or "ONLINE" in reply.upper())
        return BenchResult(
            "B4",
            "Supreme Fleet Commander (Hub + Windows)",
            ok,
            ms,
            len(tools),
            f"used_fleet={used_fleet}, tools={tools[:4]}",
        )
    finally:
        s.close()


def run_b5_omni_office() -> BenchResult:
    candidate_dirs = [
        Path.home() / ".agent-command" / "reports",
        Path.home() / "Documents" / "HQ_Reports",
    ]
    def _scan_xlsx() -> set[Path]:
        found: set[Path] = set()
        for d in candidate_dirs:
            if d.is_dir():
                found.update(d.glob("*.xlsx"))
        return found

    before = _scan_xlsx()
    s = AcpSession(str(REPO_ROOT))
    try:
        reply, tools, ms = s.prompt(
            "Dùng fleet_control(action='omni_run', mode='dry-run') để tạo báo cáo Excel doanh thu mẫu Q2 2027.",
            timeout=75.0,
        )
        after = _scan_xlsx()
        new_files = sorted(after - before, key=lambda p: p.stat().st_mtime, reverse=True)
        used_omni = any("omni_run" in t for t in tools)
        valid_xlsx = False
        fname = "(none)"
        size_bytes = 0
        if new_files:
            top = new_files[0]
            fname = top.name
            size_bytes = top.stat().st_size
            valid_xlsx = size_bytes > 2000 and top.read_bytes()[:4] == b"PK\x03\x04"
        ok = used_omni and valid_xlsx
        return BenchResult(
            "B5",
            "Omni-Command Excel Report via Gateway",
            ok,
            ms,
            len(tools),
            f"new_xlsx={fname} ({size_bytes}B), used_omni={used_omni}, tools={tools[:3]}",
        )
    finally:
        s.close()


def main() -> int:
    ver = subprocess.check_output([str(HQ_BIN), "--version"], text=True).strip()
    print(f"Running HQ-Bench v1.0 against {ver} ...")
    results: list[BenchResult] = []
    for fn in (
        run_b1_fast_path,
        run_b2_codebase_inspection,
        run_b3_autonomous_bugfix,
        run_b4_fleet_commander,
        run_b5_omni_office,
    ):
        try:
            r = fn()
        except Exception as exc:
            r = BenchResult(fn.__name__, fn.__name__, False, 0, 0, f"EXCEPTION: {exc}")
        status = "PASS" if r.passed else "FAIL"
        print(f"  [{status}] {r.id} {r.title} ({r.elapsed_ms}ms, {r.tool_calls} tools) -> {r.detail}")
        results.append(r)

    passed = sum(1 for r in results if r.passed)
    total = len(results)
    payload = {
        "binary": str(HQ_BIN),
        "version": ver,
        "passed": passed,
        "total": total,
        "pass_rate_pct": round(100.0 * passed / max(1, total), 1),
        "results": [asdict(r) for r in results],
    }
    REPORT_JSON.parent.mkdir(parents=True, exist_ok=True)
    REPORT_JSON.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    md = [
        f"# HQ-Bench v1.0 Scorecard — `{ver}`",
        "",
        f"- **Score:** **{passed}/{total} PASS ({payload['pass_rate_pct']}%)**",
        f"- **Binary:** `{HQ_BIN}`",
        "",
        "| ID | Bài kiểm thử | Kết quả | Thời gian | Tool calls | Chi tiết xác minh |",
        "| :--- | :--- | :---: | ---: | ---: | :--- |",
    ]
    for r in results:
        clean_detail = " ".join(r.detail.split())
        md.append(
            f"| {r.id} | {r.title} | **{'PASS' if r.passed else 'FAIL'}** | {r.elapsed_ms} ms | {r.tool_calls} | {clean_detail} |"
        )
    REPORT_MD.write_text("\n".join(md) + "\n", encoding="utf-8")
    print(f"\nScore: {passed}/{total} ({payload['pass_rate_pct']}%) -> {REPORT_MD}")
    return 0 if passed == total else 1


if __name__ == "__main__":
    raise SystemExit(main())
