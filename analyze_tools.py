#!/usr/bin/env python3
"""Drill into tool-call cost, wall-clock duration, and CI/build-log waste.

Scans Claude Code (.jsonl, including nested subagents) and Codex
(.jsonl/.jsonl.zst) for sessions >= --min-cost on the local host, scales
per-turn token weights to each session's exact ccusage USD total, and reports:
  - Spend, wall-clock duration, call count, and result bytes by category
  - Top individual tool calls by direct turn cost
  - Top individual tool calls by context bloat (result bytes)
  - Top CI-polling / build-log sessions
"""

import argparse
import datetime as dt
import json
import os
import re
import subprocess
import sys
from collections import defaultdict

sys.path.insert(0, os.path.dirname(__file__))
import token_cost as tc

HOME = os.path.expanduser("~")

CI_POLL_RE = re.compile(
    r"(?:"
    r"\bgh\s+run\s+(?:watch|list)\b|"
    r"\bgh\s+pr\s+checks\b|"
    r"\bgh\s+event\s+listen\b|"
    r"\bgh\s+api\b[^\n]*(?:actions/runs|check-runs|check-suites|commits/[^\s]+/status|statuses)|"
    r"\bgh\s+run\s+view\b(?![^\n]*--log)|"
    r"\b(?:sleep\s+\d+.*gh\s+|while\b.*gh\s+(?:run|pr\s+checks))|"
    r"\bmanage_task\b"
    r")",
    re.IGNORECASE,
)

CI_LOG_RE = re.compile(
    r"(?:"
    r"\bgh\s+run\s+view\b[^\n]*--log|"
    r"\bgh\s+api\b[^\n]*/logs\b|"
    r"\b(?:cat|head|tail|grep|rg|less|sed|awk)\b[^\n]*\.log\b|"
    r"\bdocker\s+(?:logs|compose\s+logs)\b|"
    r"\badb\s+logcat\b|"
    r"\bxcrun\s+simctl\s+spawn\b[^\n]*log\b"
    r")",
    re.IGNORECASE,
)

BUILD_TEST_RE = re.compile(
    r"(?:"
    r"\b(?:xcodebuild|gradle|\./gradlew|cargo\s+(?:build|test|check|clippy|nextest))\b|"
    r"\b(?:pnpm|npm|yarn|bun)\s+(?:run\s+)?(?:build|test|lint|typecheck|check|verify)\b|"
    r"\b(?:vitest|jest|pytest|go\s+test|swift\s+(?:build|test)|turbo\s+run|tsc|eslint|biome)\b|"
    r"\bdocker\s+(?:build|compose\s+build)\b"
    r")",
    re.IGNORECASE,
)

GIT_PR_RE = re.compile(
    r"\b(?:git\s+(?:status|diff|log|fetch|rebase|push|pull|commit|add|restore|checkout|switch|branch|worktree|merge|stash|show|reset)|gh\s+pr\s+(?:create|merge|view|diff|edit|comment|list|ready|close)|gh\s+issue)\b",
    re.IGNORECASE,
)

FILE_SHELL_RE = re.compile(
    r"^\s*(?:cat|head|tail|sed|awk|rg|grep|find|ls|wc|stat|file|tree|nl|bat)\b",
    re.IGNORECASE,
)


def parse_ts(s):
    if not s or not isinstance(s, str):
        return None
    try:
        return dt.datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp()
    except ValueError:
        return None


def classify_bash(cmd):
    if not cmd:
        return "other_shell"
    if CI_POLL_RE.search(cmd):
        return "ci_polling"
    if CI_LOG_RE.search(cmd):
        return "ci_log_reading"
    if BUILD_TEST_RE.search(cmd):
        return "build_and_test"
    if re.search(r"^\s*sleep\s+\d+", cmd):
        return "sleep_wait"
    if GIT_PR_RE.search(cmd):
        return "git_and_pr"
    if FILE_SHELL_RE.search(cmd):
        return "file_read_search"
    return "other_shell"


def classify_claude_tool(name, inp):
    if name == "Bash":
        cmd = (inp or {}).get("command", "") if isinstance(inp, dict) else ""
        return classify_bash(cmd), cmd
    if name in ("Read", "Glob", "Grep", "LS", "WebFetch", "WebSearch"):
        hint = ""
        if isinstance(inp, dict):
            hint = str(inp.get("file_path") or inp.get("pattern") or inp.get("url") or inp.get("query") or "")
        return "file_read_search", f"{name}: {hint}"
    if name in ("Edit", "MultiEdit", "Write", "NotebookEdit"):
        hint = str((inp or {}).get("file_path") or "") if isinstance(inp, dict) else ""
        return "file_edit_write", f"{name}: {hint}"
    if name in ("Task", "Agent", "Skill", "TaskOutput", "TaskStop"):
        hint = ""
        if isinstance(inp, dict):
            hint = str(inp.get("description") or inp.get("subagent_type") or inp.get("skill") or "")
        return "subagent_and_skill", f"{name}: {hint}"
    if name.startswith("mcp__"):
        return "mcp_tools", name
    return "other_tool", name


