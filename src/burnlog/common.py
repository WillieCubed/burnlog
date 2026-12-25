"""Shared formatting, time, SQLite, zstd, and path helpers."""

import datetime as dt
import os
import re
import sqlite3
import subprocess
import time

try:
    from compression import zstd as _stdlib_zstd
except ImportError:
    _stdlib_zstd = None

HOME = os.path.expanduser("~")
UUID_RE = re.compile(
    r"([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$",
    re.IGNORECASE,
)

# Relative per-token weights used solely to allocate a split session's exact
# ccusage cost (or per-model modelBreakdowns cost) across its turn buckets.
COST_WEIGHTS = {
    "input": 1.0,
    "cache_write": 1.25,
    "cache_read": 0.1,
    "output": 5.0,
    "reasoning": 5.0,
}


def has_stdlib_zstd():
    return _stdlib_zstd is not None


def default_config_dir():
    xdg = os.environ.get("XDG_CONFIG_HOME", os.path.join(HOME, ".config"))
    primary = os.path.join(xdg, "burnlog")
    legacy = os.path.join(xdg, "token-cost")
    if not os.path.exists(primary) and os.path.exists(legacy):
        return legacy
    return primary


def default_cache_dir():
    return os.path.join(os.environ.get("XDG_CACHE_HOME", os.path.join(HOME, ".cache")), "burnlog", "reports")


def default_manifest_path():
    cand = os.path.join(default_config_dir(), "projects.toml")
    if os.path.exists(cand):
        return cand
    repo_root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    return os.path.join(repo_root, "projects.example.toml")


def expand_home(path, home=None):
    if not path:
        return ""
    base = home or HOME
    if path.startswith("~/"):
        return os.path.join(base, path[2:])
    if path == "~":
        return base
    return path


def normalize_home_tilde(path, home=None):
    """Normalize a path or file:// URI to POSIX form using ~/ for home prefixes."""
    if not path:
        return ""
    cleaned = path[7:].replace("%20", " ") if path.startswith("file://") else path
    cleaned = cleaned.replace("\\", "/")
    if cleaned not in ("/", "~"):
        cleaned = cleaned.rstrip("/")
    if cleaned == "~" or cleaned.startswith("~/"):
        return cleaned
    low = cleaned.lower()
    candidates = []
    for base in (home, HOME):
        if not base:
            continue
        b = base.replace("\\", "/").rstrip("/")
        if b and b not in candidates:
            candidates.append(b)
    for base in sorted(candidates, key=len, reverse=True):
        blow = base.lower()
        if low == blow:
            return "~"
        if low.startswith(blow + "/"):
            return "~/" + cleaned[len(base) + 1:]
    return cleaned


def canonical_session_id(agent, period):
    if agent == "codex":
        match = UUID_RE.search(period)
        return match.group(1).lower() if match else period
    return period


def token_weight(tokens):
    return sum((tokens.get(k) or 0) * w for k, w in COST_WEIGHTS.items())


def parse_date(row):
    meta = row.get("metadata") or {}
    stamp = meta.get("lastActivity") or meta.get("firstActivity") or ""
    return stamp[:10] if len(stamp) >= 10 else ""


def parse_ts(stamp):
    if not stamp or not isinstance(stamp, str):
        return None
    try:
        return dt.datetime.fromisoformat(stamp.replace("Z", "+00:00")).timestamp()
    except ValueError:
        return None


def parse_duration_seconds(spec):
    if not spec:
        return None
    match = re.fullmatch(r"\s*(\d+(?:\.\d+)?)\s*([smhd])\s*", str(spec).lower())
    if not match:
        raise ValueError(f"Invalid duration '{spec}'. Use e.g. 30m, 6h, 2d.")
    mult = {"s": 1, "m": 60, "h": 3600, "d": 86400}[match.group(2)]
    return float(match.group(1)) * mult


def fmt_usd(value):
    return f"${value:,.2f}"


def fmt_tok(value):
    if value >= 1e9:
        return f"{value / 1e9:.2f}B"
    if value >= 1e6:
        return f"{value / 1e6:.1f}M"
    if value >= 1e3:
        return f"{value / 1e3:.1f}K"
    return f"{int(value)}"


def fmt_age(path):
    if not os.path.exists(path):
        return "missing"
    secs = max(0, time.time() - os.path.getmtime(path))
    if secs < 60:
        return f"{int(secs)}s ago"
    if secs < 3600:
        return f"{int(secs // 60)}m ago"
    if secs < 86400:
        return f"{secs / 3600:.1f}h ago"
    return f"{secs / 86400:.1f}d ago"


def bridged_minutes(min_set, max_gap=15):
    if not min_set:
        return 0
    ordered = sorted(min_set)
    total = 1
    prev = ordered[0]
    for cur in ordered[1:]:
        diff = cur - prev
        total += diff if diff <= max_gap else 1
        prev = cur
    return total


def active_seconds_merged(timestamps, max_gap=900):
    if not timestamps:
        return 0.0
    ordered = sorted(timestamps)
    total = 0.0
    prev = ordered[0]
    for cur in ordered[1:]:
        if 0 < cur - prev <= max_gap:
            total += cur - prev
        prev = cur
    return total


def find_zstd():
    for cand in ("/opt/homebrew/bin/zstd", "/usr/local/bin/zstd", "zstd"):
        try:
            proc = subprocess.run([cand, "--version"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            if proc.returncode == 0:
                return cand
        except OSError:
            continue
    return None


def open_lines(path, zstd_bin=None):
    if path.endswith(".zst"):
        if _stdlib_zstd is not None:
            with _stdlib_zstd.open(path, "rt", encoding="utf-8", errors="replace") as handle:
                for line in handle:
                    yield line
            return
        if not zstd_bin:
            return
        proc = subprocess.Popen(
            [zstd_bin, "-dc", path],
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
        with open(path, "r", errors="replace") as handle:
            for line in handle:
                yield line


def open_sqlite_ro(path):
    try:
        con = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
        con.execute("SELECT 1 FROM sqlite_master LIMIT 1").fetchall()
        return con
    except sqlite3.Error:
        return sqlite3.connect(f"file:{path}?mode=ro&immutable=1", uri=True)
