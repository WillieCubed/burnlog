"""Onboarding and diagnostics: doctor, init, and interactive group commands."""

import json
import os
import re
import shutil
import socket
import subprocess
import sys

from .cache import ensure_report_cache, load_device_bundle, load_devices_config
from .common import HOME, default_cache_dir, find_zstd, fmt_age, has_stdlib_zstd
from .manifest import Manifest
from .report import aggregate


def check_retention_settings():
    warnings, info = [], {}
    claude_path = os.path.join(os.environ.get("CLAUDE_CONFIG_DIR", os.path.join(HOME, ".claude")), "settings.json")
    if os.path.exists(claude_path):
        try:
            with open(claude_path) as handle:
                days = json.load(handle).get("cleanupPeriodDays")
            info["claude_cleanup_period_days"] = days if days is not None else "default(30)"
            if days is None or (isinstance(days, (int, float)) and days <= 30):
                warnings.append("Claude Code cleanupPeriodDays is unset (default 30d) or <= 30d; older sessions may be deleted.")
        except (OSError, ValueError):
            info["claude_cleanup_period_days"] = "unreadable"

    gemini_path = os.path.join(HOME, ".gemini", "settings.json")
    if os.path.exists(gemini_path):
        try:
            with open(gemini_path) as handle:
                sr = ((json.load(handle).get("general") or {}).get("sessionRetention")) or {}
            enabled = bool(sr.get("enabled"))
            info["gemini_session_retention"] = {"enabled": enabled, "maxAge": sr.get("maxAge")}
            if enabled:
                warnings.append(f"Gemini CLI sessionRetention is enabled (maxAge={sr.get('maxAge')}); old chats will be auto-deleted.")
        except (OSError, ValueError):
            info["gemini_session_retention"] = "unreadable"
    return info, warnings


