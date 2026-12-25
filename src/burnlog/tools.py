"""Tool-call spend, wall-clock duration, context bloat, and CI-waste analysis."""

import json
import os
import re
import sys
from collections import defaultdict

from .common import HOME, active_seconds_merged, canonical_session_id, expand_home, find_zstd, open_lines, parse_ts, token_weight
from .resolve import resolve_claude_entry, resolve_codex_entry

UNKNOWN_MODEL = "__UNKNOWN__"

CI_POLL_RE = re.compile(
    r"(?:\bgh\s+run\s+(?:watch|list)\b|\bgh\s+pr\s+checks\b|\bgh\s+event\s+listen\b|"
    r"\bgh\s+api\b[^\n]*(?:actions/runs|check-runs|check-suites|commits/[^\s]+/status|statuses)|"
    r"\bgh\s+run\s+view\b(?![^\n]*--log)|\b(?:sleep\s+\d+.*gh\s+|while\b.*gh\s+(?:run|pr\s+checks))|\bmanage_task\b)",
    re.IGNORECASE,
)
CI_LOG_RE = re.compile(
    r"(?:\bgh\s+run\s+view\b[^\n]*--log|\bgh\s+api\b[^\n]*/logs\b|"
    r"\b(?:cat|head|tail|grep|rg|less|sed|awk)\b[^\n]*\.log\b|"
    r"\bdocker\s+(?:logs|compose\s+logs)\b|\badb\s+logcat\b|\bxcrun\s+simctl\s+spawn\b[^\n]*log\b)",
    re.IGNORECASE,
)
BUILD_TEST_RE = re.compile(
    r"(?:\b(?:xcodebuild|gradle|\./gradlew|cargo\s+(?:build|test|check|clippy|nextest))\b|"
    r"\b(?:pnpm|npm|yarn|bun)\s+(?:run\s+)?(?:build|test|lint|typecheck|check|verify)\b|"
    r"\b(?:vitest|jest|pytest|go\s+test|swift\s+(?:build|test)|turbo\s+run|tsc|eslint|biome)\b|"
    r"\bdocker\s+(?:build|compose\s+build)\b)",
    re.IGNORECASE,
)
GIT_PR_RE = re.compile(
    r"\b(?:git\s+(?:status|diff|log|fetch|rebase|push|pull|commit|add|restore|checkout|switch|branch|worktree|merge|stash|show|reset)|"
    r"gh\s+pr\s+(?:create|merge|view|diff|edit|comment|list|ready|close)|gh\s+issue)\b",
    re.IGNORECASE,
)
FILE_SHELL_RE = re.compile(r"^\s*(?:cat|head|tail|sed|awk|rg|grep|find|ls|wc|stat|file|tree|nl|bat)\b", re.IGNORECASE)


def _normalize_model(model):
    if not model or not isinstance(model, str):
        return UNKNOWN_MODEL
    cleaned = model.strip()
    if not cleaned or cleaned == "<synthetic>":
        return UNKNOWN_MODEL
    return cleaned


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
        hint = str((inp or {}).get("file_path") or (inp or {}).get("pattern") or (inp or {}).get("url") or (inp or {}).get("query") or "") if isinstance(inp, dict) else ""
        return "file_read_search", f"{name}: {hint}"
    if name in ("Edit", "MultiEdit", "Write", "NotebookEdit"):
        return "file_edit_write", f"{name}: {(inp or {}).get('file_path', '') if isinstance(inp, dict) else ''}"
    if name in ("Task", "Agent", "Skill", "TaskOutput", "TaskStop"):
        hint = str((inp or {}).get("description") or (inp or {}).get("subagent_type") or (inp or {}).get("skill") or "") if isinstance(inp, dict) else ""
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
                    cmd = " ".join(str(part) for part in cmd)
        except (ValueError, TypeError):
            pass
        text = str(cmd)
        if "view_image" in text or "generated_images" in text or ("screenshot" in text.lower() and (".png" in text.lower() or "sharp" in text.lower())):
            return "images_and_screenshots", text
        return classify_bash(text), text
    if name in ("apply_patch", "edit", "write"):
        return "file_edit_write", f"{name}: {str(raw)[:120]}"
    if name in ("spawn_agent", "wait_agent", "send_input", "close_agent"):
        return "subagent_and_skill", f"{name}: {str(raw)[:120]}"
    if name == "view_image":
        return "images_and_screenshots", name
    if name in ("read_file", "search"):
        return "file_read_search", name
    return "other_tool", f"{name}: {str(raw)[:100]}"


