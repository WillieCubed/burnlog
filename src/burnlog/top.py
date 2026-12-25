"""Most expensive sessions lookup with local opening prompt/title extraction."""

import json
import os
import sqlite3
import sys

from .common import HOME, fmt_tok, fmt_usd, open_sqlite_ro
from .resolve import dedupe_sessions, resolve_session_with_fallback


def find_session_topic(agent, csid, meta):
    if agent == "codex":
        path = os.path.join(os.environ.get("CODEX_HOME", os.path.join(HOME, ".codex")), "state_5.sqlite")
        if os.path.exists(path):
            try:
                con = open_sqlite_ro(path)
                row = con.execute("SELECT title FROM threads WHERE id = ?", (csid,)).fetchone()
                con.close()
                if row and row[0]:
                    return " ".join(row[0].split())[:160]
            except sqlite3.Error:
                pass
    elif agent == "antigravity":
        path = os.path.join(HOME, ".gemini", "antigravity", "conversation_summaries.db")
        if os.path.exists(path):
            try:
                con = open_sqlite_ro(path)
                row = con.execute("SELECT title FROM conversation_summaries WHERE conversation_id = ?", (csid,)).fetchone()
                con.close()
                if row and row[0]:
                    return " ".join(row[0].split())[:160]
            except sqlite3.Error:
                pass
    elif agent == "claude":
        pdir = (meta.get("claude", {}).get(csid) or {}).get("project_dir")
        if pdir:
            fp = os.path.join(os.environ.get("CLAUDE_CONFIG_DIR", os.path.join(HOME, ".claude")), "projects", pdir, f"{csid}.jsonl")
            if os.path.exists(fp):
                try:
                    with open(fp, "r", errors="replace") as handle:
                        for line in handle:
                            try:
                                obj = json.loads(line)
                            except ValueError:
                                continue
                            if obj.get("type") == "user" and not obj.get("isMeta"):
                                content = (obj.get("message") or {}).get("content")
                                txt = (
                                    content if isinstance(content, str)
                                    else " ".join(b.get("text", "") for b in content if isinstance(b, dict) and b.get("type") == "text")
                                    if isinstance(content, list) else ""
                                )
                                txt = " ".join(txt.split()).strip()
                                if txt and not txt.startswith("<local-command") and not txt.startswith("Caveat:") and len(txt) > 5:
                                    return txt[:160]
                except OSError:
                    pass
    return ""


def compute_top(
    manifest,
    devices,
    *,
    limit=10,
    since="",
    until="",
    device_filter="",
    agent_filter="",
    include_undated=False,
):
    for dev in devices:
        manifest.add_discovered_remotes(dev["meta"].get("git_remotes"), host_home=dev["meta"].get("home"))
    deduped, _ = dedupe_sessions(
        devices,
        agent_filter=agent_filter,
        since=since,
        until=until,
        device_filter=device_filter,
        include_undated=include_undated,
    )
    items = list(deduped.values())
    items.sort(key=lambda x: -float(x["row"].get("totalCost") or 0.0))
    out = []
    for item in items[:limit]:
        ag, csid = item["row"]["agent"], item["csid"]
        (tgt, _, _, dbg), used_meta = resolve_session_with_fallback(manifest, item, ag, csid)
        out.append({
            "cost": float(item["row"].get("totalCost") or 0.0),
            "tokens": int(item["row"].get("totalTokens") or 0),
            "device": item["device"],
            "agent": ag,
            "session_id": csid,
            "last_activity": item["date"],
            "location": f"{tgt[0]}/{tgt[1]}/{tgt[2]}" if tgt else f"split:{dbg}",
            "models": item["row"].get("modelsUsed") or [],
            "topic": find_session_topic(ag, csid, used_meta),
        })
    return out


def render_top(rows, fmt="table"):
    if fmt == "json":
        json.dump(rows, sys.stdout, indent=2)
        print()
        return
    for idx, row in enumerate(rows, 1):
        print(f"{idx:2d}. {fmt_usd(row['cost']):>10}  {fmt_tok(row['tokens']):>6}  [{row['device']:<12} {row['agent']:<11}]  {row['last_activity']}  {row['session_id'][:8]}  {row['location']}")
        if row["topic"]:
            print(f"    {row['topic']}")
