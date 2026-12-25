"""Unified argparse CLI entrypoint for burnlog."""

import argparse
import json
import os
import sys

from . import __version__
from .cache import ensure_hours_cache, ensure_report_cache, load_device_bundle, load_devices_config
from .common import default_config_dir, parse_duration_seconds
from .hours import compute_hours, render_hours
from .manifest import Manifest
from .report import aggregate, render_csv, render_json, render_table
from .setup import run_doctor, run_group, run_init
from .tools import analyze, render_tools
from .top import compute_top, render_top


def _cmd_report(args):
    max_age = parse_duration_seconds(args.max_age) if args.max_age else None
    sources, ages, _, _ = ensure_report_cache(
        args.devices, args.manifest, refresh=args.refresh, max_age_secs=max_age, device_filter=args.device
    )
    if args.format == "table":
        age_str = ", ".join(f"{k}: ccusage {v['ccusage']} / meta {v['meta']}" for k, v in ages.items())
        print(f"[cache] {age_str}", file=sys.stderr)
    manifest = Manifest(args.manifest)
    devices = [load_device_bundle(cc_p, meta_p, name) for name, cc_p, meta_p in sources]
    result = aggregate(
        manifest, devices,
        since=args.since, until=args.until,
        device_filter=args.device, agent_filter=args.agent, level=args.level,
        include_undated=args.include_undated,
    )
    if args.format == "json":
        sys.exit(render_json(result, min_cost=args.min_cost, top_unmapped=args.top_unmapped))
    if args.format == "csv":
        sys.exit(render_csv(result, level=args.level, min_cost=args.min_cost))
    sys.exit(render_table(manifest, result, level=args.level, min_cost=args.min_cost, top_unmapped=args.top_unmapped))


def _cmd_top(args):
    max_age = parse_duration_seconds(args.max_age) if args.max_age else None
    sources, _, _, _ = ensure_report_cache(
        args.devices, args.manifest, refresh=args.refresh, max_age_secs=max_age, device_filter=args.device
    )
    manifest = Manifest(args.manifest)
    devices = [load_device_bundle(cc_p, meta_p, name) for name, cc_p, meta_p in sources]
    rows = compute_top(
        manifest, devices,
        limit=args.limit, since=args.since, until=args.until,
        device_filter=args.device, agent_filter=args.agent,
        include_undated=args.include_undated,
    )
    render_top(rows, fmt=args.format)


def _cmd_hours(args):
    max_age = parse_duration_seconds(args.max_age) if args.max_age else None
    sources, _, cache_dir, device_cfgs = ensure_report_cache(
        args.devices, args.manifest, refresh=args.refresh, max_age_secs=max_age, device_filter=args.device
    )
    hours_by_dev = ensure_hours_cache(
        device_cfgs, cache_dir, refresh=args.refresh, max_age_secs=max_age, device_filter=args.device
    )
    devices = [load_device_bundle(cc_p, meta_p, name) for name, cc_p, meta_p in sources]
    render_hours(compute_hours(devices, hours_by_dev), fmt=args.format)


def _cmd_tools(args):
    cache_dir, device_cfgs = load_devices_config(args.devices)
    target_dev = args.device or next((d["name"] for d in device_cfgs if d.get("local")), "")
    if not target_dev:
        raise SystemExit("No local device configured. Pass --device.")
    dev_cfg = next((d for d in device_cfgs if d.get("name") == target_dev), None)
    if dev_cfg is None:
        raise SystemExit(f"Device '{target_dev}' is not configured in {args.devices}.")
    if not dev_cfg.get("local"):
        raise SystemExit(
            f"Device '{target_dev}' is remote; `burnlog tools` requires local transcript access. "
            f"Run it on {target_dev} directly."
        )
    cc_p = os.path.join(cache_dir, f"{target_dev}-ccusage.json")
    meta_p = os.path.join(cache_dir, f"{target_dev}-meta.json")
    if not (os.path.exists(cc_p) and os.path.exists(meta_p)):
        ensure_report_cache(args.devices, args.manifest, refresh=False)
    with open(cc_p) as handle:
        ccusage = json.load(handle)
    with open(meta_p) as handle:
        meta = json.load(handle)
    payload = analyze(Manifest(args.manifest), ccusage, meta, min_cost=args.min_cost, max_sessions=args.max_sessions)
    render_tools(payload, fmt=args.format)