def _build_claude_files(root):
    by_sid = defaultdict(list)
    if not os.path.isdir(root):
        return by_sid
    for dp, _dn, fns in os.walk(root):
        parts = os.path.relpath(dp, root).split(os.sep)
        for fn in fns:
            if fn.endswith(".jsonl"):
                sid = parts[1] if (len(parts) >= 2 and "subagents" in parts) else fn[:-6]
                by_sid[sid].append(os.path.join(dp, fn))
    return by_sid


def scan_claude_session(files):
    """Merge streaming assistant lines by message.id so thinking and tool_use share usage."""
    turns, turn_by_mid, pending, timestamps = [], {}, {}, []
    for fp in files:
        try:
            with open(fp, "r", errors="replace") as handle:
                for line in handle:
                    if not line.strip():
                        continue
                    try:
                        obj = json.loads(line)
                    except ValueError:
                        continue
                    ts = parse_ts(obj.get("timestamp"))
                    if ts is not None:
                        timestamps.append(ts)
                    msg = obj.get("message") or {}
                    content = msg.get("content")
                    if obj.get("type") == "assistant":
                        mid, usage = msg.get("id"), msg.get("usage")
                        model = _normalize_model(msg.get("model"))
                        new_tools = []
                        if isinstance(content, list):
                            for blk in content:
                                if isinstance(blk, dict) and blk.get("type") == "tool_use":
                                    cat, snip = classify_claude_tool(blk.get("name", ""), blk.get("input"))
                                    new_tools.append({"id": blk.get("id"), "cat": cat, "snip": " ".join(snip.split())[:140], "dur": 0.0, "res_bytes": 0})
                        w = token_weight({
                            "input": (usage or {}).get("input_tokens") or 0,
                            "output": ((usage or {}).get("output_tokens") or 0) + (((usage or {}).get("output_tokens_details") or {}).get("thinking_tokens") or 0),
                            "cache_write": (usage or {}).get("cache_creation_input_tokens") or 0,
                            "cache_read": (usage or {}).get("cache_read_input_tokens") or 0,
                        }) if usage else 0.0
                        if mid and mid in turn_by_mid:
                            rec = turn_by_mid[mid]
                            rec["w"] = max(rec["w"], w)
                            if rec["model"] == UNKNOWN_MODEL and model != UNKNOWN_MODEL:
                                rec["model"] = model
                            rec["tools"].extend(new_tools)
                        elif w > 0 or new_tools:
                            rec = {"w": w, "tools": new_tools, "model": model}
                            turns.append(rec)
                            if mid:
                                turn_by_mid[mid] = rec
                        for tool in new_tools:
                            if tool["id"]:
                                pending[tool["id"]] = (ts, tool)
                    elif obj.get("type") == "user" and isinstance(content, list):
                        for blk in content:
                            if isinstance(blk, dict) and blk.get("type") == "tool_result" and blk.get("tool_use_id") in pending:
                                t0, tool = pending.pop(blk["tool_use_id"])
                                rc = blk.get("content")
                                tool["res_bytes"] += len(rc) if isinstance(rc, str) else len(json.dumps(rc)) if rc is not None else 0
                                if ts is not None and t0 is not None and 0 <= ts - t0 <= 1800:
                                    tool["dur"] = ts - t0
        except OSError:
            continue
    return turns, active_seconds_merged(timestamps)


