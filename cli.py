#!/usr/bin/env python3
"""Unified CLI entrypoint for token-cost.

Subcommands:
  report  Aggregate cost and tokens by org, product, or repo across all devices
  doctor  Check runtimes, configs, SSH hosts, cache age, and auto-delete settings
  init    Auto-generate starter projects.toml and devices.toml from local repos
  group   Interactively assign top unmapped paths into projects.toml
  top     Show the most expensive sessions and their opening prompt or title
  hours   Compute unioned active wall-clock hours and USD/hr across devices
  tools   Break down Claude Code and Codex tool-call spend and CI/log waste
"""

import argparse
import base64
import datetime as dt
import json
import os
import re
import shlex
import shutil
import sqlite3
import subprocess
import sys
import time
import tomllib
from collections import defaultdict

ROOT = os.path.dirname(os.path.abspath(__file__))
if ROOT not in sys.path:
    sys.path.insert(0, ROOT)

import token_cost as tc

HOME = os.path.expanduser("~")
DEFAULT_CONFIG_DIR = os.path.join(os.environ.get("XDG_CONFIG_HOME", os.path.join(HOME, ".config")), "token-cost")
DEFAULT_CACHE_DIR = os.path.join(os.environ.get("XDG_CACHE_HOME", os.path.join(HOME, ".cache")), "token-cost", "reports")


def parse_duration_seconds(spec):
    if not spec:
        return None
    m = re.fullmatch(r"\s*(\d+(?:\.\d+)?)\s*([smhd])\s*", str(spec).lower())
    if not m:
        raise ValueError(f"Invalid duration '{spec}'. Use e.g. 30m, 6h, 2d.")
    val = float(m.group(1))
    mult = {"s": 1, "m": 60, "h": 3600, "d": 86400}[m.group(2)]
    return val * mult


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


def is_stale(path, refresh=False, max_age_secs=None):
    if refresh or not os.path.exists(path) or os.path.getsize(path) == 0:
        return True
    if max_age_secs is not None:
        return (time.time() - os.path.getmtime(path)) > max_age_secs
    return False


def load_devices_config(devices_path):
    with open(devices_path, "rb") as f:
        cfg = tomllib.load(f)
    cache_dir = os.environ.get("TOKEN_COST_CACHE") or cfg.get("cache_dir") or DEFAULT_CACHE_DIR
    cache_dir = os.path.expanduser(cache_dir)
    devices = cfg.get("devices") or []
    return cache_dir, devices


