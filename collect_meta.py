#!/usr/bin/env python3
"""Collect session metadata and umbrella turn-splits from local agent stores.

Standalone Python 3.9+ script with zero third-party dependencies so it can be
piped directly over SSH (`ssh host 'python3 -' < collect_meta.py`).

Accepts an optional JSON config file (`--config-json PATH`) or env var
(`TOKEN_COST_META_CONFIG`) specifying:
  {
    "umbrella_paths": ["~/Projects", "~/Projects/acme-corp"],
    "org_dirs": ["~/Projects/acme-corp"],
    "worktree_roots": ["~/.codex/worktrees", "~/.gemini/antigravity/worktrees"],
    "extra_path_prefixes": ["/tmp/audit"]
  }
"""

import argparse
import glob
import json
import os
import re
import sqlite3
import subprocess
import sys
from collections import defaultdict

HOME = os.path.expanduser("~")
UUID_RE = re.compile(r"([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})", re.IGNORECASE)
CD_RE = re.compile(r"\b(?:cd|pushd|git\s+-C)\s+[\"']?([^\s\"';&|)]+)")


def expand_norm(p):
    if not p:
        return ""
    if p.startswith("~/"):
        p = os.path.join(HOME, p[2:])
    elif p == "~":
        p = HOME
    return os.path.normpath(p).rstrip("/")


def build_config(raw=None):
    raw = raw or {}
    umb_raw = raw.get("umbrella_paths") or [os.path.join(HOME, "Projects"), HOME]
    org_raw = raw.get("org_dirs") or []
    wt_raw = raw.get("worktree_roots") or [
        os.path.join(HOME, ".codex", "worktrees"),
        os.path.join(HOME, ".gemini", "antigravity", "worktrees"),
    ]
    extra_raw = raw.get("extra_path_prefixes") or []

    umbrellas = {expand_norm(p).lower() for p in umb_raw if p}
    org_dirs = [expand_norm(p) for p in org_raw if p]
    wt_roots = [expand_norm(p) for p in wt_raw if p]
    extra_prefixes = [expand_norm(p) for p in extra_raw if p]

    # Build one regex covering configured roots, org dirs, worktree roots, and HOME/Projects.
    roots = list(dict.fromkeys(
        [os.path.join(HOME, "Projects")]
        + org_dirs
        + wt_roots
        + extra_prefixes
        + [p for p in (expand_norm(x) for x in umb_raw) if p and p != HOME]
    ))
    escaped = [re.escape(r) for r in sorted(roots, key=len, reverse=True) if r]
    if escaped:
        path_re = re.compile(
            r"(?:" + "|".join(escaped) + r")[^\s\"'`;|&)>$\\]*",
            re.IGNORECASE,
        )
    else:
        path_re = re.compile(r"(?!x)x")

    return {
        "umbrellas": umbrellas,
        "org_dirs": org_dirs,
        "wt_roots": wt_roots,
        "extra_prefixes": extra_prefixes,
        "path_re": path_re,
    }


def is_umbrella(path, cfg):
    if not path:
        return True
    return path.rstrip("/").lower() in cfg["umbrellas"]