def run_doctor(manifest_path, devices_path, *, offline=False, fmt="table"):
    zstd_stdlib = has_stdlib_zstd()
    zstd_bin = find_zstd()
    report = {
        "python": sys.version.split()[0], "python_ok": sys.version_info >= (3, 11),
        "zstd": zstd_bin, "zstd_stdlib": zstd_stdlib,
        "bunx": shutil.which("bunx"), "npx": shutil.which("npx"),
        "manifest_path": manifest_path, "manifest_exists": os.path.exists(manifest_path),
        "devices_path": devices_path, "devices_exists": os.path.exists(devices_path),
        "devices": [], "retention": {}, "warnings": [],
    }
    if not report["python_ok"]:
        report["warnings"].append(f"Python {report['python']} < 3.11; tomllib requires Python 3.11+.")
    if not report["zstd_stdlib"] and not report["zstd"]:
        report["warnings"].append("zstd not found in Python stdlib or PATH; compressed Codex .jsonl.zst rollouts cannot be split.")
    if not report["bunx"] and not report["npx"]:
        report["warnings"].append("Neither bunx nor npx found; ccusage cannot run automatically.")
    if not report["manifest_exists"]:
        report["warnings"].append(f"Missing manifest: {manifest_path}. Run `burnlog init`.")
    if not report["devices_exists"]:
        report["warnings"].append(f"Missing devices config: {devices_path}. Run `burnlog init`.")

    if report["devices_exists"]:
        cache_dir, devices = load_devices_config(devices_path)
        report["cache_dir"] = cache_dir
        for dev in devices:
            name, is_local, ssh_host = dev["name"], bool(dev.get("local")), dev.get("ssh_host") or ""
            entry = {
                "name": name, "local": is_local, "ssh_host": ssh_host or None,
                "ccusage_cache": fmt_age(os.path.join(cache_dir, f"{name}-ccusage.json")),
                "meta_cache": fmt_age(os.path.join(cache_dir, f"{name}-meta.json")),
                "hours_cache": fmt_age(os.path.join(cache_dir, f"{name}-hours.json")),
                "reachable": is_local, "error": None,
            }
            if not is_local and not offline:
                proc = subprocess.run(
                    ["ssh", "-n", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", ssh_host, "python3 --version"],
                    capture_output=True, text=True,
                )
                entry["reachable"] = proc.returncode == 0
                if proc.returncode != 0:
                    raw_err = (proc.stderr or proc.stdout).strip()
                    entry["error"] = raw_err.splitlines()[0] if raw_err else "ssh failed"
                    report["warnings"].append(f"Device '{name}' ({ssh_host}) unreachable: {entry['error']}")
                else:
                    entry["remote_python"] = (proc.stdout or proc.stderr).strip()
            report["devices"].append(entry)

    ret_info, ret_warns = check_retention_settings()
    report["retention"] = ret_info
    report["warnings"].extend(ret_warns)

    if fmt == "json":
        json.dump(report, sys.stdout, indent=2)
        print()
        return
    zstd_label = "stdlib (compression.zstd)" if report["zstd_stdlib"] else (report["zstd"] or "MISSING")
    print(f"Python:   {report['python']} ({'ok' if report['python_ok'] else 'need >=3.11'})")
    print(f"zstd:     {zstd_label}")
    print(f"ccusage:  bunx={report['bunx'] or 'missing'}  npx={report['npx'] or 'missing'}")
    print(f"Manifest: {report['manifest_path']} ({'ok' if report['manifest_exists'] else 'MISSING'})")
    print(f"Devices:  {report['devices_path']} ({'ok' if report['devices_exists'] else 'MISSING'})")
    if report["devices"]:
        print("\nDevices:")
        for d in report["devices"]:
            status = "local" if d["local"] else ("skipped (offline)" if offline else ("ok" if d["reachable"] else f"FAIL ({d['error']})"))
            print(f"  {d['name']:<16} {status:<28} ccusage={d['ccusage_cache']}  meta={d['meta_cache']}  hours={d['hours_cache']}")
    if report["retention"]:
        print("\nAuto-delete retention:")
        for k, v in report["retention"].items():
            print(f"  {k}: {v}")
    if report["warnings"]:
        print("\nWarnings:")
        for w in report["warnings"]:
            print(f"  - {w}")


def _git_remote(repo_path):
    try:
        proc = subprocess.run(["git", "-C", repo_path, "remote", "get-url", "origin"], capture_output=True, text=True, timeout=2)
        if proc.returncode == 0:
            match = re.search(r"[:/]([^/:]+/[^/]+?)(?:\.git)?$", proc.stdout.strip())
            return match.group(1) if match else None
    except (OSError, subprocess.SubprocessError):
        pass
    return None


def _tilde(path):
    return "~" if path == HOME else ("~" + path[len(HOME):] if path.startswith(HOME + os.sep) else path)


def discover_repos_for_init(projects_root):
    found, orgs, umbrellas = [], [], []
    if not os.path.isdir(projects_root):
        return orgs, umbrellas, found
    for entry in sorted(os.listdir(projects_root)):
        path = os.path.join(projects_root, entry)
        if entry.startswith(".") or not os.path.isdir(path):
            continue
        if os.path.exists(os.path.join(path, ".git")):
            if "personal" not in orgs:
                orgs.append("personal")
            found.append(("personal", entry, entry, path, _git_remote(path)))
            continue
        org_slug = re.sub(r"[^a-z0-9]+", "-", entry.lower()).strip("-") or entry.lower()
        sub_repos = [
            (org_slug, sub, sub, os.path.join(path, sub), _git_remote(os.path.join(path, sub)) if os.path.exists(os.path.join(path, sub, ".git")) else None)
            for sub in sorted(os.listdir(path))
            if not sub.startswith(".") and os.path.isdir(os.path.join(path, sub))
        ]
        if sub_repos:
            if org_slug not in orgs:
                orgs.append(org_slug)
            umbrellas.append((path, org_slug))
            found.extend(sub_repos)
    return orgs, umbrellas, found


def render_toml_manifest(orgs, umbrellas, repos, org_dirs):
    lines = ["# Generated by `burnlog init`. Customize org/product groupings as needed.", ""]
    for org in orgs:
        lines.extend([f"[orgs.{org}]", f'label = "{org}"', ""])
    lines.extend(["[discovery]", "org_dirs = [", *[f'  "{_tilde(d)}",'.replace("\\", "/") for d in org_dirs], "]", 'worktree_roots = ["~/.codex/worktrees", "~/.gemini/antigravity/worktrees"]', "extra_path_prefixes = []", ""])
    lines.extend(["[umbrella]", "paths = [", *[f'  {{ path = "{_tilde(p)}", org = "{o}" }},' for p, o in umbrellas], '  { path = "~/Projects", org = "cross-org" },', '  { path = "~", org = "personal", default_product = "misc", default_repo = "home" },', "]", ""])
    lines.extend(["[[path_rules]]", 'contains = "/claude/scratch-workspaces"', 'org = "personal"', 'product = "misc"', 'repo = "claude-desktop-scratch"', ""])
    for org, product, repo, path, remote in repos:
        lines.extend(["[[repos]]", f'org = "{org}"', f'product = "{product}"', f'repo = "{repo}"'])
        if remote:
            lines.append(f'remotes = ["{remote}"]')
        lines.extend([f'paths = ["{_tilde(path)}"]', f'names = ["{repo}"]', ""])
    return "\n".join(lines)


def run_init(manifest_path, devices_path, *, root="~/Projects", force=False, dry_run=False):
    projects_root = os.path.expanduser(root)
    orgs, umbrellas, repos = discover_repos_for_init(projects_root)
    manifest_text = render_toml_manifest(orgs or ["personal"], umbrellas, repos, [u for u, _ in umbrellas])
    host = socket.gethostname().split(".")[0] or "local"
    cc_cmd = '["bunx", "ccusage@latest", "session", "--json", "--by-agent"]' if shutil.which("bunx") else '["npx", "-y", "ccusage@latest", "session", "--json", "--by-agent"]'
    devices_text = f'cache_dir = "{default_cache_dir()}"\n\n[[devices]]\nname = "{host}"\nlocal = true\nccusage_cmd = {cc_cmd}\n'
    if dry_run:
        print(manifest_text)
        return
    for target, text in ((manifest_path, manifest_text), (devices_path, devices_text)):
        os.makedirs(os.path.dirname(target), exist_ok=True)
        if not os.path.exists(target) or force:
            with open(target, "w") as handle:
                handle.write(text)
            os.chmod(target, 0o600)
            print(f"Wrote {target}")
        else:
            print(f"Skipping existing {target} (pass --force to overwrite).")
    print(f"Discovered {len(orgs)} org(s) and {len(repos)} repo(s) under {projects_root}.")


def run_group(manifest_path, devices_path, *, limit=25, dry_run=False):
    sources, _, _, _ = ensure_report_cache(devices_path, manifest_path, refresh=False)
    manifest = Manifest(manifest_path)
    devices = [load_device_bundle(cc_p, meta_p, name) for name, cc_p, meta_p in sources]
    result = aggregate(manifest, devices, level="repo")
    unmapped = [
        {"hint": h, **v}
        for h, v in sorted(result["unmapped_debug"].items(), key=lambda x: -x[1]["cost"])
        if h.startswith("/") or h.startswith("umbrella:/")
    ][:limit]
    if not unmapped:
        print("No unmapped paths left.")
        return

    existing = sorted({k for k in result["agg"] if k[0] != "unmapped"})
    print(f"Found {len(unmapped)} unmapped path bucket(s) (sorted by USD cost).")
    print("Commands: <number> existing | n=org/product/repo | u=org (umbrella) | i=ignore | s=skip | q=quit\n")
    repo_blocks, umbrella_adds = [], []
    for item in unmapped:
        hint = item["hint"]
        print(f"\n${item['cost']:,.2f}  ({item['sessions']:.1f} sess, agents: {','.join(sorted(item['agents']))})\n  path: {hint}")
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
        clean = hint.replace("umbrella:", "").strip()
        if ans.lower() == "i":
            repo_blocks.append(f'\n[[repos]]\norg = "ignored"\nproduct = "ignored"\nrepo = "ignored"\npaths = ["{clean}"]\n')
        elif ans.lower().startswith("u="):
            umbrella_adds.append((clean, ans[2:].strip() or "cross-org"))
        elif ans.lower().startswith("n="):
            parts = ans[2:].strip().split("/")
            if len(parts) not in (2, 3):
                print("Expected n=org/product or n=org/product/repo; skipping.")
                continue
            o, p, rp = (parts[0], parts[1], parts[1]) if len(parts) == 2 else parts
            repo_blocks.append(f'\n[[repos]]\norg = "{o}"\nproduct = "{p}"\nrepo = "{rp}"\npaths = ["{clean}"]\n')
            if (o, p, rp) not in existing:
                existing.insert(0, (o, p, rp))
        elif ans.isdigit() and 1 <= int(ans) <= min(12, len(existing)):
            o, p, rp = existing[int(ans) - 1]
            repo_blocks.append(f'\n[[repos]]\norg = "{o}"\nproduct = "{p}"\nrepo = "{rp}"\npaths = ["{clean}"]\n')
        else:
            print("Unrecognized input; skipping.")

    if not repo_blocks and not umbrella_adds:
        print("No changes selected.")
        return
    print("\n=== PLANNED MANIFEST CHANGES ===")
    for up, uorg in umbrella_adds:
        print(f"  [umbrella] {up} -> {uorg}")
    for blk in repo_blocks:
        print(blk.rstrip())
    if dry_run:
        print("\nDry run: manifest unchanged.")
        return
    if umbrella_adds:
        with open(manifest_path, "r") as handle:
            text = handle.read()
        add_lines = "".join(f'  {{ path = "{up}", org = "{uorg}" }},\n' for up, uorg in umbrella_adds)
        if "[umbrella]" in text and "paths = [" in text:
            idx = text.index("paths = [", text.index("[umbrella]"))
            insert_at = text.index("\n", idx) + 1
            text = text[:insert_at] + add_lines + text[insert_at:]
        else:
            text += f"\n[umbrella]\npaths = [\n{add_lines}]\n"
        with open(manifest_path, "w") as handle:
            handle.write(text)
    if repo_blocks:
        with open(manifest_path, "a") as handle:
            handle.write("\n# Added by `burnlog group`\n" + "".join(repo_blocks))
    print(f"\nUpdated {manifest_path}. Re-run `burnlog report --level org` to verify.")