def scan_codex_session(fp, zstd_bin):
    turns, pending, turn_tools, prev_total, timestamps = [], {}, [], None, []
    active_model = UNKNOWN_MODEL
    seen_compaction_ids = set()
    for line in open_lines(fp, zstd_bin):
        if not line.strip():
            continue
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        ts = parse_ts(obj.get("timestamp"))
        if ts is not None:
            timestamps.append(ts)
        t = obj.get("type")
        p = obj.get("payload") or {}
        if t in ("session_meta", "turn_context") and p.get("model"):
            active_model = _normalize_model(p.get("model"))
        elif t == "response_item":
            pt = p.get("type")
            if pt in ("function_call", "custom_tool_call", "local_shell_call"):
                raw = p.get("arguments") or p.get("input") or (json.dumps(p["action"]) if isinstance(p.get("action"), dict) else "")
                cat, snip = classify_codex_tool(p.get("name") or pt, raw if isinstance(raw, str) else json.dumps(raw))
                tool = {"id": p.get("call_id"), "cat": cat, "snip": " ".join(snip.split())[:140], "dur": 0.0, "res_bytes": 0}
                turn_tools.append(tool)
                if tool["id"]:
                    pending[tool["id"]] = (ts, tool)
            elif pt in ("function_call_output", "custom_tool_call_output") and p.get("call_id") in pending:
                t0, tool = pending.pop(p["call_id"])
                out = p.get("output")
                tool["res_bytes"] += len(out) if isinstance(out, str) else len(json.dumps(out)) if out is not None else 0
                if ts is not None and t0 is not None and 0 <= ts - t0 <= 1800:
                    tool["dur"] = ts - t0
        elif t == "event_msg" and p.get("type") == "token_count":
            info = p.get("info") or {}
            if info.get("model"):
                active_model = _normalize_model(info.get("model"))
            last, tot = info.get("last_token_usage"), info.get("total_token_usage")
            delta = last if last else (
                {k: max(0, (tot.get(k) or 0) - (prev_total.get(k) or 0)) for k in ("input_tokens", "cached_input_tokens", "cache_write_input_tokens", "output_tokens", "reasoning_output_tokens")}
                if (tot and prev_total) else tot
            )
            if tot:
                prev_total = tot
            if delta:
                cr, cw, raw_inp = delta.get("cached_input_tokens") or 0, delta.get("cache_write_input_tokens") or 0, delta.get("input_tokens") or 0
                inp = max(0, raw_inp - cr - cw) if raw_inp >= cr else raw_inp
                w = token_weight({"input": inp, "output": (delta.get("output_tokens") or 0) + (delta.get("reasoning_output_tokens") or 0), "cache_write": cw, "cache_read": cr})
                turns.append({"w": w, "tools": turn_tools, "model": active_model})
                turn_tools = []
        elif t == "token_usage_record":
            rid = p.get("response_id")
            if rid and rid in seen_compaction_ids:
                continue
            if rid:
                seen_compaction_ids.add(rid)
            rec_model = _normalize_model(p.get("model")) if p.get("model") else active_model
            u = p.get("usage") or {}
            cr, cw, raw_inp = u.get("cached_input_tokens") or 0, u.get("cache_write_input_tokens") or 0, u.get("input_tokens") or 0
            inp = max(0, raw_inp - cr - cw) if raw_inp >= cr else raw_inp
            w = token_weight({"input": inp, "output": (u.get("output_tokens") or 0) + (u.get("reasoning_output_tokens") or 0), "cache_write": cw, "cache_read": cr})
            if w > 0 or turn_tools:
                turns.append({"w": w, "tools": turn_tools, "model": rec_model})
                turn_tools = []
    if turn_tools:
        turns.append({"w": 0.0, "tools": turn_tools, "model": active_model})
    return turns, active_seconds_merged(timestamps)


def allocate_turn_costs(turns, total_cost, model_breakdowns=None):
    """Allocate `total_cost` across `turns` per model using `modelBreakdowns`."""
    n = len(turns)
    costs = [0.0] * n
    if n == 0:
        return costs
    breakdowns = model_breakdowns or []
    by_model = defaultdict(list)
    for idx, turn in enumerate(turns):
        by_model[turn.get("model") or UNKNOWN_MODEL].append(idx)

    matched_indices = set()
    allocated = 0.0
    for bd in breakdowns:
        mname = bd.get("modelName")
        if not mname or mname not in by_model:
            continue
        idxs = by_model[mname]
        m_w = sum(turns[i]["w"] for i in idxs)
        if m_w <= 0:
            continue
        m_cost = float(bd.get("cost") or 0.0)
        for i in idxs:
            costs[i] += m_cost * (turns[i]["w"] / m_w)
            matched_indices.add(i)
        allocated += m_cost

    if matched_indices:
        rem = total_cost - allocated
        if abs(rem) > 1e-12:
            unmatched = [i for i in range(n) if i not in matched_indices and turns[i]["w"] > 0]
            pool = unmatched if unmatched else [i for i in range(n) if turns[i]["w"] > 0]
            pool_w = sum(turns[i]["w"] for i in pool)
            if pool_w > 0:
                for i in pool:
                    costs[i] += rem * (turns[i]["w"] / pool_w)
        return costs

    total_w = sum(t["w"] for t in turns)
    if total_w > 0:
        return [total_cost * (t["w"] / total_w) for t in turns]
    return costs


