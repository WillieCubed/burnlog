"""Aggregation, reconciliation, and table/CSV/JSON rendering for cost reports."""

import csv
import json
import sys
from collections import defaultdict

from .common import fmt_tok, fmt_usd
from .resolve import allocate_splits, dedupe_sessions, resolve_session_with_fallback


def aggregate(
    manifest,
    devices,
    *,
    since="",
    until="",
    device_filter="",
    agent_filter="",
    level="repo",
    include_undated=False,
):
    for dev in devices:
        manifest.add_discovered_remotes(dev["meta"].get("git_remotes"), host_home=dev["meta"].get("home"))

    deduped, dup_count = dedupe_sessions(
        devices,
        agent_filter=agent_filter,
        since=since,
        until=until,
        device_filter=device_filter,
        include_undated=include_undated,
    )
    records = []
    unmapped_debug = defaultdict(lambda: {"cost": 0.0, "sessions": 0.0, "agents": set()})
    recon_cc = defaultdict(float)
    recon_attr = defaultdict(float)
    estimated_models = set()
    unpriced_models = set()
    lmstudio_summary = []

    for dev in devices:
        if device_filter and dev["device"] != device_filter:
            continue
        tot = dev["ccusage"].get("totals") or {}
        estimated_models.update(tot.get("estimatedModels") or [])
        unpriced_models.update(tot.get("unpricedModels") or [])
        lm = dev["meta"].get("lmstudio") or {}
        if lm.get("conversation_count"):
            lmstudio_summary.append((dev["device"], lm["conversation_count"], lm.get("total_bytes", 0)))

    for (ag, csid), item in deduped.items():
        dev = item["device"]
        row = item["row"]
        cost = float(row.get("totalCost") or 0.0)
        toks = int(row.get("totalTokens") or 0)
        recon_cc[(dev, ag)] += cost

        (target, attr, extra, dbg), used_meta = resolve_session_with_fallback(manifest, item, ag, csid)
        if target is None and attr == "turn_split":
            umb = extra[0]
            splits = extra[1]
            splits_by_model = extra[2] if len(extra) >= 3 else None
            for part in allocate_splits(
                manifest,
                umb,
                splits,
                row,
                splits_by_model=splits_by_model,
                host_home=used_meta.get("home"),
            ):
                part.update({"device": dev, "agent": ag})
                records.append(part)
                recon_attr[(dev, ag)] += part["cost"]
                if part["org"] == "unmapped":
                    unmapped_debug[f"umbrella:{dbg}"]["cost"] += part["cost"]
                    unmapped_debug[f"umbrella:{dbg}"]["sessions"] += part["sessions"]
                    unmapped_debug[f"umbrella:{dbg}"]["agents"].add(ag)
        elif target is None and attr == "turn_split_even":
            n = len(extra)
            for tgt in extra:
                rec = {
                    "org": tgt[0], "product": tgt[1], "repo": tgt[2], "attribution": "turn_split",
                    "cost": cost / n, "tokens": toks / n, "sessions": 1.0 / n, "device": dev, "agent": ag,
                }
                records.append(rec)
                recon_attr[(dev, ag)] += rec["cost"]
        else:
            rec = {
                "org": target[0], "product": target[1], "repo": target[2], "attribution": attr,
                "cost": cost, "tokens": toks, "sessions": 1.0, "device": dev, "agent": ag,
            }
            records.append(rec)
            recon_attr[(dev, ag)] += cost
            if target[0] == "unmapped":
                unmapped_debug[str(dbg)]["cost"] += cost
                unmapped_debug[str(dbg)]["sessions"] += 1
                unmapped_debug[str(dbg)]["agents"].add(ag)

    def key_fn(rec):
        if level == "org":
            return (rec["org"],)
        if level == "product":
            return (rec["org"], rec["product"])
        return (rec["org"], rec["product"], rec["repo"])

    empty = lambda: {"exact": 0.0, "turn_split": 0.0, "unattributed": 0.0, "unmapped": 0.0, "total": 0.0, "tokens": 0.0, "sessions": 0.0}
    agg = defaultdict(lambda: {**empty(), "by_agent": defaultdict(float), "by_device": defaultdict(float)})
    org_agg = defaultdict(empty)
    dev_agg = defaultdict(lambda: {"total": 0.0, "tokens": 0.0, "sessions": 0.0})
    ag_agg = defaultdict(lambda: {"total": 0.0, "tokens": 0.0, "sessions": 0.0})

    for rec in records:
        k = key_fn(rec)
        for target_bucket in (agg[k], org_agg[rec["org"]]):
            target_bucket[rec["attribution"]] += rec["cost"]
            target_bucket["total"] += rec["cost"]
            target_bucket["tokens"] += rec["tokens"]
            target_bucket["sessions"] += rec["sessions"]
        agg[k]["by_agent"][rec["agent"]] += rec["cost"]
        agg[k]["by_device"][rec["device"]] += rec["cost"]
        for bucket in (dev_agg[rec["device"]], ag_agg[rec["agent"]]):
            bucket["total"] += rec["cost"]
            bucket["tokens"] += rec["tokens"]
            bucket["sessions"] += rec["sessions"]

    return {
        "org_agg": org_agg,
        "agg": agg,
        "dev_agg": dev_agg,
        "ag_agg": ag_agg,
        "dup_count": dup_count,
        "recon_cc": recon_cc,
        "recon_attr": recon_attr,
        "unmapped_debug": unmapped_debug,
        "estimated_models": sorted(estimated_models),
        "unpriced_models": sorted(unpriced_models),
        "lmstudio_summary": lmstudio_summary,
    }