def find_zstd():
    for cand in ("/opt/homebrew/bin/zstd", "/usr/local/bin/zstd", "zstd"):
        try:
            r = subprocess.run([cand, "--version"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            if r.returncode == 0:
                return cand
        except OSError:
            continue
    return None


def open_sqlite_ro(path):
    try:
        con = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
        con.execute("SELECT 1 FROM sqlite_master LIMIT 1").fetchall()
        return con
    except sqlite3.Error:
        return sqlite3.connect(f"file:{path}?mode=ro&immutable=1", uri=True)


def extract_paths_from_text(text, base_cwd, cfg):
    hits = []
    if not text or not isinstance(text, str):
        return hits
    for m in cfg["path_re"].finditer(text):
        hits.append(m.group(0))
    if base_cwd:
        watch = [w.lower() for w in (cfg["org_dirs"] + cfg["wt_roots"] + cfg["extra_prefixes"])] + ["/projects/", "/worktrees/"]
        for m in CD_RE.finditer(text):
            target = m.group(1)
            if target.startswith("~"):
                target = HOME + target[1:]
            elif not target.startswith("/"):
                target = os.path.normpath(os.path.join(base_cwd, target))
            low = target.lower()
            if any(k in low for k in watch):
                hits.append(target)
    return hits


def extract_claude_tool_paths(content, base_cwd, cfg):
    hits = []
    if not isinstance(content, list):
        return hits
    for block in content:
        if not isinstance(block, dict) or block.get("type") != "tool_use":
            continue
        inp = block.get("input") or {}
        if not isinstance(inp, dict):
            continue
        for k in ("file_path", "path", "notebook_path", "target_file", "working_directory", "cwd"):
            v = inp.get(k)
            if isinstance(v, str) and v:
                if v.startswith("/"):
                    hits.append(v)
                elif base_cwd:
                    hits.append(os.path.normpath(os.path.join(base_cwd, v)))
        cmd = inp.get("command")
        if isinstance(cmd, str):
            hits.extend(extract_paths_from_text(cmd, base_cwd, cfg))
        pat = inp.get("pattern")
        if isinstance(pat, str) and "/" in pat:
            hits.extend(extract_paths_from_text(pat, base_cwd, cfg))
    return hits


def normalize_candidate_path(p, cfg):
    """Trim a file path down to a repo-level prefix so split keys stay compact."""
    p = p.rstrip("/.,:;\\")
    low = p.lower()
    if any(bad in low for bad in ("$", "/--", "/.playwright-mcp", "/.worktrees")):
        for org_dir in cfg["org_dirs"]:
            olow = org_dir.lower()
            if low == olow or low.startswith(olow + "/"):
                return org_dir
        return ""

    # Worktree roots (two segments for hashed roots like ~/.codex/worktrees/<hash>/<repo>,
    # one segment for direct repo worktrees).
    for wt in sorted(cfg["wt_roots"], key=len, reverse=True):
        wlow = wt.lower()
        if low.startswith(wlow + "/"):
            rest = p[len(wt) + 1:].split("/")
            if wlow.endswith("/.codex/worktrees") and len(rest) >= 2:
                return f"{wt}/{rest[0]}/{rest[1]}"
            if rest and rest[0]:
                return f"{wt}/{rest[0]}"

    for org_dir in sorted(cfg["org_dirs"], key=len, reverse=True):
        olow = org_dir.lower()
        if low.startswith(olow + "/"):
            first = p[len(org_dir) + 1:].split("/")[0]
            if first:
                return f"{org_dir}/{first}"
        if low == olow:
            return org_dir

    for ep in sorted(cfg["extra_prefixes"], key=len, reverse=True):
        elow = ep.lower()
        if low.startswith(elow):
            tail = p[len(ep):].split("/")[0]
            return ep + tail

    projects_root = os.path.join(HOME, "Projects")
    plow = projects_root.lower()
    if low.startswith(plow + "/"):
        rest = p[len(projects_root) + 1:].split("/")
        if len(rest) >= 2:
            return f"{projects_root}/{rest[0]}/{rest[1]}"
        if rest and rest[0]:
            return f"{projects_root}/{rest[0]}"
    return p


def add_tokens(bucket, inp=0, out=0, reason=0, cw=0, cr=0):
    bucket["input"] += int(inp or 0)
    bucket["output"] += int(out or 0)
    bucket["reasoning"] += int(reason or 0)
    bucket["cache_write"] += int(cw or 0)
    bucket["cache_read"] += int(cr or 0)


def scan_claude_umbrella(fp, base_cwd, cfg):
    """Attribute each assistant turn's usage tokens to active candidate repo paths.

    Merges streaming assistant lines sharing the same `message.id` so thinking
    and tool_use blocks emitted across lines share the turn's token usage.
    """
    buckets = defaultdict(lambda: {"input": 0, "output": 0, "reasoning": 0, "cache_write": 0, "cache_read": 0})
    active_paths = []
    turns_by_mid = {}
    turns = []
    try:
        with open(fp, "r", errors="replace") as f:
            for line in f:
                if not line.strip():
                    continue
                try:
                    obj = json.loads(line)
                except ValueError:
                    continue
                cur_cwd = obj.get("cwd") or base_cwd
                msg = obj.get("message") or {}
                t = obj.get("type")
                if t == "user":
                    content = msg.get("content")
                    text = ""
                    if isinstance(content, str):
                        text = content
                    elif isinstance(content, list):
                        text = " ".join(
                            b.get("text", "") for b in content if isinstance(b, dict) and b.get("type") == "text"
                        )
                    hits = [normalize_candidate_path(h, cfg) for h in extract_paths_from_text(text, cur_cwd, cfg)]
                    hits = [h for h in hits if h and not is_umbrella(h, cfg)]
                    if hits:
                        active_paths = list(dict.fromkeys(hits))[-1:]
                elif t == "assistant":
                    content = msg.get("content")
                    hits = [normalize_candidate_path(h, cfg) for h in extract_claude_tool_paths(content, cur_cwd, cfg)]
                    hits = [h for h in hits if h and not is_umbrella(h, cfg)]
                    usage = msg.get("usage") or {}
                    mid = msg.get("id")
                    toks = (
                        usage.get("input_tokens") or 0,
                        usage.get("output_tokens") or 0,
                        (usage.get("output_tokens_details") or {}).get("thinking_tokens") or 0,
                        usage.get("cache_creation_input_tokens") or 0,
                        usage.get("cache_read_input_tokens") or 0,
                    )
                    if mid and mid in turns_by_mid:
                        rec = turns_by_mid[mid]
                        if sum(toks) > sum(rec["toks"]):
                            rec["toks"] = toks
                        if hits:
                            rec["hits"].extend(hits)
                            active_paths = [hits[-1]]
                    else:
                        rec = {"toks": toks, "hits": list(hits), "fallback": list(active_paths)}
                        turns.append(rec)
                        if mid:
                            turns_by_mid[mid] = rec
                        if hits:
                            active_paths = [hits[-1]]
    except OSError:
        return None

    for rec in turns:
        inp, out_t, reason, cw, cr = rec["toks"]
        if inp + out_t + reason + cw + cr == 0:
            continue
        targets = list(dict.fromkeys(rec["hits"])) if rec["hits"] else rec["fallback"]
        if not targets:
            add_tokens(buckets["__UNATTRIBUTED__"], inp, out_t, reason, cw, cr)
        else:
            n = len(targets)
            for tgt in targets:
                add_tokens(buckets[tgt], inp / n, out_t / n, reason / n, cw / n, cr / n)

    if not buckets:
        return None
    return {k: {bk: round(bv, 2) for bk, bv in v.items()} for k, v in buckets.items()}


def open_codex_lines(fp, zstd_bin):
    if fp.endswith(".zst"):
        if not zstd_bin:
            return
        proc = subprocess.Popen(
            [zstd_bin, "-dc", fp],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            errors="replace",
        )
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


def scan_codex_umbrella(fp, base_cwd, zstd_bin, cfg):
    if not fp or not os.path.exists(fp):
        return None
    buckets = defaultdict(lambda: {"input": 0, "output": 0, "reasoning": 0, "cache_write": 0, "cache_read": 0})
    active_cwd = base_cwd
    active_target = None if is_umbrella(base_cwd, cfg) else normalize_candidate_path(base_cwd, cfg)
    prev_total = None
    turn_hits = []
    seen_compaction_ids = set()
    try:
        for line in open_codex_lines(fp, zstd_bin):
            if not line.strip():
                continue
            try:
                obj = json.loads(line)
            except ValueError:
                continue
            t = obj.get("type")
            p = obj.get("payload") or {}
            if t == "turn_context":
                c = p.get("cwd")
                if c:
                    active_cwd = c
                    if not is_umbrella(c, cfg):
                        norm = normalize_candidate_path(c, cfg)
                        if norm:
                            active_target = norm
                            turn_hits.append(norm)
            elif t == "response_item":
                ptype = p.get("type")
                if ptype in ("function_call", "custom_tool_call", "local_shell_call"):
                    raw_args = ""
                    if isinstance(p.get("arguments"), str):
                        raw_args = p["arguments"]
                    elif isinstance(p.get("input"), str):
                        raw_args = p["input"]
                    elif isinstance(p.get("action"), dict):
                        raw_args = json.dumps(p["action"])
                    hits = [normalize_candidate_path(h, cfg) for h in extract_paths_from_text(raw_args, active_cwd, cfg)]
                    hits = [h for h in hits if h and not is_umbrella(h, cfg)]
                    if hits:
                        turn_hits.extend(hits)
                        active_target = hits[-1]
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
                        delta = {
                            k: max(0, (tot.get(k) or 0) - (prev_total.get(k) or 0))
                            for k in (
                                "input_tokens",
                                "cached_input_tokens",
                                "cache_write_input_tokens",
                                "output_tokens",
                                "reasoning_output_tokens",
                            )
                        }
                    else:
                        delta = tot
                    prev_total = tot
                if not delta:
                    continue
                cr = delta.get("cached_input_tokens") or 0
                cw = delta.get("cache_write_input_tokens") or 0
                raw_inp = delta.get("input_tokens") or 0
                inp = max(0, raw_inp - cr - cw) if raw_inp >= cr else raw_inp
                out_t = delta.get("output_tokens") or 0
                reason = delta.get("reasoning_output_tokens") or 0
                if inp + out_t + reason + cw + cr == 0:
                    continue
                targets = list(dict.fromkeys(turn_hits)) if turn_hits else ([active_target] if active_target else [])
                turn_hits = []
                if not targets:
                    add_tokens(buckets["__UNATTRIBUTED__"], inp, out_t, reason, cw, cr)
                else:
                    n = len(targets)
                    for tgt in targets:
                        add_tokens(buckets[tgt], inp / n, out_t / n, reason / n, cw / n, cr / n)
            elif t == "token_usage_record":
                rid = p.get("response_id")
                if rid and rid in seen_compaction_ids:
                    continue
                if rid:
                    seen_compaction_ids.add(rid)
                u = p.get("usage") or {}
                cr = u.get("cached_input_tokens") or 0
                cw = u.get("cache_write_input_tokens") or 0
                raw_inp = u.get("input_tokens") or 0
                inp = max(0, raw_inp - cr - cw) if raw_inp >= cr else raw_inp
                out_t = u.get("output_tokens") or 0
                reason = u.get("reasoning_output_tokens") or 0
                if inp + out_t + reason + cw + cr == 0:
                    continue
                add_tokens(buckets[active_target or "__UNATTRIBUTED__"], inp, out_t, reason, cw, cr)
    except OSError:
        return None
    if not buckets:
        return None
    return {k: {bk: round(bv, 2) for bk, bv in v.items()} for k, v in buckets.items()}


def read_codex_session_meta(fp, zstd_bin):
    if not fp or not os.path.exists(fp):
        return {}
    try:
        for i, line in enumerate(open_codex_lines(fp, zstd_bin)):
            if i > 10:
                break
            if not line.strip():
                continue
            try:
                obj = json.loads(line)
            except ValueError:
                continue
            if obj.get("type") == "session_meta":
                p = obj.get("payload") or {}
                git_info = p.get("git") or {}
                return {
                    "cwd": p.get("cwd"),
                    "git_url": git_info.get("repository_url"),
                    "id": p.get("id"),
                }
    except OSError:
        pass
    return {}


def resolve_actual_rollout(rpath):
    if rpath and os.path.exists(rpath):
        return rpath
    if rpath and os.path.exists(rpath + ".zst"):
        return rpath + ".zst"
    if rpath:
        base = os.path.basename(rpath)
        for sub in ("sessions", "archived_sessions"):
            for ext in ("", ".zst"):
                cand = os.path.join(HOME, ".codex", sub, base + ext)
                if os.path.exists(cand):
                    return cand
    return None


def collect_claude(cfg):
    root = os.path.join(os.environ.get("CLAUDE_CONFIG_DIR", os.path.join(HOME, ".claude")), "projects")
    out = {}
    if not os.path.isdir(root):
        return out

    for dirpath, _dirnames, filenames in os.walk(root):
        rel = os.path.relpath(dirpath, root)
        parts = rel.split(os.sep)
        proj_dir = parts[0]
        for fn in filenames:
            if not fn.endswith(".jsonl"):
                continue
            fp = os.path.join(dirpath, fn)
            is_subagent = len(parts) >= 2 and "subagents" in parts
            parent_sid = parts[1] if is_subagent else None
            sid = fn[:-6]
            first_cwd = None
            cwds_seen = set()
            record_sid = None
            try:
                with open(fp, "r", errors="replace") as f:
                    for i, line in enumerate(f):
                        if i > 200 and first_cwd is not None:
                            break
                        if not line.strip():
                            continue
                        try:
                            obj = json.loads(line)
                        except ValueError:
                            continue
                        if not record_sid and obj.get("sessionId"):
                            record_sid = obj["sessionId"]
                        c = obj.get("cwd")
                        if c:
                            if first_cwd is None:
                                first_cwd = c
                            cwds_seen.add(c)
            except OSError:
                continue

            key_sid = sid if not is_subagent else f"{parent_sid}::sub::{sid}"
            splits = scan_claude_umbrella(fp, first_cwd, cfg) if is_umbrella(first_cwd, cfg) else None
            entry = {
                "project_dir": proj_dir,
                "cwd": first_cwd,
                "cwds": sorted(cwds_seen)[:5] if len(cwds_seen) > 1 else None,
                "session_id": record_sid or (parent_sid if is_subagent else sid),
                "parent_id": parent_sid,
                "is_subagent": is_subagent,
            }
            if splits:
                entry["splits"] = splits
            out[key_sid] = entry
    return out


def collect_codex(zstd_bin, cfg):
    codex_home = os.environ.get("CODEX_HOME", os.path.join(HOME, ".codex"))
    out = {}
    st = os.path.join(codex_home, "state_5.sqlite")
    rows = []
    parents = {}
    if os.path.exists(st):
        try:
            con = open_sqlite_ro(st)
            try:
                for parent_id, child_id in con.execute("SELECT parent_thread_id, child_thread_id FROM thread_spawn_edges"):
                    parents[child_id] = parent_id
            except sqlite3.OperationalError:
                pass
            rows = con.execute("SELECT id, rollout_path, cwd FROM threads").fetchall()
            con.close()
        except sqlite3.Error:
            pass

    disk_by_uuid = {}
    for sub in ("sessions", "archived_sessions"):
        sroot = os.path.join(codex_home, sub)
        if not os.path.exists(sroot):
            continue
        for dp, _dn, fns in os.walk(sroot, followlinks=True):
            for fn in fns:
                if fn.endswith(".jsonl") or fn.endswith(".jsonl.zst"):
                    full = os.path.join(dp, fn)
                    uuids = UUID_RE.findall(fn)
                    if uuids:
                        last_u = uuids[-1].lower()
                        prev = disk_by_uuid.get(last_u)
                        if not prev or (prev.endswith(".zst") and not full.endswith(".zst")):
                            disk_by_uuid[last_u] = full

    for tid, rpath, cwd in rows:
        entry = {"cwd": cwd, "rollout_path": rpath, "parent_id": parents.get(tid)}
        actual = resolve_actual_rollout(rpath) or disk_by_uuid.get(tid.lower())
        low_cwd = (cwd or "").lower()
        needs_git = (
            "/.codex/worktrees/" in low_cwd
            or low_cwd.endswith("/website")
            or low_cwd.endswith("/homebrew-tap")
            or low_cwd.endswith("/repository-tooling")
            or "/documents/codex/" in low_cwd
        )
        if needs_git and actual:
            smeta = read_codex_session_meta(actual, zstd_bin)
            if smeta.get("git_url"):
                entry["git_url"] = smeta["git_url"]
        if is_umbrella(cwd, cfg) and actual:
            splits = scan_codex_umbrella(actual, cwd, zstd_bin, cfg)
            if splits:
                entry["splits"] = splits
        out[tid] = entry

    for tid, fp in disk_by_uuid.items():
        if tid in out:
            continue
        smeta = read_codex_session_meta(fp, zstd_bin)
        cwd = smeta.get("cwd")
        entry = {"cwd": cwd, "rollout_path": fp, "parent_id": None, "git_url": smeta.get("git_url")}
        if is_umbrella(cwd, cfg):
            splits = scan_codex_umbrella(fp, cwd, zstd_bin, cfg)
            if splits:
                entry["splits"] = splits
        out[tid] = entry
    return out


def collect_antigravity():
    out = {}
    cs = os.path.join(HOME, ".gemini", "antigravity", "conversation_summaries.db")
    if not os.path.exists(cs):
        return out
    try:
        con = open_sqlite_ro(cs)
        for cid, uris, pid, parent_id in con.execute(
            "SELECT conversation_id, workspace_uris, project_id, parent_conversation_id FROM conversation_summaries"
        ):
            parsed = []
            if uris:
                try:
                    parsed = json.loads(uris)
                except ValueError:
                    parsed = []
            out[cid] = {"workspace_uris": parsed, "project_id": pid or "", "parent_id": parent_id or None}
        con.close()
    except sqlite3.Error:
        pass
    return out


def collect_gemini():
    out = {}
    root = os.environ.get("GEMINI_DATA_DIR", os.path.join(HOME, ".gemini", "tmp"))
    if not os.path.isdir(root):
        return out
    for proj in os.listdir(root):
        pdir = os.path.join(root, proj)
        if not os.path.isdir(pdir):
            continue
        pr_file = os.path.join(pdir, ".project_root")
        project_root = None
        if os.path.exists(pr_file):
            try:
                project_root = open(pr_file).read().strip()
            except OSError:
                pass
        chats = os.path.join(pdir, "chats")
        if not os.path.isdir(chats):
            continue
        for dirpath, _dn, fns in os.walk(chats):
            for fn in fns:
                if fn.endswith(".json") or fn.endswith(".jsonl"):
                    fp = os.path.join(dirpath, fn)
                    sid = None
                    try:
                        if fn.endswith(".jsonl"):
                            with open(fp, "r", errors="replace") as f:
                                line = f.readline()
                                if line:
                                    sid = json.loads(line).get("sessionId")
                        else:
                            with open(fp, "r", errors="replace") as f:
                                data = json.load(f)
                                if isinstance(data, dict):
                                    sid = data.get("sessionId")
                    except (OSError, ValueError):
                        pass
                    if not sid:
                        sid = os.path.splitext(fn)[0]
                    out[sid] = {"project_root": project_root, "tmp_name": proj}
    return out


def collect_copilot():
    out = {}
    cp_home = os.environ.get("COPILOT_HOME", os.path.join(HOME, ".copilot"))
    db = os.path.join(cp_home, "session-store.db")
    if os.path.exists(db):
        try:
            con = open_sqlite_ro(db)
            for sid, cwd, repo in con.execute("SELECT id, cwd, repository FROM sessions"):
                out[sid] = {"cwd": cwd, "repository": repo}
            con.close()
        except sqlite3.Error:
            pass
    sroot = os.path.join(cp_home, "session-state")
    if os.path.isdir(sroot):
        for sid in os.listdir(sroot):
            ef = os.path.join(sroot, sid, "events.jsonl")
            if not os.path.exists(ef):
                continue
            if sid in out and out[sid].get("cwd"):
                continue
            try:
                with open(ef, "r", errors="replace") as f:
                    for i in range(10):
                        line = f.readline()
                        if not line:
                            break
                        obj = json.loads(line)
                        if obj.get("type") == "session.start":
                            ctx = (obj.get("data") or {}).get("context") or {}
                            out.setdefault(sid, {})["cwd"] = ctx.get("cwd")
                            break
            except (OSError, ValueError):
                pass
    return out


def collect_opencode():
    out = {}
    db = os.path.join(os.environ.get("OPENCODE_DATA_DIR", os.path.join(HOME, ".local", "share", "opencode")), "opencode.db")
    if not os.path.exists(db):
        return out
    try:
        con = open_sqlite_ro(db)
        for tbl in ("session_v2", "session"):
            try:
                for sid, directory, parent_id, cost, ti, to, tr, tcr, tcw in con.execute(
                    f"SELECT id, directory, parent_id, cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write FROM {tbl}"
                ):
                    out[sid] = {
                        "directory": directory,
                        "parent_id": parent_id,
                        "cost": cost or 0,
                        "tokens": {
                            "input": ti or 0,
                            "output": to or 0,
                            "reasoning": tr or 0,
                            "cache_read": tcr or 0,
                            "cache_write": tcw or 0,
                        },
                    }
            except sqlite3.Error:
                continue
        con.close()
    except sqlite3.Error:
        pass
    return out


def collect_lmstudio():
    cdir = os.path.join(HOME, ".lmstudio", "conversations")
    if not os.path.isdir(cdir):
        return {"conversation_count": 0, "total_bytes": 0}
    files = glob.glob(os.path.join(cdir, "*.conversation.json"))
    total_bytes = sum(os.path.getsize(f) for f in files if os.path.exists(f))
    return {"conversation_count": len(files), "total_bytes": total_bytes}


def collect_git_remotes(cfg):
    remotes = {}
    bases = cfg["org_dirs"] or [os.path.join(HOME, "Projects")]
    for base in bases:
        if not os.path.isdir(base):
            continue
        for entry in os.listdir(base):
            p = os.path.join(base, entry)
            if not os.path.isdir(p) or not os.path.exists(os.path.join(p, ".git")):
                continue
            try:
                r = subprocess.run(
                    ["git", "-C", p, "remote", "get-url", "origin"],
                    capture_output=True,
                    text=True,
                    timeout=2,
                )
                if r.returncode == 0:
                    url = r.stdout.strip()
                    m = re.search(r"[:/]([^/:]+/[^/]+?)(?:\.git)?$", url)
                    if m:
                        remotes[p] = m.group(1)
            except (OSError, subprocess.SubprocessError):
                continue
    return remotes


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--config-json", default=os.environ.get("TOKEN_COST_META_CONFIG", ""))
    args = ap.parse_args()

    raw_cfg = {}
    if args.config_json and os.path.exists(args.config_json):
        with open(args.config_json) as f:
            raw_cfg = json.load(f)
    elif os.environ.get("TOKEN_COST_META_CONFIG_JSON"):
        raw_cfg = json.loads(os.environ["TOKEN_COST_META_CONFIG_JSON"])

    cfg = build_config(raw_cfg)
    zstd_bin = find_zstd()
    host = subprocess.run(["hostname", "-s"], capture_output=True, text=True).stdout.strip()
    data = {
        "device": host,
        "zstd_available": bool(zstd_bin),
        "claude": collect_claude(cfg),
        "codex": collect_codex(zstd_bin, cfg),
        "antigravity": collect_antigravity(),
        "gemini": collect_gemini(),
        "copilot": collect_copilot(),
        "opencode": collect_opencode(),
        "lmstudio": collect_lmstudio(),
        "git_remotes": collect_git_remotes(cfg),
    }
    json.dump(data, sys.stdout)


if __name__ == "__main__":
    main()