def analyze(manifest, ccusage, meta, *, min_cost=25.0, max_sessions=400):
    host_home = meta.get("home")
    manifest.add_discovered_remotes(meta.get("git_remotes"), host_home=host_home)
    zstd_bin = find_zstd()
    claude_files = _build_claude_files(os.path.join(os.environ.get("CLAUDE_CONFIG_DIR", os.path.join(HOME, ".claude")), "projects"))
    codex_home = os.environ.get("CODEX_HOME", os.path.join(HOME, ".codex"))

    targets = sorted(
        (r for r in ccusage["session"] if r["agent"] in ("claude", "codex") and float(r.get("totalCost") or 0) >= min_cost),
        key=lambda r: -float(r.get("totalCost") or 0),
    )[:max_sessions]
    total_pool = sum(float(r.get("totalCost") or 0) for r in ccusage["session"] if r["agent"] in ("claude", "codex"))
    scanned_cost = total_active_secs = 0.0
    cat_stats = defaultdict(lambda: {"cost": 0.0, "calls": 0, "dur": 0.0, "res_bytes": 0})
    top_calls, top_bloat, session_waste = [], [], []

    for row in targets:
        ag, cost = row["agent"], float(row.get("totalCost") or 0)
        csid = canonical_session_id(ag, row["period"])
        if ag == "claude":
            files = claude_files.get(csid)
            if not files:
                continue
            turns, active_s = scan_claude_session(files)
            tgt, _, _, _ = resolve_claude_entry(manifest, meta.get("claude", {}), csid, host_home=host_home)
        else:
            raw_fp = (meta.get("codex", {}).get(csid) or {}).get("rollout_path")
            fp = expand_home(raw_fp, host_home) if raw_fp else None
            if fp and not os.path.exists(fp):
                fp = fp + ".zst" if os.path.exists(fp + ".zst") else next(
                    (os.path.join(codex_home, sub, os.path.basename(fp) + ext)
                     for sub in ("sessions", "archived_sessions") for ext in ("", ".zst")
                     if os.path.exists(os.path.join(codex_home, sub, os.path.basename(fp) + ext))),
                    None,
                )
            if not fp or not os.path.exists(fp):
                continue
            turns, active_s = scan_codex_session(fp, zstd_bin)
            tgt, _, _, _ = resolve_codex_entry(manifest, meta.get("codex", {}), csid, host_home=host_home)

        total_w = sum(t["w"] for t in turns)
        if total_w <= 0:
            continue
        turn_costs = allocate_turn_costs(turns, cost, row.get("modelBreakdowns"))
        scanned_cost += cost
        total_active_secs += active_s
        label = f"{tgt[0]}/{tgt[1]}" if tgt else "umbrella"
        sess_ci, sess_polls, sess_logs = 0.0, 0, 0
        for turn, t_cost in zip(turns, turn_costs):
            if not turn["tools"]:
                cat_stats["no_tool_turn"]["cost"] += t_cost
                cat_stats["no_tool_turn"]["calls"] += 1
                continue
            share = t_cost / len(turn["tools"])
            for tool in turn["tools"]:
                st = cat_stats[tool["cat"]]
                st["cost"] += share
                st["calls"] += 1
                st["dur"] += tool["dur"]
                st["res_bytes"] += tool["res_bytes"]
                if tool["cat"] in ("ci_polling", "ci_log_reading", "sleep_wait"):
                    sess_ci += share
                if tool["cat"] == "ci_polling":
                    sess_polls += 1
                if tool["cat"] in ("ci_log_reading", "build_and_test"):
                    sess_logs += tool["res_bytes"]
                if share >= 1.0:
                    top_calls.append({"usd": share, "agent": ag, "category": tool["cat"], "project": label, "session_id": csid[:8], "dur_sec": tool["dur"], "output_kb": tool["res_bytes"] / 1e3, "snippet": tool["snip"]})
                if tool["res_bytes"] >= 100_000:
                    top_bloat.append({"output_kb": tool["res_bytes"] / 1e3, "usd": share, "agent": ag, "category": tool["cat"], "project": label, "session_id": csid[:8], "snippet": tool["snip"]})
        if sess_ci >= 20.0:
            session_waste.append({"waste_usd": sess_ci, "waste_share": sess_ci / cost, "session_usd": cost, "active_hours": active_s / 3600, "polls": sess_polls, "log_mb": sess_logs / 1e6, "agent": ag, "project": label, "session_id": csid[:8]})

    denom = scanned_cost or 1.0
    waste_usd = sum(cat_stats[c]["cost"] for c in ("ci_polling", "ci_log_reading", "sleep_wait"))
    build_usd = cat_stats["build_and_test"]["cost"]
    return {
        "sessions_scanned": len(targets), "scanned_cost_usd": scanned_cost, "total_pool_usd": total_pool,
        "active_session_hours": total_active_secs / 3600,
        "ci_waste_usd": waste_usd, "ci_waste_share": waste_usd / denom,
        "ci_plus_build_usd": waste_usd + build_usd, "ci_plus_build_share": (waste_usd + build_usd) / denom,
        "categories": {
            cat: {"usd": v["cost"], "share": v["cost"] / denom, "calls": v["calls"], "hours": v["dur"] / 3600, "avg_sec": (v["dur"] / v["calls"]) if v["calls"] else 0.0, "output_mb": v["res_bytes"] / 1e6}
            for cat, v in sorted(cat_stats.items(), key=lambda x: -x[1]["cost"])
        },
        "top_calls": sorted(top_calls, key=lambda x: -x["usd"])[:15],
        "top_bloat": sorted(top_bloat, key=lambda x: -x["output_kb"])[:10],
        "top_ci_waste_sessions": sorted(session_waste, key=lambda x: -x["waste_usd"])[:12],
    }