def render_json(result, *, min_cost=0.0, top_unmapped=20):
    recon_keys = sorted(set(result["recon_cc"]) | set(result["recon_attr"]))
    payload = {
        "orgs": dict(result["org_agg"]),
        "rows": [
            {
                "key": list(k),
                "exact": v["exact"], "turn_split": v["turn_split"],
                "unattributed": v["unattributed"], "unmapped": v["unmapped"],
                "total": v["total"], "tokens": v["tokens"], "sessions": v["sessions"],
                "by_agent": dict(v["by_agent"]), "by_device": dict(v["by_device"]),
            }
            for k, v in sorted(result["agg"].items(), key=lambda x: -x[1]["total"])
            if v["total"] >= min_cost
        ],
        "by_device": dict(result["dev_agg"]),
        "by_agent": dict(result["ag_agg"]),
        "deduped_sessions_dropped": result["dup_count"],
        "reconciliation": {
            f"{dev}:{ag}": {
                "ccusage": result["recon_cc"][(dev, ag)],
                "attributed": result["recon_attr"][(dev, ag)],
                "delta": result["recon_attr"][(dev, ag)] - result["recon_cc"][(dev, ag)],
            }
            for dev, ag in recon_keys
        },
        "estimated_models": result["estimated_models"],
        "unpriced_models": result["unpriced_models"],
        "unmapped_top": [
            {"hint": h, "cost": v["cost"], "sessions": v["sessions"], "agents": sorted(v["agents"])}
            for h, v in sorted(result["unmapped_debug"].items(), key=lambda x: -x[1]["cost"])[:top_unmapped]
        ],
        "lmstudio_local_zero_usd": [
            {"device": d, "conversations": c, "bytes": b} for d, c, b in result["lmstudio_summary"]
        ],
    }
    json.dump(payload, sys.stdout, indent=2)
    print()
    return 2 if any(abs(r["delta"]) > 0.01 for r in payload["reconciliation"].values()) else 0


def render_csv(result, *, level="repo", min_cost=0.0):
    writer = csv.writer(sys.stdout)
    cols = ["org"] + (["product"] if level in ("product", "repo") else []) + (["repo"] if level == "repo" else [])
    writer.writerow(cols + ["exact_usd", "turn_split_usd", "unattributed_usd", "unmapped_usd", "total_usd", "tokens", "sessions"])
    for k, v in sorted(result["agg"].items(), key=lambda x: -x[1]["total"]):
        if v["total"] < min_cost:
            continue
        writer.writerow(
            list(k) + [
                f"{v['exact']:.2f}", f"{v['turn_split']:.2f}", f"{v['unattributed']:.2f}",
                f"{v['unmapped']:.2f}", f"{v['total']:.2f}", int(v["tokens"]), f"{v['sessions']:.1f}",
            ]
        )
    return 0