def ensure_device_report_cache(devices_path, manifest_path, refresh=False, max_age_secs=None):
    cache_dir, devices = load_devices_config(devices_path)
    os.makedirs(cache_dir, exist_ok=True)
    manifest = tc.Manifest(manifest_path)
    meta_cfg_json = json.dumps(manifest.meta_collector_config())
    b64_cfg = base64.b64encode(meta_cfg_json.encode("utf-8")).decode("ascii")
    collect_meta_path = os.path.join(ROOT, "collect_meta.py")

    sources = []
    ages = {}
    for d in devices:
        name = d["name"]
        is_local = bool(d.get("local"))
        ssh_host = d.get("ssh_host") or ""
        cc_cmd = d.get("ccusage_cmd") or ["npx", "-y", "ccusage@latest", "session", "--json", "--by-agent"]
        cc_out = os.path.join(cache_dir, f"{name}-ccusage.json")
        meta_out = os.path.join(cache_dir, f"{name}-meta.json")

        if is_stale(cc_out, refresh=refresh, max_age_secs=max_age_secs):
            print(f"[token-cost] Collecting ccusage from {name}...", file=sys.stderr, flush=True)
            with open(cc_out, "wb") as out_f:
                if is_local:
                    subprocess.run(cc_cmd, stdout=out_f, check=True)
                else:
                    remote_cmd = " ".join(shlex.quote(x) for x in cc_cmd)
                    subprocess.run(
                        ["ssh", "-n", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", ssh_host, remote_cmd],
                        stdout=out_f,
                        check=True,
                    )

        if is_stale(meta_out, refresh=refresh, max_age_secs=max_age_secs):
            print(f"[token-cost] Collecting metadata from {name}...", file=sys.stderr, flush=True)
            with open(meta_out, "wb") as out_f:
                if is_local:
                    env = dict(os.environ)
                    env["TOKEN_COST_META_CONFIG_JSON"] = meta_cfg_json
                    subprocess.run([sys.executable, collect_meta_path], stdout=out_f, env=env, check=True)
                else:
                    remote_cmd = f"TOKEN_COST_META_CONFIG_JSON=\"$(printf '%s' '{b64_cfg}' | base64 -d)\" python3 -"
                    with open(collect_meta_path, "rb") as src_f:
                        subprocess.run(
                            ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", ssh_host, remote_cmd],
                            stdin=src_f,
                            stdout=out_f,
                            check=True,
                        )

        sources.append((name, cc_out, meta_out))
        ages[name] = {"ccusage": fmt_age(cc_out), "meta": fmt_age(meta_out)}
    return sources, ages, cache_dir, devices


def check_retention_settings():
    warnings = []
    info = {}
    claude_settings = os.path.join(os.environ.get("CLAUDE_CONFIG_DIR", os.path.join(HOME, ".claude")), "settings.json")
    if os.path.exists(claude_settings):
        try:
            with open(claude_settings) as f:
                data = json.load(f)
            days = data.get("cleanupPeriodDays")
            info["claude_cleanup_period_days"] = days if days is not None else "default(30)"
            if days is None or (isinstance(days, (int, float)) and days <= 30):
                warnings.append("Claude Code cleanupPeriodDays is unset (default 30d) or <= 30d; older sessions may be deleted.")
        except (OSError, ValueError):
            info["claude_cleanup_period_days"] = "unreadable"

    gemini_settings = os.path.join(HOME, ".gemini", "settings.json")
    if os.path.exists(gemini_settings):
        try:
            with open(gemini_settings) as f:
                data = json.load(f)
            sr = ((data.get("general") or {}).get("sessionRetention")) or {}
            enabled = bool(sr.get("enabled"))
            info["gemini_session_retention"] = {"enabled": enabled, "maxAge": sr.get("maxAge")}
            if enabled:
                warnings.append(f"Gemini CLI sessionRetention is enabled (maxAge={sr.get('maxAge')}); old chats will be auto-deleted.")
        except (OSError, ValueError):
            info["gemini_session_retention"] = "unreadable"
    return info, warnings


def cmd_doctor(args):
    report = {
        "python": sys.version.split()[0],
        "python_ok": sys.version_info >= (3, 11),
        "zstd": shutil.which("zstd") or ("/opt/homebrew/bin/zstd" if os.path.exists("/opt/homebrew/bin/zstd") else None),
        "bunx": shutil.which("bunx"),
        "npx": shutil.which("npx"),
        "manifest_path": args.manifest,
        "manifest_exists": os.path.exists(args.manifest),
        "devices_path": args.devices,
        "devices_exists": os.path.exists(args.devices),
        "devices": [],
        "retention": {},
        "warnings": [],
    }
    if not report["python_ok"]:
        report["warnings"].append(f"Python {report['python']} < 3.11; tomllib requires Python 3.11+.")
    if not report["zstd"]:
        report["warnings"].append("zstd not found in PATH; compressed Codex .jsonl.zst rollouts cannot be split.")
    if not report["bunx"] and not report["npx"]:
        report["warnings"].append("Neither bunx nor npx found; ccusage cannot run automatically.")
    if not report["manifest_exists"]:
        report["warnings"].append(f"Missing manifest: {args.manifest}. Run `token-cost init`.")
    if not report["devices_exists"]:
        report["warnings"].append(f"Missing devices config: {args.devices}. Run `token-cost init`.")

    if report["devices_exists"]:
        cache_dir, devices = load_devices_config(args.devices)
        report["cache_dir"] = cache_dir
        for d in devices:
            name = d["name"]
            is_local = bool(d.get("local"))
            ssh_host = d.get("ssh_host") or ""
            entry = {
                "name": name,
                "local": is_local,
                "ssh_host": ssh_host or None,
                "ccusage_cache": fmt_age(os.path.join(cache_dir, f"{name}-ccusage.json")),
                "meta_cache": fmt_age(os.path.join(cache_dir, f"{name}-meta.json")),
                "hours_cache": fmt_age(os.path.join(cache_dir, f"{name}-hours.json")),
                "reachable": is_local,
                "error": None,
            }
            if not is_local and not args.offline:
                r = subprocess.run(
                    ["ssh", "-n", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", ssh_host, "python3 --version"],
                    capture_output=True,
                    text=True,
                )
                entry["reachable"] = r.returncode == 0
                if r.returncode != 0:
                    entry["error"] = (r.stderr or r.stdout).strip().splitlines()[0] if (r.stderr or r.stdout).strip() else "ssh failed"
                    report["warnings"].append(f"Device '{name}' ({ssh_host}) unreachable: {entry['error']}")
                else:
                    entry["remote_python"] = (r.stdout or r.stderr).strip()
            report["devices"].append(entry)

    ret_info, ret_warns = check_retention_settings()
    report["retention"] = ret_info
    report["warnings"].extend(ret_warns)

    if args.format == "json":
        json.dump(report, sys.stdout, indent=2)
        print()
        return

    print(f"Python:   {report['python']} ({'ok' if report['python_ok'] else 'need >=3.11'})")
    print(f"zstd:     {report['zstd'] or 'MISSING'}")
    print(f"ccusage:  bunx={report['bunx'] or 'missing'}  npx={report['npx'] or 'missing'}")
    print(f"Manifest: {report['manifest_path']} ({'ok' if report['manifest_exists'] else 'MISSING'})")
    print(f"Devices:  {report['devices_path']} ({'ok' if report['devices_exists'] else 'MISSING'})")
    if report["devices"]:
        print("\nDevices:")
        for d in report["devices"]:
            status = "local" if d["local"] else ("ok" if d["reachable"] else f"FAIL ({d['error']})")
            print(f"  {d['name']:<16} {status:<28} ccusage={d['ccusage_cache']}  meta={d['meta_cache']}  hours={d['hours_cache']}")
    if report["retention"]:
        print("\nAuto-delete retention:")
        for k, v in report["retention"].items():
            print(f"  {k}: {v}")
    if report["warnings"]:
        print("\nWarnings:")
        for w in report["warnings"]:
            print(f"  - {w}")


def discover_repos_for_init(projects_root):
    """Discover (org, repo, path, remote) entries under projects_root."""
    found = []
    orgs = []
    umbrellas = []
    if not os.path.isdir(projects_root):
        return orgs, umbrellas, found

    for entry in sorted(os.listdir(projects_root)):
        if entry.startswith("."):
            continue
        p = os.path.join(projects_root, entry)
        if not os.path.isdir(p):
            continue
        if os.path.exists(os.path.join(p, ".git")):
            rem = _git_remote(p)
            org = "personal"
            if org not in orgs:
                orgs.append(org)
            found.append((org, entry, entry, p, rem))
            continue

        # Treat as an org directory containing repos
        org_slug = re.sub(r"[^a-z0-9]+", "-", entry.lower()).strip("-") or entry.lower()
        sub_repos = []
        for sub in sorted(os.listdir(p)):
            if sub.startswith("."):
                continue
            sp = os.path.join(p, sub)
            if not os.path.isdir(sp):
                continue
            rem = _git_remote(sp) if os.path.exists(os.path.join(sp, ".git")) else None
            sub_repos.append((org_slug, sub, sub, sp, rem))
        if sub_repos:
            if org_slug not in orgs:
                orgs.append(org_slug)
            umbrellas.append((p, org_slug))
            found.extend(sub_repos)
    return orgs, umbrellas, found


def _git_remote(repo_path):
    try:
        r = subprocess.run(
            ["git", "-C", repo_path, "remote", "get-url", "origin"],
            capture_output=True,
            text=True,
            timeout=2,
        )
        if r.returncode == 0:
            url = r.stdout.strip()
            m = re.search(r"[:/]([^/:]+/[^/]+?)(?:\.git)?$", url)
            if m:
                return m.group(1)
    except (OSError, subprocess.SubprocessError):
        pass
    return None


def _tilde(path):
    if path == HOME:
        return "~"
    if path.startswith(HOME + os.sep):
        return "~" + path[len(HOME):]
    return path


def render_toml_manifest(orgs, umbrellas, repos, org_dirs):
    lines = ["# Generated by `token-cost init`. Customize org/product groupings as needed.", ""]
    for org in orgs:
        lines.append(f"[orgs.{org}]")
        lines.append(f'label = "{org}"')
        lines.append("")
    lines.append("[discovery]")
    lines.append("org_dirs = [")
    for od in org_dirs:
        lines.append(f'  "{_tilde(od)}",')
    lines.append("]")
    lines.append('worktree_roots = ["~/.codex/worktrees", "~/.gemini/antigravity/worktrees"]')
    lines.append("extra_path_prefixes = []")
    lines.append("")
    lines.append("[umbrella]")
    lines.append("paths = [")
    for up, uorg in umbrellas:
        lines.append(f'  {{ path = "{_tilde(up)}", org = "{uorg}" }},')
    lines.append('  { path = "~/Projects", org = "cross-org" },')
    lines.append('  { path = "~", org = "personal", default_product = "misc", default_repo = "home" },')
    lines.append("]")
    lines.append("")
    lines.append("[[path_rules]]")
    lines.append('contains = "/claude/scratch-workspaces"')
    lines.append('org = "personal"')
    lines.append('product = "misc"')
    lines.append('repo = "claude-desktop-scratch"')
    lines.append("")
    for org, product, repo, path, rem in repos:
        lines.append("[[repos]]")
        lines.append(f'org = "{org}"')
        lines.append(f'product = "{product}"')
        lines.append(f'repo = "{repo}"')
        if rem:
            lines.append(f'remotes = ["{rem}"]')
        lines.append(f'paths = ["{_tilde(path)}"]')
        lines.append(f'names = ["{repo}"]')
        lines.append("")
    return "\n".join(lines)


def cmd_init(args):
    projects_root = os.path.expanduser(args.root)
    orgs, umbrellas, repos = discover_repos_for_init(projects_root)
    org_dirs = [up for up, _ in umbrellas]
    if not orgs:
        orgs = ["personal"]
    manifest_text = render_toml_manifest(orgs, umbrellas, repos, org_dirs)

    host = subprocess.run(["hostname", "-s"], capture_output=True, text=True).stdout.strip() or "local"
    runner = "bunx" if shutil.which("bunx") else "npx"
    cc_cmd = '["bunx", "ccusage@latest", "session", "--json", "--by-agent"]' if runner == "bunx" else '["npx", "-y", "ccusage@latest", "session", "--json", "--by-agent"]'
    devices_text = (
        f'cache_dir = "{DEFAULT_CACHE_DIR}"\n\n'
        f"[[devices]]\n"
        f'name = "{host}"\n'
        f"local = true\n"
        f"ccusage_cmd = {cc_cmd}\n"
    )

    if args.dry_run:
        print(manifest_text)
        return

    os.makedirs(os.path.dirname(args.manifest), exist_ok=True)
    os.makedirs(os.path.dirname(args.devices), exist_ok=True)
    wrote = []
    if not os.path.exists(args.manifest) or args.force:
        with open(args.manifest, "w") as f:
            f.write(manifest_text)
        os.chmod(args.manifest, 0o600)
        wrote.append(args.manifest)
    else:
        print(f"Skipping existing {args.manifest} (pass --force to overwrite).")

    if not os.path.exists(args.devices) or args.force:
        with open(args.devices, "w") as f:
            f.write(devices_text)
        os.chmod(args.devices, 0o600)
        wrote.append(args.devices)
    else:
        print(f"Skipping existing {args.devices} (pass --force to overwrite).")

    print(f"Discovered {len(orgs)} org(s) and {len(repos)} repo(s) under {projects_root}.")
    for p in wrote:
        print(f"Wrote {p}")


def cmd_report(args):
    max_age = parse_duration_seconds(args.max_age) if args.max_age else None
    sources, ages, _cache_dir, _devices = ensure_device_report_cache(
        args.devices, args.manifest, refresh=args.refresh, max_age_secs=max_age
    )
    if args.format == "table":
        age_str = ", ".join(f"{k}: ccusage {v['ccusage']} / meta {v['meta']}" for k, v in ages.items())
        print(f"[cache] {age_str}", file=sys.stderr)

    cmd = [sys.executable, os.path.join(ROOT, "token_cost.py"), "--manifest", args.manifest]
    for name, cc_p, meta_p in sources:
        cmd.extend(["--source", f"{name}:{cc_p}:{meta_p}"])
    if args.since:
        cmd.extend(["--since", args.since])
    if args.until:
        cmd.extend(["--until", args.until])
    if args.device:
        cmd.extend(["--device", args.device])
    if args.agent:
        cmd.extend(["--agent", args.agent])
    cmd.extend(["--level", args.level, "--format", args.format, "--min-cost", str(args.min_cost), "--top-unmapped", str(args.top_unmapped)])
    rc = subprocess.call(cmd)
    sys.exit(rc)


def _format_toml_block_for_rule(hint, org, product, repo, is_umbrella=False):
    clean = hint.replace("umbrella:", "").strip()
    if is_umbrella:
        return f'\n# Add under [umbrella].paths:\n# {{ path = "{clean}", org = "{org}" }}\n'
    return (
        f"\n[[repos]]\n"
        f'org = "{org}"\n'
        f'product = "{product}"\n'
        f'repo = "{repo}"\n'
        f'paths = ["{clean}"]\n'
    )


def _append_umbrella_to_manifest(path, umb_path, org):
    with open(path, "r") as f:
        text = f.read()
    line = f'  {{ path = "{umb_path}", org = "{org}" }},\n'
    if "[umbrella]" in text and "paths = [" in text:
        idx = text.index("paths = [", text.index("[umbrella]"))
        insert_at = text.index("\n", idx) + 1
        text = text[:insert_at] + line + text[insert_at:]
    else:
        text += f"\n[umbrella]\npaths = [\n{line}]\n"
    with open(path, "w") as f:
        f.write(text)


def cmd_group(args):
    sources, _ages, _cache_dir, _devices = ensure_device_report_cache(
        args.devices, args.manifest, refresh=False
    )
    cmd = [sys.executable, os.path.join(ROOT, "token_cost.py"), "--manifest", args.manifest, "--format", "json", "--top-unmapped", str(args.limit)]
    for name, cc_p, meta_p in sources:
        cmd.extend(["--source", f"{name}:{cc_p}:{meta_p}"])
    r = subprocess.run(cmd, capture_output=True, text=True, check=True)
    payload = json.loads(r.stdout)
    unmapped = [u for u in payload.get("unmapped_top", []) if u["hint"].startswith("/") or u["hint"].startswith("umbrella:/")]
    if not unmapped:
        print("No unmapped paths left.")
        return

    manifest = tc.Manifest(args.manifest)
    existing = sorted({(r["key"][0], r["key"][1], r["key"][2]) for r in payload.get("rows", []) if r["key"][0] != "unmapped"})
    print(f"Found {len(unmapped)} unmapped path bucket(s) (sorted by USD cost).")
    print("Commands: <number> existing target | n=org/product/repo | u=org (umbrella) | i=ignore | s=skip | q=quit\n")

    repo_blocks = []
    umbrella_adds = []
    for item in unmapped:
        hint = item["hint"]
        print(f"\n${item['cost']:,.2f}  ({item['sessions']:.1f} sess, agents: {','.join(item['agents'])})")
        print(f"  path: {hint}")
        for idx, (o, p, rp) in enumerate(existing[:12], 1):
            print(f"    {idx:2d}. {o}/{p}/{rp}")
        try:
            ans = input("Action [s]: ").strip()
        except EOFError:
            break
        if not ans or ans.lower() == "s":
            continue
        if ans.lower() == "q":
            break
        if ans.lower() == "i":
            repo_blocks.append(_format_toml_block_for_rule(hint, "ignored", "ignored", "ignored"))
        elif ans.lower().startswith("u="):
            org = ans[2:].strip() or "cross-org"
            umbrella_adds.append((hint.replace("umbrella:", "").strip(), org))
        elif ans.lower().startswith("n="):
            parts = ans[2:].strip().split("/")
            if len(parts) == 2:
                o, p = parts
                rp = p
            elif len(parts) == 3:
                o, p, rp = parts
            else:
                print("Expected n=org/product or n=org/product/repo; skipping.")
                continue
            repo_blocks.append(_format_toml_block_for_rule(hint, o, p, rp))
            if (o, p, rp) not in existing:
                existing.insert(0, (o, p, rp))
        elif ans.isdigit() and 1 <= int(ans) <= min(12, len(existing)):
            o, p, rp = existing[int(ans) - 1]
            repo_blocks.append(_format_toml_block_for_rule(hint, o, p, rp))
        else:
            print("Unrecognized input; skipping.")

    if not repo_blocks and not umbrella_adds:
        print("No changes selected.")
        return

    print("\n=== PLANNED MANIFEST CHANGES ===")
    for up, uorg in umbrella_adds:
        print(f'  [umbrella] {up} -> {uorg}')
    for b in repo_blocks:
        print(b.rstrip())

    if args.dry_run:
        print("\nDry run: manifest unchanged.")
        return

    for up, uorg in umbrella_adds:
        _append_umbrella_to_manifest(args.manifest, up, uorg)
    if repo_blocks:
        with open(args.manifest, "a") as f:
            f.write("\n# Added by `token-cost group`\n" + "".join(repo_blocks))
    print(f"\nUpdated {args.manifest}. Re-run `token-cost report --level org` to verify.")


def _find_session_topic(ag, csid, dev, meta):
    """Best-effort local opening prompt or title for Claude, Codex, and Antigravity."""
    if ag == "codex":
        st = os.path.join(os.environ.get("CODEX_HOME", os.path.join(HOME, ".codex")), "state_5.sqlite")
        if os.path.exists(st):
            try:
                con = sqlite3.connect(f"file:{st}?mode=ro", uri=True)
                r = con.execute("SELECT title FROM threads WHERE id = ?", (csid,)).fetchone()
                con.close()
                if r and r[0]:
                    return " ".join(r[0].split())[:160]
            except sqlite3.Error:
                pass
    elif ag == "antigravity":
        cs = os.path.join(HOME, ".gemini", "antigravity", "conversation_summaries.db")
        if os.path.exists(cs):
            try:
                con = sqlite3.connect(f"file:{cs}?mode=ro", uri=True)
                r = con.execute("SELECT title FROM conversation_summaries WHERE conversation_id = ?", (csid,)).fetchone()
                con.close()
                if r and r[0]:
                    return " ".join(r[0].split())[:160]
            except sqlite3.Error:
                pass
    elif ag == "claude":
        info = meta.get("claude", {}).get(csid) or {}
        pdir = info.get("project_dir")
        if pdir:
            fp = os.path.join(os.environ.get("CLAUDE_CONFIG_DIR", os.path.join(HOME, ".claude")), "projects", pdir, f"{csid}.jsonl")
            if os.path.exists(fp):
                try:
                    with open(fp, "r", errors="replace") as f:
                        for line in f:
                            try:
                                o = json.loads(line)
                            except ValueError:
                                continue
                            if o.get("type") == "user" and not o.get("isMeta"):
                                c = (o.get("message") or {}).get("content")
                                txt = c if isinstance(c, str) else " ".join(b.get("text", "") for b in c if isinstance(b, dict) and b.get("type") == "text") if isinstance(c, list) else ""
                                txt = " ".join(txt.split()).strip()
                                if txt and not txt.startswith("<local-command") and not txt.startswith("Caveat:") and len(txt) > 5:
                                    return txt[:160]
                except OSError:
                    pass
    return ""


def cmd_top(args):
    max_age = parse_duration_seconds(args.max_age) if args.max_age else None
    sources, _ages, _cache_dir, _devices = ensure_device_report_cache(
        args.devices, args.manifest, refresh=args.refresh, max_age_secs=max_age
    )
    manifest = tc.Manifest(args.manifest)
    deduped = {}
    for dev, cc_p, meta_p in sources:
        d = tc.load_device(cc_p, meta_p, dev)
        manifest.add_discovered_remotes(d["meta"].get("git_remotes"))
        for row in d["ccusage"].get("session", []):
            ag = row.get("agent", "unknown")
            if args.agent and ag != args.agent:
                continue
            dt_s = tc.parse_date(row)
            if args.since and dt_s and dt_s < args.since:
                continue
            if args.until and dt_s and dt_s > args.until:
                continue
            csid = tc.canonical_session_id(ag, row.get("period", ""))
            cost = float(row.get("totalCost") or 0.0)
            key = (ag, csid)
            if key not in deduped or cost > deduped[key]["cost"]:
                deduped[key] = {"dev": dev, "ag": ag, "csid": csid, "cost": cost, "row": row, "meta": d["meta"], "date": dt_s}

    items = [v for v in deduped.values() if not args.device or v["dev"] == args.device]
    items.sort(key=lambda x: -x["cost"])
    items = items[: args.limit]

    out = []
    for it in items:
        ag, csid, dev, meta = it["ag"], it["csid"], it["dev"], it["meta"]
        if ag == "claude":
            tgt, _, _, dbg = tc.resolve_claude_entry(manifest, meta.get("claude", {}), csid)
        elif ag == "codex":
            tgt, _, _, dbg = tc.resolve_codex_entry(manifest, meta.get("codex", {}), csid)
        elif ag == "antigravity":
            tgt, _, _, dbg = tc.resolve_antigravity_entry(manifest, meta.get("antigravity", {}), csid)
        else:
            tgt, dbg = ("other", ag, ag), ""
        loc = f"{tgt[0]}/{tgt[1]}/{tgt[2]}" if tgt else f"split:{dbg}"
        topic = _find_session_topic(ag, csid, dev, meta)
        out.append({
            "cost": it["cost"],
            "tokens": int(it["row"].get("totalTokens") or 0),
            "device": dev,
            "agent": ag,
            "session_id": csid,
            "last_activity": it["date"],
            "location": loc,
            "models": it["row"].get("modelsUsed") or [],
            "topic": topic,
        })

    if args.format == "json":
        json.dump(out, sys.stdout, indent=2)
        print()
        return

    for idx, row in enumerate(out, 1):
        print(f"{idx:2d}. {tc.fmt_usd(row['cost']):>10}  {tc.fmt_tok(row['tokens']):>6}  [{row['device']:<12} {row['agent']:<11}]  {row['last_activity']}  {row['session_id'][:8]}  {row['location']}")
        if row["topic"]:
            print(f"    {row['topic']}")


def _bridged_mins(min_set, max_gap=15):
    if not min_set:
        return 0
    s = sorted(min_set)
    tot = 1
    prev = s[0]
    for cur in s[1:]:
        d = cur - prev
        tot += d if d <= max_gap else 1
        prev = cur
    return tot


def cmd_hours(args):
    max_age = parse_duration_seconds(args.max_age) if args.max_age else None
    sources, _ages, cache_dir, devices = ensure_device_report_cache(
        args.devices, args.manifest, refresh=False, max_age_secs=max_age
    )
    collect_hours_path = os.path.join(ROOT, "collect_hours.py")
    hours_by_dev = {}
    for d in devices:
        name = d["name"]
        is_local = bool(d.get("local"))
        ssh_host = d.get("ssh_host") or ""
        h_out = os.path.join(cache_dir, f"{name}-hours.json")
        if is_stale(h_out, refresh=args.refresh, max_age_secs=max_age):
            print(f"[token-cost] Collecting active hours from {name}...", file=sys.stderr, flush=True)
            with open(h_out, "wb") as out_f:
                if is_local:
                    subprocess.run([sys.executable, collect_hours_path], stdout=out_f, check=True)
                else:
                    with open(collect_hours_path, "rb") as src_f:
                        subprocess.run(
                            ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", ssh_host, "python3 -"],
                            stdin=src_f,
                            stdout=out_f,
                            check=True,
                        )
        with open(h_out) as f:
            hours_by_dev[name] = json.load(f)

    deduped = {}
    for dev, cc_p, _meta_p in sources:
        with open(cc_p) as f:
            cc = json.load(f)
        for r in cc.get("session", []):
            ag = r["agent"]
            csid = tc.canonical_session_id(ag, r.get("period", ""))
            cost = float(r.get("totalCost") or 0.0)
            key = (ag, csid)
            if key not in deduped or cost > deduped[key]["cost"]:
                deduped[key] = {"dev": dev, "ag": ag, "cost": cost}

    tracked = {"claude", "codex", "copilot", "gemini", "opencode"}
    tracked_cost = sum(v["cost"] for v in deduped.values() if v["ag"] in tracked)
    all_mins = set()
    by_dev_mins = defaultdict(set)
    by_ag_mins = defaultdict(set)
    for dev, h in hours_by_dev.items():
        for ag, ms in h.get("by_agent_mins", {}).items():
            s = set(ms)
            all_mins.update(s)
            by_dev_mins[dev].update(s)
            by_ag_mins[ag].update(s)

    sess_mins_total = 0
    for (ag, csid), v in deduped.items():
        if ag not in tracked:
            continue
        sess_mins_total += hours_by_dev.get(v["dev"], {}).get("session_active_mins", {}).get(ag, {}).get(csid, 0)

    raw_hr = len(all_mins) / 60
    br5_hr = _bridged_mins(all_mins, 5) / 60
    br15_hr = _bridged_mins(all_mins, 15) / 60
    sess_hr = sess_mins_total / 60
    result = {
        "spend_covered_usd": tracked_cost,
        "raw_hours": raw_hr,
        "bridged_5m_hours": br5_hr,
        "bridged_15m_hours": br15_hr,
        "session_hours_15m": sess_hr,
        "usd_per_raw_hour": tracked_cost / raw_hr if raw_hr else 0.0,
        "usd_per_5m_hour": tracked_cost / br5_hr if br5_hr else 0.0,
        "usd_per_15m_hour": tracked_cost / br15_hr if br15_hr else 0.0,
        "usd_per_session_hour": tracked_cost / sess_hr if sess_hr else 0.0,
        "avg_concurrency": sess_hr / br15_hr if br15_hr else 0.0,
        "by_device": {
            dev: {
                "raw_hours": len(ms) / 60,
                "bridged_15m_hours": _bridged_mins(ms, 15) / 60,
            }
            for dev, ms in by_dev_mins.items()
        },
        "by_agent": {
            ag: {
                "raw_hours": len(ms) / 60,
                "bridged_15m_hours": _bridged_mins(ms, 15) / 60,
            }
            for ag, ms in by_ag_mins.items()
        },
    }

    if args.format == "json":
        json.dump(result, sys.stdout, indent=2)
        print()
        return

    print(f"Spend covered (non-Antigravity): {tc.fmt_usd(tracked_cost)}")
    print(f"Raw active wall-clock hours:     {raw_hr:,.1f} h  ({tc.fmt_usd(result['usd_per_raw_hour'])}/hr)")
    print(f"Active hours (<=5m gap bridge):  {br5_hr:,.1f} h  ({tc.fmt_usd(result['usd_per_5m_hour'])}/hr)")
    print(f"Active hours (<=15m gap bridge): {br15_hr:,.1f} h  ({tc.fmt_usd(result['usd_per_15m_hour'])}/hr)")
    print(f"Summed session-hours (<=15m):    {sess_hr:,.1f} h  ({tc.fmt_usd(result['usd_per_session_hour'])}/session-hr)")
    print(f"Average concurrent sessions:     {result['avg_concurrency']:.2f}x")


def cmd_tools(args):
    cache_dir, devices = load_devices_config(args.devices)
    target_dev = args.device or next((d["name"] for d in devices if d.get("local")), "")
    if not target_dev:
        raise SystemExit("No local device configured. Pass --device.")
    cc_p = os.path.join(cache_dir, f"{target_dev}-ccusage.json")
    meta_p = os.path.join(cache_dir, f"{target_dev}-meta.json")
    if not (os.path.exists(cc_p) and os.path.exists(meta_p)):
        ensure_device_report_cache(args.devices, args.manifest, refresh=False)
    cmd = [
        sys.executable,
        os.path.join(ROOT, "analyze_tools.py"),
        "--ccusage", cc_p,
        "--meta", meta_p,
        "--manifest", args.manifest,
        "--min-cost", str(args.min_cost),
        "--max-sessions", str(args.max_sessions),
        "--format", args.format,
    ]
    sys.exit(subprocess.call(cmd))


def build_parser():
    ap = argparse.ArgumentParser(prog="token-cost", description="Multi-device coding-agent token cost and waste analysis.")
    ap.add_argument("--manifest", default=os.path.join(DEFAULT_CONFIG_DIR, "projects.toml"))
    ap.add_argument("--devices", default=os.path.join(DEFAULT_CONFIG_DIR, "devices.toml"))
    sub = ap.add_subparsers(dest="command", required=True)

    p_doc = sub.add_parser("doctor", help="Check runtimes, configs, SSH hosts, cache age, and retention settings")
    p_doc.add_argument("--offline", action="store_true")
    p_doc.add_argument("--format", choices=("table", "json"), default="table")
    p_doc.set_defaults(func=cmd_doctor)

    p_init = sub.add_parser("init", help="Auto-generate starter projects.toml and devices.toml")
    p_init.add_argument("--root", default="~/Projects")
    p_init.add_argument("--force", action="store_true")
    p_init.add_argument("--dry-run", action="store_true")
    p_init.set_defaults(func=cmd_init)

    p_rep = sub.add_parser("report", help="Aggregate cost and tokens by org, product, or repo")
    p_rep.add_argument("--refresh", action="store_true")
    p_rep.add_argument("--max-age", default="", help="Auto-refresh caches older than e.g. 30m, 6h, 2d")
    p_rep.add_argument("--since", default="")
    p_rep.add_argument("--until", default="")
    p_rep.add_argument("--device", default="")
    p_rep.add_argument("--agent", default="")
    p_rep.add_argument("--level", choices=("org", "product", "repo"), default="repo")
    p_rep.add_argument("--format", choices=("table", "csv", "json"), default="table")
    p_rep.add_argument("--min-cost", type=float, default=0.0)
    p_rep.add_argument("--top-unmapped", type=int, default=20)
    p_rep.set_defaults(func=cmd_report)

    p_grp = sub.add_parser("group", help="Interactively assign top unmapped paths into projects.toml")
    p_grp.add_argument("--limit", type=int, default=25)
    p_grp.add_argument("--dry-run", action="store_true")
    p_grp.set_defaults(func=cmd_group)

    p_top = sub.add_parser("top", help="List the most expensive sessions with their opening prompt or title")
    p_top.add_argument("--limit", type=int, default=10)
    p_top.add_argument("--refresh", action="store_true")
    p_top.add_argument("--max-age", default="")
    p_top.add_argument("--since", default="")
    p_top.add_argument("--until", default="")
    p_top.add_argument("--device", default="")
    p_top.add_argument("--agent", default="")
    p_top.add_argument("--format", choices=("table", "json"), default="table")
    p_top.set_defaults(func=cmd_top)

    p_hrs = sub.add_parser("hours", help="Compute unioned wall-clock active hours and USD/hr across devices")
    p_hrs.add_argument("--refresh", action="store_true")
    p_hrs.add_argument("--max-age", default="")
    p_hrs.add_argument("--format", choices=("table", "json"), default="table")
    p_hrs.set_defaults(func=cmd_hours)

    p_tls = sub.add_parser("tools", help="Break down tool-call spend, duration, and CI/log waste (local device)")
    p_tls.add_argument("--device", default="")
    p_tls.add_argument("--min-cost", type=float, default=25.0)
    p_tls.add_argument("--max-sessions", type=int, default=400)
    p_tls.add_argument("--format", choices=("table", "json"), default="table")
    p_tls.set_defaults(func=cmd_tools)

    return ap


def main(argv=None):
    ap = build_parser()
    args = ap.parse_args(argv)
    args.func(args)


if __name__ == "__main__":
    main()
