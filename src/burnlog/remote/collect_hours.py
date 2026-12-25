#!/usr/bin/env python3
"""Fast active-minute collector across all agent transcripts on one host.

Uses byte regex extraction (no json.loads overhead) and buckets timestamps into
1-minute UTC epoch bins. Runs on Python 3.9+ so it can execute over SSH.

Outputs JSON:
  {
    "device": "...",
    "by_agent_mins": {"claude": [epoch_min, ...], ...},
    "session_active_mins": {"claude": {sid: active_mins_bridged_15m}, ...},
    "files_scanned": N
  }
"""

import calendar
import json
import os
import re
import socket
import sqlite3
import subprocess
import sys
from collections import defaultdict

try:
    from compression import zstd as _stdlib_zstd
except ImportError:
    _stdlib_zstd = None

HOME = os.path.expanduser("~")
# Matches ISO-8601 UTC timestamps inside JSON/JSONL without decoding JSON.
TS_RE = re.compile(rb'"timestamp"\s*:\s*"(20\d\d)-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})')
UUID_RE = re.compile(r"([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$", re.IGNORECASE)
CHUNK_BYTES = 4 * 1024 * 1024
CARRY_BYTES = 64


def find_zstd():
    for cand in ("/opt/homebrew/bin/zstd", "/usr/local/bin/zstd", "zstd"):
        try:
            if subprocess.run([cand, "--version"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0:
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


# Tiny cache so we only call calendar.timegm once per (year, month, day).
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
        total += diff if diff <= max_gap else 1
        prev = cur
    return total


def _scan_stream(reader, out_set, chunk_bytes=CHUNK_BYTES):
    tail = b""
    while True:
        chunk = reader.read(chunk_bytes)
        if not chunk:
            break
        buf = tail + chunk
        extract_mins_from_bytes(buf, out_set)
        tail = buf[-CARRY_BYTES:]


def scan_file(fp, zstd_bin, out_set, chunk_bytes=CHUNK_BYTES):
    try:
        if fp.endswith(".zst"):
            if _stdlib_zstd is not None:
                with _stdlib_zstd.open(fp, "rb") as f:
                    _scan_stream(f, out_set, chunk_bytes=chunk_bytes)
                return
            if not zstd_bin:
                return
            proc = subprocess.Popen([zstd_bin, "-dc", fp], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            try:
                _scan_stream(proc.stdout, out_set, chunk_bytes=chunk_bytes)
            finally:
                proc.stdout.close()
                proc.wait()
        else:
            with open(fp, "rb") as f:
                _scan_stream(f, out_set, chunk_bytes=chunk_bytes)
    except OSError:
        return


def collect_hours(zstd_bin=None, host=None):
    if zstd_bin is None and _stdlib_zstd is None:
        zstd_bin = find_zstd()
    host = host or socket.gethostname().split(".")[0]
    by_agent_mins = defaultdict(set)
    sess_mins_map = defaultdict(lambda: defaultdict(set))
    files_scanned = 0

    claude_dir = os.environ.get("CLAUDE_CONFIG_DIR", os.path.join(HOME, ".claude"))
    codex_home = os.environ.get("CODEX_HOME", os.path.join(HOME, ".codex"))
    copilot_home = os.environ.get("COPILOT_HOME", os.path.join(HOME, ".copilot"))
    gemini_dir = os.environ.get("GEMINI_DATA_DIR", os.path.join(HOME, ".gemini", "tmp"))
    opencode_dir = os.environ.get("OPENCODE_DATA_DIR", os.path.join(HOME, ".local", "share", "opencode"))

    # 1. Claude Code (top-level + nested subagents rolled into parent session_id)
    croot = os.path.join(claude_dir, "projects")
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
        xroot = os.path.join(codex_home, sub)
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
    cp_root = os.path.join(copilot_home, "session-state")
    if os.path.isdir(cp_root):
        for sid in os.listdir(cp_root):
            ef = os.path.join(cp_root, sid, "events.jsonl")
            if os.path.exists(ef):
                s_set = sess_mins_map["copilot"][sid]
                scan_file(ef, zstd_bin, s_set)
                by_agent_mins["copilot"].update(s_set)
                files_scanned += 1

    # 4. Gemini CLI
    if os.path.isdir(gemini_dir):
        for dp, _dn, fns in os.walk(gemini_dir):
            if "chats" not in dp.split(os.sep):
                continue
            for fn in fns:
                if fn.endswith(".json") or fn.endswith(".jsonl"):
                    sid = os.path.splitext(fn)[0]
                    s_set = sess_mins_map["gemini"][sid]
                    scan_file(os.path.join(dp, fn), zstd_bin, s_set)
                    by_agent_mins["gemini"].update(s_set)
                    files_scanned += 1

    # 5. OpenCode (ms timestamps in session_v2 or legacy session)
    oc_db = os.path.join(opencode_dir, "opencode.db")
    if os.path.exists(oc_db):
        try:
            con = open_sqlite_ro(oc_db)
            for tbl in ("session_v2", "session"):
                try:
                    for sid, tc_ms, tu_ms in con.execute(f"SELECT id, time_created, time_updated FROM {tbl}"):
                        s_set = sess_mins_map["opencode"][sid]
                        if tc_ms:
                            s_set.add(int(tc_ms) // 60000)
                        if tu_ms:
                            s_set.add(int(tu_ms) // 60000)
                        by_agent_mins["opencode"].update(s_set)
                except sqlite3.Error:
                    continue
            con.close()
        except sqlite3.Error:
            pass

    session_active = {
        ag: {sid: bridged_minutes(s_set, 15) for sid, s_set in smap.items() if s_set}
        for ag, smap in sess_mins_map.items()
    }

    return {
        "device": host,
        "files_scanned": files_scanned,
        "by_agent_mins": {ag: sorted(s) for ag, s in by_agent_mins.items()},
        "session_active_mins": session_active,
    }


def main():
    json.dump(collect_hours(), sys.stdout)


if __name__ == "__main__":
    main()
