"""Cross-device unioned wall-clock active hours and concurrency reporting."""

import json
import sys
from collections import defaultdict

from .common import bridged_minutes, fmt_usd
from .resolve import dedupe_sessions

TRACKED_AGENTS = {"claude", "codex", "copilot", "gemini", "opencode"}


def compute_hours(devices, hours_by_dev):
    deduped, _ = dedupe_sessions(devices)
    tracked_cost = sum(
        float(v["row"].get("totalCost") or 0.0)
        for (ag, _), v in deduped.items()
        if ag in TRACKED_AGENTS
    )
    all_mins = set()
    by_dev_mins = defaultdict(set)
    by_ag_mins = defaultdict(set)
    for dev, payload in hours_by_dev.items():
        for ag, mins in payload.get("by_agent_mins", {}).items():
            s = set(mins)
            all_mins.update(s)
            by_dev_mins[dev].update(s)
            by_ag_mins[ag].update(s)

    sess_mins_total = sum(
        hours_by_dev.get(v["device"], {}).get("session_active_mins", {}).get(ag, {}).get(csid, 0)
        for (ag, csid), v in deduped.items()
        if ag in TRACKED_AGENTS
    )
    raw_hr = len(all_mins) / 60
    br5_hr = bridged_minutes(all_mins, 5) / 60
    br15_hr = bridged_minutes(all_mins, 15) / 60
    sess_hr = sess_mins_total / 60
    return {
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
            dev: {"raw_hours": len(ms) / 60, "bridged_15m_hours": bridged_minutes(ms, 15) / 60}
            for dev, ms in by_dev_mins.items()
        },
        "by_agent": {
            ag: {"raw_hours": len(ms) / 60, "bridged_15m_hours": bridged_minutes(ms, 15) / 60}
            for ag, ms in by_ag_mins.items()
        },
    }


def render_hours(result, fmt="table"):
    if fmt == "json":
        json.dump(result, sys.stdout, indent=2)
        print()
        return
    print(f"Spend covered (non-Antigravity): {fmt_usd(result['spend_covered_usd'])}")
    print(f"Raw active wall-clock hours:     {result['raw_hours']:,.1f} h  ({fmt_usd(result['usd_per_raw_hour'])}/hr)")
    print(f"Active hours (<=5m gap bridge):  {result['bridged_5m_hours']:,.1f} h  ({fmt_usd(result['usd_per_5m_hour'])}/hr)")
    print(f"Active hours (<=15m gap bridge): {result['bridged_15m_hours']:,.1f} h  ({fmt_usd(result['usd_per_15m_hour'])}/hr)")
    print(f"Summed session-hours (<=15m):    {result['session_hours_15m']:,.1f} h  ({fmt_usd(result['usd_per_session_hour'])}/session-hr)")
    print(f"Average concurrent sessions:     {result['avg_concurrency']:.2f}x")
