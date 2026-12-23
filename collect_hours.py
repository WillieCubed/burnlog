#!/usr/bin/env python3
"""Fast active-minute collector across all agent transcripts on one Mac.

Uses byte regex extraction (no json.loads overhead) and buckets timestamps into
1-minute UTC epoch bins. Runs on macOS Python 3.9+ so it can execute over SSH.

Outputs JSON:
  {
    "device": "...",
    "by_agent_mins": {"claude": [epoch_min, ...], ...},
    "session_active_mins": {"claude": {sid: active_mins_bridged_15m}, ...},
    "raw_session_count": {"claude": N, ...},
    "files_scanned": N
  }
"""

import calendar
import json
import os
import re
import sqlite3
import subprocess
import sys
from collections import defaultdict

HOME = os.path.expanduser("~")
# Matches ISO-8601 UTC timestamps inside JSON/JSONL without decoding JSON.
TS_RE = re.compile(rb'"timestamp"\s*:\s*"(202[4-7])-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})')
UUID_RE = re.compile(r"([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$", re.IGNORECASE)


def find_zstd():
    for cand in ("/opt/homebrew/bin/zstd", "/usr/local/bin/zstd", "zstd"):
        try:
            if subprocess.run([cand, "--version"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0:
                return cand
        except OSError:
            continue
    return None


# Tiny cache so we only call calendar.timegm once per (year, month, day)
_day_cache = {}


def epoch_min(y, mo, d, h, mi):
    key = (y, mo, d)
    day_base = _day_cache.get(key)
    if day_base is None:
        day_base = calendar.timegm((y, mo, d, 0, 0, 0, 0, 0, 0)) // 60
        _day_cache[key] = day_base
    return day_base + h * 60 + mi


def extract_mins_from_bytes(data, out_set):
    for m in TS_RE.finditer(data):
        y, mo, d, h, mi = int(m.group(1)), int(m.group(2)), int(m.group(3)), int(m.group(4)), int(m.group(5))
        out_set.add(epoch_min(y, mo, d, h, mi))


def bridged_minutes(min_set, max_gap=15):
    if not min_set:
        return 0
    s = sorted(min_set)
    total = 1
    prev = s[0]
    for cur in s[1:]:
        diff = cur - prev
        if diff <= max_gap:
            total += diff
        else:
            total += 1
        prev = cur
    return total


def scan_file(fp, zstd_bin, out_set):
    try:
        if fp.endswith(".zst"):
            if not zstd_bin:
                return
            proc = subprocess.Popen([zstd_bin, "-dc", fp], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            try:
                while True:
                    chunk = proc.stdout.read(4 * 1024 * 1024)
                    if not chunk:
                        break
                    extract_mins_from_bytes(chunk, out_set)
            finally:
                proc.stdout.close()
                proc.wait()
        else:
            with open(fp, "rb") as f:
                while True:
                    chunk = f.read(4 * 1024 * 1024)
                    if not chunk:
                        break
                    extract_mins_from_bytes(chunk, out_set)
    except OSError:
        return


def main():
    zstd_bin = find_zstd()
    host = subprocess.run(["hostname", "-s"], capture_output=True, text=True).stdout.strip()
    by_agent_mins = defaultdict(set)
    sess_mins_map = defaultdict(lambda: defaultdict(set))
    files_scanned = 0

    # 1. Claude Code (top-level + nested subagents rolled into parent session_id)
    croot = os.path.join(HOME, ".claude", "projects")
    if os.path.isdir(croot):
        for dp, _dn, fns in os.walk(croot):
            parts = os.path.relpath(dp, croot).split(os.sep)
            for fn in fns:
                if not fn.endswith(".jsonl"):
                    continue
                sid = parts[1] if (len(parts) >= 2 and "subagents" in parts) else fn[:-6]
                s_set = sess_mins_map["claude"][sid]
                scan_file(os.path.join(dp, fn), zstd_bin, s_set)
                files_scanned += 1
        for sid, s_set in sess_mins_map["claude"].items():
            by_agent_mins["claude"].update(s_set)

    # 2. Codex (sessions + archived_sessions)
    for sub in ("sessions", "archived_sessions"):
        xroot = os.path.join(HOME, ".codex", sub)
        if not os.path.exists(xroot):
            continue
        for dp, _dn, fns in os.walk(xroot, followlinks=True):
            for fn in fns:
                if not (fn.endswith(".jsonl") or fn.endswith(".jsonl.zst")):
                    continue
                stem = fn[:-10] if fn.endswith(".jsonl.zst") else fn[:-6]
                m = UUID_RE.search(stem)
                sid = m.group(1).lower() if m else stem
                s_set = sess_mins_map["codex"][sid]
                scan_file(os.path.join(dp, fn), zstd_bin, s_set)
                files_scanned += 1
    for sid, s_set in sess_mins_map["codex"].items():
        by_agent_mins["codex"].update(s_set)

    # 3. GitHub Copilot
    cp_root = os.path.join(HOME, ".copilot", "session-state")
    if os.path.isdir(cp_root):
        for sid in os.listdir(cp_root):
            ef = os.path.join(cp_root, sid, "events.jsonl")
            if os.path.exists(ef):
                s_set = sess_mins_map["copilot"][sid]
                scan_file(ef, zstd_bin, s_set)
                by_agent_mins["copilot"].update(s_set)
                files_scanned += 1

    # 4. Gemini CLI
    groot = os.path.join(HOME, ".gemini", "tmp")
    if os.path.isdir(groot):
        for dp, _dn, fns in os.walk(groot):
            if "chats" not in dp.split(os.sep):
                continue
            for fn in fns:
                if fn.endswith(".json") or fn.endswith(".jsonl"):
                    sid = os.path.splitext(fn)[0]
                    s_set = sess_mins_map["gemini"][sid]
                    scan_file(os.path.join(dp, fn), zstd_bin, s_set)
                    by_agent_mins["gemini"].update(s_set)
                    files_scanned += 1

    # 5. OpenCode (ms timestamps in session_message / session_v2)
    oc_db = os.path.join(HOME, ".local", "share", "opencode", "opencode.db")
    if os.path.exists(oc_db):
        try:
            con = sqlite3.connect(f"file:{oc_db}?mode=ro", uri=True)
            for sid, tc_ms, tu_ms in con.execute("SELECT id, time_created, time_updated FROM session_v2"):
                s_set = sess_mins_map["opencode"][sid]
                if tc_ms:
                    s_set.add(int(tc_ms) // 60000)
                if tu_ms:
                    s_set.add(int(tu_ms) // 60000)
                by_agent_mins["opencode"].update(s_set)
            con.close()
        except sqlite3.Error:
            pass

    # Compute bridged active minutes per session (gap <= 15m)
    session_active = {
        ag: {sid: bridged_minutes(s_set, 15) for sid, s_set in smap.items() if s_set}
        for ag, smap in sess_mins_map.items()
    }

    out = {
        "device": host,
        "files_scanned": files_scanned,
        "by_agent_mins": {ag: sorted(s) for ag, s in by_agent_mins.items()},
        "session_active_mins": session_active,
    }
    json.dump(out, sys.stdout)


if __name__ == "__main__":
    main()