def render_table(manifest, result, *, level="repo", min_cost=0.0, top_unmapped=20):
    org_agg = result["org_agg"]
    grand_total = sum(v["total"] for v in org_agg.values())
    grand_tok = sum(v["tokens"] for v in org_agg.values())
    grand_sess = sum(v["sessions"] for v in org_agg.values())

    print("=== BY ORG ===")
    print(f"{'Org':<28} {'Exact':>12} {'Turn-Split':>12} {'Unattrib':>11} {'Unmapped':>11} {'Total':>12} {'Share':>7} {'Tokens':>9} {'Sess':>7}")
    for org, v in sorted(org_agg.items(), key=lambda x: -x[1]["total"]):
        label = manifest.org_labels.get(org, org)
        pct = (v["total"] / grand_total * 100) if grand_total else 0
        print(f"{label:<28} {fmt_usd(v['exact']):>12} {fmt_usd(v['turn_split']):>12} {fmt_usd(v['unattributed']):>11} {fmt_usd(v['unmapped']):>11} {fmt_usd(v['total']):>12} {pct:>6.1f}% {fmt_tok(v['tokens']):>9} {v['sessions']:>7.0f}")
    print(f"{'TOTAL':<28} {'':>12} {'':>12} {'':>11} {'':>11} {fmt_usd(grand_total):>12} {'100.0%':>7} {fmt_tok(grand_tok):>9} {grand_sess:>7.0f}")

    print("\n=== BY DEVICE ===")
    for dev, v in sorted(result["dev_agg"].items(), key=lambda x: -x[1]["total"]):
        pct = (v["total"] / grand_total * 100) if grand_total else 0
        print(f"  {dev:<18} {fmt_usd(v['total']):>12}  ({pct:5.1f}%)  {fmt_tok(v['tokens']):>9}  {v['sessions']:>6.0f} sessions")

    print("\n=== BY AGENT ===")
    for ag, v in sorted(result["ag_agg"].items(), key=lambda x: -x[1]["total"]):
        pct = (v["total"] / grand_total * 100) if grand_total else 0
        print(f"  {ag:<18} {fmt_usd(v['total']):>12}  ({pct:5.1f}%)  {fmt_tok(v['tokens']):>9}  {v['sessions']:>6.0f} sessions")

    if level != "org":
        print(f"\n=== BY {level.upper()} (min {fmt_usd(min_cost)}) ===")
        header = f"{'Org':<18} {'Product':<22}" + (f" {'Repo':<28}" if level == "repo" else "") + f" {'Exact':>11} {'Split':>10} {'Unattr':>10} {'Total':>11} {'Tokens':>8}"
        print(header)
        for k, v in sorted(result["agg"].items(), key=lambda x: (x[0][0], -x[1]["total"])):
            if v["total"] < min_cost:
                continue
            row_s = f"{k[0]:<18} {k[1]:<22}" + (f" {k[2]:<28}" if level == "repo" else "")
            print(f"{row_s} {fmt_usd(v['exact']):>11} {fmt_usd(v['turn_split']):>10} {fmt_usd(v['unattributed'] + v['unmapped']):>10} {fmt_usd(v['total']):>11} {fmt_tok(v['tokens']):>8}")

    if result["unmapped_debug"]:
        print(f"\n=== TOP {top_unmapped} UNMAPPED ===")
        for hint, v in sorted(result["unmapped_debug"].items(), key=lambda x: -x[1]["cost"])[:top_unmapped]:
            print(f"  {fmt_usd(v['cost']):>11}  {v['sessions']:>5.1f}s  [{','.join(sorted(v['agents']))}]  {hint}")

    print("\n=== RECONCILIATION (attributed vs ccusage) ===")
    bad = 0
    for dev, ag in sorted(set(result["recon_cc"]) | set(result["recon_attr"])):
        cc_v = result["recon_cc"][(dev, ag)]
        at_v = result["recon_attr"][(dev, ag)]
        delta = at_v - cc_v
        flag = "  <-- CHECK" if abs(delta) > 0.01 else ""
        if flag:
            bad += 1
        print(f"  {dev:<14} {ag:<12} ccusage={fmt_usd(cc_v):>12}  attr={fmt_usd(at_v):>12}  delta={delta:+.4f}{flag}")
    print(f"  cross-device duplicate sessions dropped: {result['dup_count']}")
    if result["estimated_models"]:
        print(f"  estimated-price models: {', '.join(result['estimated_models'])}")
    if result["unpriced_models"]:
        print(f"  unpriced models ($0): {', '.join(result['unpriced_models'])}")
    if result["lmstudio_summary"]:
        print("  LM Studio local ($0, excluded from USD): " + ", ".join(f"{d}: {c} chats ({b/1e6:.1f} MB)" for d, c, b in result["lmstudio_summary"]))
    return 2 if bad else 0