def build_parser():
    cfg_dir = default_config_dir()
    ap = argparse.ArgumentParser(prog="burnlog", description="Multi-device coding-agent token cost and waste analysis.")
    ap.add_argument("--version", action="version", version=f"burnlog {__version__}")
    ap.add_argument("--manifest", default=os.path.join(cfg_dir, "projects.toml"))
    ap.add_argument("--devices", default=os.path.join(cfg_dir, "devices.toml"))
    sub = ap.add_subparsers(dest="command", required=True)

    p = sub.add_parser("doctor", help="Check runtimes, configs, SSH hosts, cache age, and retention settings")
    p.add_argument("--offline", action="store_true")
    p.add_argument("--format", choices=("table", "json"), default="table")
    p.set_defaults(func=lambda a: run_doctor(a.manifest, a.devices, offline=a.offline, fmt=a.format))

    p = sub.add_parser("init", help="Auto-generate starter projects.toml and devices.toml")
    p.add_argument("--root", default="~/Projects")
    p.add_argument("--force", action="store_true")
    p.add_argument("--dry-run", action="store_true")
    p.set_defaults(func=lambda a: run_init(a.manifest, a.devices, root=a.root, force=a.force, dry_run=a.dry_run))

    p = sub.add_parser("group", help="Interactively assign top unmapped paths into projects.toml")
    p.add_argument("--limit", type=int, default=25)
    p.add_argument("--dry-run", action="store_true")
    p.set_defaults(func=lambda a: run_group(a.manifest, a.devices, limit=a.limit, dry_run=a.dry_run))

    p = sub.add_parser("report", help="Aggregate cost and tokens by org, product, or repo")
    p.add_argument("--refresh", action="store_true")
    p.add_argument("--max-age", default="", help="Auto-refresh caches older than e.g. 30m, 6h, 2d")
    p.add_argument("--since", default="")
    p.add_argument("--until", default="")
    p.add_argument("--include-undated", action="store_true", help="Include sessions without timestamps when --since/--until is set")
    p.add_argument("--device", default="")
    p.add_argument("--agent", default="")
    p.add_argument("--level", choices=("org", "product", "repo"), default="repo")
    p.add_argument("--format", choices=("table", "csv", "json"), default="table")
    p.add_argument("--min-cost", type=float, default=0.0)
    p.add_argument("--top-unmapped", type=int, default=20)
    p.set_defaults(func=_cmd_report)

    p = sub.add_parser("top", help="List the most expensive sessions with opening prompt or title")
    p.add_argument("--limit", type=int, default=10)
    p.add_argument("--refresh", action="store_true")
    p.add_argument("--max-age", default="")
    p.add_argument("--since", default="")
    p.add_argument("--until", default="")
    p.add_argument("--include-undated", action="store_true", help="Include sessions without timestamps when --since/--until is set")
    p.add_argument("--device", default="")
    p.add_argument("--agent", default="")
    p.add_argument("--format", choices=("table", "json"), default="table")
    p.set_defaults(func=_cmd_top)

    p = sub.add_parser("hours", help="Compute unioned wall-clock active hours and USD/hr across devices")
    p.add_argument("--refresh", action="store_true")
    p.add_argument("--max-age", default="")
    p.add_argument("--device", default="")
    p.add_argument("--format", choices=("table", "json"), default="table")
    p.set_defaults(func=_cmd_hours)

    p = sub.add_parser("tools", help="Break down tool-call spend, duration, and CI/log waste (local device)")
    p.add_argument("--device", default="")
    p.add_argument("--min-cost", type=float, default=25.0)
    p.add_argument("--max-sessions", type=int, default=400)
    p.add_argument("--format", choices=("table", "json"), default="table")
    p.set_defaults(func=_cmd_tools)
    return ap


def main(argv=None):
    args = build_parser().parse_args(argv)
    args.func(args)