def render_tools(payload, fmt="table"):
    if fmt == "json":
        json.dump(payload, sys.stdout, indent=2)
        print()
        return
    pct_cov = (payload["scanned_cost_usd"] / payload["total_pool_usd"] * 100) if payload["total_pool_usd"] else 0
    print(f"Scanned {payload['sessions_scanned']} sessions covering ${payload['scanned_cost_usd']:,.2f} of ${payload['total_pool_usd']:,.2f} Claude+Codex spend ({pct_cov:.1f}%)")
    print(f"Total active session-hours (gaps <=15m, subagents deduplicated): {payload['active_session_hours']:,.1f} hours")
    print("\n=== SPEND, DURATION & CONTEXT BLOAT BY TOOL CATEGORY ===")
    print(f"{'Category':<24} {'USD':>12} {'Share':>7} {'Calls':>9} {'Hours':>8} {'AvgSec':>7} {'OutputMB':>9}")
    for cat, v in payload["categories"].items():
        print(f"{cat:<24} ${v['usd']:>11,.2f} {v['share']*100:>6.1f}% {v['calls']:>9,.0f} {v['hours']:>8.1f} {v['avg_sec']:>7.1f} {v['output_mb']:>9.1f}")
    print(f"\nPure CI/polling/log-reading/sleep: ${payload['ci_waste_usd']:,.2f} ({payload['ci_waste_share']*100:.1f}% of scanned spend)")
    print(f"Including build & test commands:   ${payload['ci_plus_build_usd']:,.2f} ({payload['ci_plus_build_share']*100:.1f}% of scanned spend)")
    print("\n=== TOP 15 MOST EXPENSIVE INDIVIDUAL TOOL CALLS ===")
    for c in payload["top_calls"]:
        print(f"  ${c['usd']:7.2f}  {c['dur_sec']:5.1f}s  {c['output_kb']:6.1f}KB  [{c['agent']:<6} {c['category']:<22}] {c['project']:<28} ({c['session_id']})  {c['snippet']}")
    print("\n=== TOP 10 LARGEST TOOL OUTPUTS (CONTEXT BLOAT) ===")
    for b in payload["top_bloat"]:
        print(f"  {b['output_kb']:7.1f}KB  ${b['usd']:6.2f}  [{b['agent']:<6} {b['category']:<22}] {b['project']:<28} ({b['session_id']})  {b['snippet']}")
    print("\n=== TOP 12 SESSIONS BY CI POLLING / LOG WASTE ===")
    for s in payload["top_ci_waste_sessions"]:
        print(f"  ${s['waste_usd']:8,.2f} ({s['waste_share']*100:4.1f}% of ${s['session_usd']:,.0f})  {s['active_hours']:4.1f}h  {s['polls']:4d} polls  {s['log_mb']:5.1f}MB logs  [{s['agent']:<6}] {s['project']:<28} ({s['session_id']})")