def classify_codex_tool(name, raw):
    if name in ("shell", "shell_command", "exec", "exec_command", "local_shell"):
        cmd = raw
        try:
            obj = json.loads(raw)
            if isinstance(obj, dict):
                cmd = obj.get("cmd") or obj.get("command") or obj.get("script") or raw
                if isinstance(cmd, list):
                    cmd = " ".join(str(x) for x in cmd)
        except (ValueError, TypeError):
            pass
        s = str(cmd)
        if "view_image" in s or "generated_images" in s or ("screenshot" in s.lower() and (".png" in s.lower() or "sharp" in s.lower())):
            return "images_and_screenshots", s
        return classify_bash(s), s
    if name in ("apply_patch", "edit", "write"):
        return "file_edit_write", f"{name}: {str(raw)[:120]}"
    if name in ("spawn_agent", "wait_agent", "send_input", "close_agent"):
        return "subagent_and_skill", f"{name}: {str(raw)[:120]}"
    if name in ("view_image",):
        return "images_and_screenshots", name
    if name in ("read_file", "search"):
        return "file_read_search", name
    return "other_tool", f"{name}: {str(raw)[:100]}"


def find_zstd():
    for cand in ("/opt/homebrew/bin/zstd", "/usr/local/bin/zstd", "zstd"):
        try:
            if subprocess.run([cand, "--version"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0:
                return cand
        except OSError:
            continue
    return None


def open_lines(fp, zstd_bin):
    if fp.endswith(".zst"):
        if not zstd_bin:
            return
        proc = subprocess.Popen([zstd_bin, "-dc", fp], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, errors="replace")
        try:
            for line in proc.stdout:
                yield line
        finally:
            proc.stdout.close()
            proc.wait()
    else:
        with open(fp, "r", errors="replace") as f:
            for line in f:
                yield line


def build_claude_files(root):
    by_sid = defaultdict(list)
    if not os.path.isdir(root):
        return by_sid
    for dp, _dn, fns in os.walk(root):
        parts = os.path.relpath(dp, root).split(os.sep)
        for fn in fns:
            if not fn.endswith(".jsonl"):
                continue
            fp = os.path.join(dp, fn)
            if len(parts) >= 2 and "subagents" in parts:
                by_sid[parts[1]].append(fp)
            else:
                by_sid[fn[:-6]].append(fp)
    return by_sid


def active_seconds_merged(timestamps, max_gap=900):
    if not timestamps:
        return 0.0
    timestamps.sort()
    total = 0.0
    prev = timestamps[0]
    for cur in timestamps[1:]:
        if 0 < cur - prev <= max_gap:
            total += cur - prev
        prev = cur
    return total


def scan_claude_session(files):
    """Merge streaming assistant lines by message.id so thinking+tool_use share usage."""
    turns = []
    turn_by_mid = {}
    pending = {}
    all_timestamps = []

    for fp in files:
        try:
            with open(fp, "r", errors="replace") as f:
                for line in f:
                    if not line.strip():
                        continue
                    try:
                        obj = json.loads(line)
                    except ValueError:
                        continue
                    ts = parse_ts(obj.get("timestamp"))
                    if ts is not None:
                        all_timestamps.append(ts)
                    t = obj.get("type")
                    msg = obj.get("message") or {}
                    content = msg.get("content")
                    if t == "assistant":
                        mid = msg.get("id")
                        usage = msg.get("usage")
                        new_tools = []
                        if isinstance(content, list):
                            for b in content:
                                if isinstance(b, dict) and b.get("type") == "tool_use":
                                    cat, snip = classify_claude_tool(b.get("name", ""), b.get("input"))
                                    new_tools.append({
                                        "id": b.get("id"),
                                        "name": b.get("name", ""),
                                        "cat": cat,
                                        "snip": " ".join(snip.split())[:140],
                                        "dur": 0.0,
                                        "res_bytes": 0,
                                    })
                        w = 0.0
                        if usage:
                            w = tc.token_weight({
                                "input": usage.get("input_tokens") or 0,
                                "output": (usage.get("output_tokens") or 0) + ((usage.get("output_tokens_details") or {}).get("thinking_tokens") or 0),
                                "cache_write": usage.get("cache_creation_input_tokens") or 0,
                                "cache_read": usage.get("cache_read_input_tokens") or 0,
                            })
                        if mid and mid in turn_by_mid:
                            rec = turn_by_mid[mid]
                            if w > rec["w"]:
                                rec["w"] = w
                            rec["tools"].extend(new_tools)
                        elif w > 0 or new_tools:
                            rec = {"w": w, "tools": new_tools}
                            turns.append(rec)
                            if mid:
                                turn_by_mid[mid] = rec
                        for tool in new_tools:
                            if tool["id"]:
                                pending[tool["id"]] = (ts, tool)
                    elif t == "user" and isinstance(content, list):
                        for b in content:
                            if isinstance(b, dict) and b.get("type") == "tool_result":
                                tid = b.get("tool_use_id")
                                if tid in pending:
                                    t0, tool = pending.pop(tid)
                                    rc = b.get("content")
                                    tool["res_bytes"] += len(rc) if isinstance(rc, str) else len(json.dumps(rc)) if rc is not None else 0
                                    if ts is not None and t0 is not None and 0 <= ts - t0 <= 1800:
                                        tool["dur"] = ts - t0
        except OSError:
            continue

    return turns, active_seconds_merged(all_timestamps)


def scan_codex_session(fp, zstd_bin):
    turns = []
    pending = {}
    turn_tools = []
    prev_total = None
    all_timestamps = []

    for line in open_lines(fp, zstd_bin):
        if not line.strip():
            continue
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        ts = parse_ts(obj.get("timestamp"))
        if ts is not None:
            all_timestamps.append(ts)
        t = obj.get("type")
        p = obj.get("payload") or {}
        if t == "response_item":
            pt = p.get("type")
            if pt in ("function_call", "custom_tool_call", "local_shell_call"):
                raw = p.get("arguments") or p.get("input") or ""
                if not raw and isinstance(p.get("action"), dict):
                    raw = json.dumps(p["action"])
                cat, snip = classify_codex_tool(p.get("name") or pt, raw if isinstance(raw, str) else json.dumps(raw))
                tool = {
                    "id": p.get("call_id"),
                    "name": p.get("name") or pt,
                    "cat": cat,
                    "snip": " ".join(snip.split())[:140],
                    "dur": 0.0,
                    "res_bytes": 0,
                }
                turn_tools.append(tool)
                if tool["id"]:
                    pending[tool["id"]] = (ts, tool)
            elif pt in ("function_call_output", "custom_tool_call_output"):
                cid = p.get("call_id")
                if cid in pending:
                    t0, tool = pending.pop(cid)
                    out = p.get("output")
                    tool["res_bytes"] += len(out) if isinstance(out, str) else len(json.dumps(out)) if out is not None else 0
                    if ts is not None and t0 is not None and 0 <= ts - t0 <= 1800:
                        tool["dur"] = ts - t0
        elif t == "event_msg" and p.get("type") == "token_count":
            info = p.get("info") or {}
            last = info.get("last_token_usage")
            tot = info.get("total_token_usage")
            delta = None
            if last:
                delta = last
                if tot:
                    prev_total = tot
            elif tot:
                if prev_total:
                    delta = {k: max(0, (tot.get(k) or 0) - (prev_total.get(k) or 0)) for k in ("input_tokens", "cached_input_tokens", "cache_write_input_tokens", "output_tokens", "reasoning_output_tokens")}
                else:
                    delta = tot
                prev_total = tot
            if delta:
                cr = delta.get("cached_input_tokens") or 0
                cw = delta.get("cache_write_input_tokens") or 0
                raw_inp = delta.get("input_tokens") or 0
                inp = max(0, raw_inp - cr - cw) if raw_inp >= cr else raw_inp
                w = tc.token_weight({
                    "input": inp,
                    "output": (delta.get("output_tokens") or 0) + (delta.get("reasoning_output_tokens") or 0),
                    "cache_write": cw,
                    "cache_read": cr,
                })
                turns.append({"w": w, "tools": turn_tools})
                turn_tools = []
    if turn_tools:
        turns.append({"w": 0.0, "tools": turn_tools})
    return turns, active_seconds_merged(all_timestamps)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ccusage", required=True, help="Path to ccusage session --json report")
    ap.add_argument("--meta", required=True, help="Path to collect_meta.py JSON output")
    ap.add_argument("--manifest", default=tc.default_manifest_path())
    ap.add_argument("--min-cost", type=float, default=25.0)
    ap.add_argument("--max-sessions", type=int, default=400)
    ap.add_argument("--format", choices=("table", "json"), default="table")
    args = ap.parse_args()

    cc = json.load(open(args.ccusage))
    meta = json.load(open(args.meta))
    manifest = tc.Manifest(args.manifest)
    manifest.add_discovered_remotes(meta.get("git_remotes"))
    zstd_bin = find_zstd()

    claude_root = os.path.join(os.environ.get("CLAUDE_CONFIG_DIR", os.path.join(HOME, ".claude")), "projects")
    codex_home = os.environ.get("CODEX_HOME", os.path.join(HOME, ".codex"))
    claude_files = build_claude_files(claude_root)

    targets = [
        r for r in cc["session"]
        if r["agent"] in ("claude", "codex") and float(r.get("totalCost") or 0) >= args.min_cost
    ]
    targets.sort(key=lambda r: -float(r.get("totalCost") or 0))
    targets = targets[: args.max_sessions]

    total_pool = sum(float(r.get("totalCost") or 0) for r in cc["session"] if r["agent"] in ("claude", "codex"))
    scanned_cost = 0.0
    total_active_secs = 0.0

    cat_stats = defaultdict(lambda: {"cost": 0.0, "calls": 0.0, "dur": 0.0, "res_bytes": 0})
    top_calls = []
    top_bloat = []
    session_waste = []

    for r in targets:
        ag = r["agent"]
        cost = float(r.get("totalCost") or 0)
        csid = tc.canonical_session_id(ag, r["period"])
        if ag == "claude":
            files = claude_files.get(csid)
            if not files:
                continue
            turns, active_s = scan_claude_session(files)
            tgt, _, _, _ = tc.resolve_claude_entry(manifest, meta.get("claude", {}), csid)
        else:
            info = meta.get("codex", {}).get(csid)
            fp = info.get("rollout_path") if info else None
            if fp and not os.path.exists(fp):
                if os.path.exists(fp + ".zst"):
                    fp += ".zst"
                else:
                    base = os.path.basename(fp)
                    for sub in ("sessions", "archived_sessions"):
                        for ext in ("", ".zst"):
                            cand = os.path.join(codex_home, sub, base + ext)
                            if os.path.exists(cand):
                                fp = cand
                                break
            if not fp or not os.path.exists(fp):
                continue
            turns, active_s = scan_codex_session(fp, zstd_bin)
            tgt, _, _, _ = tc.resolve_codex_entry(manifest, meta.get("codex", {}), csid)

        total_w = sum(t["w"] for t in turns)
        if total_w <= 0:
            continue
        scanned_cost += cost
        total_active_secs += active_s
        label = f"{tgt[0]}/{tgt[1]}" if tgt else "umbrella"

        sess_ci_cost = 0.0
        sess_poll_calls = 0
        sess_log_bytes = 0
        for t in turns:
            t_cost = cost * (t["w"] / total_w)
            tools = t["tools"]
            if not tools:
                cat_stats["no_tool_turn"]["cost"] += t_cost
                cat_stats["no_tool_turn"]["calls"] += 1
                continue
            share = t_cost / len(tools)
            for tool in tools:
                cat = tool["cat"]
                cat_stats[cat]["cost"] += share
                cat_stats[cat]["calls"] += 1
                cat_stats[cat]["dur"] += tool["dur"]
                cat_stats[cat]["res_bytes"] += tool["res_bytes"]
                if cat in ("ci_polling", "ci_log_reading", "sleep_wait"):
                    sess_ci_cost += share
                if cat == "ci_polling":
                    sess_poll_calls += 1
                if cat in ("ci_log_reading", "build_and_test"):
                    sess_log_bytes += tool["res_bytes"]
                if share >= 1.0:
                    top_calls.append((share, ag, cat, label, csid[:8], tool["dur"], tool["res_bytes"], tool["snip"]))
                if tool["res_bytes"] >= 100_000:
                    top_bloat.append((tool["res_bytes"], share, ag, cat, label, csid[:8], tool["snip"]))

        if sess_ci_cost >= 20.0:
            session_waste.append((sess_ci_cost, sess_ci_cost / cost * 100, cost, active_s / 3600, sess_poll_calls, sess_log_bytes / 1e6, ag, label, csid[:8]))

    waste_cats = ("ci_polling", "ci_log_reading", "sleep_wait")
    waste_usd = sum(cat_stats[c]["cost"] for c in waste_cats)
    build_usd = cat_stats["build_and_test"]["cost"]
    denom = scanned_cost or 1.0

    if args.format == "json":
        payload = {
            "sessions_scanned": len(targets),
            "scanned_cost_usd": scanned_cost,
            "total_pool_usd": total_pool,
            "active_session_hours": total_active_secs / 3600,
            "ci_waste_usd": waste_usd,
            "ci_waste_share": waste_usd / denom,
            "ci_plus_build_usd": waste_usd + build_usd,
            "ci_plus_build_share": (waste_usd + build_usd) / denom,
            "categories": {
                cat: {
                    "usd": v["cost"],
                    "share": v["cost"] / denom,
                    "calls": int(v["calls"]),
                    "hours": v["dur"] / 3600,
                    "avg_sec": (v["dur"] / v["calls"]) if v["calls"] else 0.0,
                    "output_mb": v["res_bytes"] / 1e6,
                }
                for cat, v in sorted(cat_stats.items(), key=lambda x: -x[1]["cost"])
            },
            "top_calls": [
                {"usd": s, "agent": ag, "category": cat, "project": lbl, "session_id": sid, "dur_sec": dur, "output_kb": rb / 1e3, "snippet": snip}
                for s, ag, cat, lbl, sid, dur, rb, snip in sorted(top_calls, reverse=True)[:15]
            ],
            "top_bloat": [
                {"output_kb": rb / 1e3, "usd": s, "agent": ag, "category": cat, "project": lbl, "session_id": sid, "snippet": snip}
                for rb, s, ag, cat, lbl, sid, snip in sorted(top_bloat, reverse=True)[:10]
            ],
            "top_ci_waste_sessions": [
                {"waste_usd": wc, "waste_share": wpct / 100, "session_usd": cost, "active_hours": hrs, "polls": pc, "log_mb": mb, "agent": ag, "project": lbl, "session_id": sid}
                for wc, wpct, cost, hrs, pc, mb, ag, lbl, sid in sorted(session_waste, reverse=True)[:12]
            ],
        }
        json.dump(payload, sys.stdout, indent=2)
        print()
        return

    print(f"Scanned {len(targets)} sessions covering ${scanned_cost:,.2f} of ${total_pool:,.2f} Claude+Codex spend ({(scanned_cost/total_pool*100) if total_pool else 0:.1f}%)")
    print(f"Total active session-hours (gaps <=15m, subagents deduplicated): {total_active_secs/3600:,.1f} hours")

    print("\n=== SPEND, DURATION & CONTEXT BLOAT BY TOOL CATEGORY ===")
    print(f"{'Category':<24} {'USD':>12} {'Share':>7} {'Calls':>9} {'Hours':>8} {'AvgSec':>7} {'OutputMB':>9}")
    for cat, v in sorted(cat_stats.items(), key=lambda x: -x[1]["cost"]):
        pct = (v["cost"] / scanned_cost * 100) if scanned_cost else 0
        hrs = v["dur"] / 3600
        avg_s = (v["dur"] / v["calls"]) if v["calls"] else 0
        print(f"{cat:<24} ${v['cost']:>11,.2f} {pct:>6.1f}% {v['calls']:>9,.0f} {hrs:>8.1f} {avg_s:>7.1f} {v['res_bytes']/1e6:>9.1f}")

    print(f"\nPure CI/polling/log-reading/sleep: ${waste_usd:,.2f} ({waste_usd/denom*100:.1f}% of scanned spend)")
    print(f"Including build & test commands:   ${waste_usd + build_usd:,.2f} ({(waste_usd + build_usd)/denom*100:.1f}% of scanned spend)")

    print("\n=== TOP 15 MOST EXPENSIVE INDIVIDUAL TOOL CALLS ===")
    for share, ag, cat, label, sid, dur, rb, snip in sorted(top_calls, reverse=True)[:15]:
        print(f"  ${share:7.2f}  {dur:5.1f}s  {rb/1e3:6.1f}KB  [{ag:<6} {cat:<22}] {label:<28} ({sid})  {snip}")

    print("\n=== TOP 10 LARGEST TOOL OUTPUTS (CONTEXT BLOAT) ===")
    for rb, share, ag, cat, label, sid, snip in sorted(top_bloat, reverse=True)[:10]:
        print(f"  {rb/1e3:7.1f}KB  ${share:6.2f}  [{ag:<6} {cat:<22}] {label:<28} ({sid})  {snip}")

    print("\n=== TOP 12 SESSIONS BY CI POLLING / LOG WASTE ===")
    for wc, wpct, cost, hrs, pc, mb, ag, label, sid in sorted(session_waste, reverse=True)[:12]:
        print(f"  ${wc:8,.2f} ({wpct:4.1f}% of ${cost:,.0f})  {hrs:4.1f}h  {pc:4d} polls  {mb:5.1f}MB logs  [{ag:<6}] {label:<28} ({sid})")


if __name__ == "__main__":
    main()
