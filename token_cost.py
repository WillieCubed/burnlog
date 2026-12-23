#!/usr/bin/env python3
"""Aggregate cross-device, cross-agent token usage and cost by org/product/repo.

Joins `ccusage session --json --by-agent` reports with `collect_meta.py` metadata
and a user-supplied `projects.toml`, splits umbrella Claude/Codex sessions per
turn, deduplicates sessions across devices, and reconciles every dollar back to
ccusage.
"""

import argparse
import csv
import json
import os
import re
import sys
import tomllib
from collections import defaultdict

UUID_RE = re.compile(r"([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$", re.IGNORECASE)

# Relative per-token cost weights used solely to allocate a split session's
# exact ccusage totalCost across its per-turn buckets.
COST_WEIGHTS = {
    "input": 1.0,
    "cache_write": 1.25,
    "cache_read": 0.1,
    "output": 5.0,
    "reasoning": 5.0,
}


def expand_home(p, home=None):
    if not p:
        return ""
    if p.startswith("~/"):
        return os.path.join(home or os.path.expanduser("~"), p[2:])
    if p == "~":
        return home or os.path.expanduser("~")
    return p


class Manifest:
    def __init__(self, path):
        with open(path, "rb") as f:
            raw = tomllib.load(f)
        self.raw = raw
        self.org_labels = {k: v.get("label", k) for k, v in raw.get("orgs", {}).items()}
        self.remotes = {}
        self.paths = []
        self.names = {}
        for entry in raw.get("repos", []):
            target = (entry["org"], entry["product"], entry["repo"])
            for r in entry.get("remotes", []):
                self.remotes[r.lower().strip()] = target
            for p in entry.get("paths", []):
                self.paths.append((expand_home(p).lower().rstrip("/"), target))
            for n in entry.get("names", []):
                self.names[n.lower().strip()] = target
        self.paths.sort(key=lambda x: -len(x[0]))

        self.umbrellas = []
        for u in raw.get("umbrella", {}).get("paths", []):
            self.umbrellas.append((
                expand_home(u["path"]).lower().rstrip("/"),
                u["org"],
                u.get("default_product"),
                u.get("default_repo"),
            ))
        self.umbrellas.sort(key=lambda x: -len(x[0]))

        disc = raw.get("discovery") or {}
        self.org_dirs = [expand_home(p).rstrip("/") for p in disc.get("org_dirs", [])]
        self.worktree_roots = [
            expand_home(p).rstrip("/")
            for p in disc.get("worktree_roots", ["~/.codex/worktrees", "~/.gemini/antigravity/worktrees"])
        ]
        self.extra_path_prefixes = [expand_home(p).rstrip("/") for p in disc.get("extra_path_prefixes", [])]

        self.path_rules = [
            (r["contains"].lower(), (r["org"], r["product"], r["repo"]))
            for r in raw.get("path_rules", [])
        ]
        self.discovered_remotes = {}

    def meta_collector_config(self):
        return {
            "umbrella_paths": [u[0] for u in self.umbrellas],
            "org_dirs": self.org_dirs,
            "worktree_roots": self.worktree_roots,
            "extra_path_prefixes": self.extra_path_prefixes,
        }

    def add_discovered_remotes(self, remotes_map):
        for p, rem in (remotes_map or {}).items():
            self.discovered_remotes[p.lower().rstrip("/")] = rem.lower().strip()

    def _strip_worktree_repo_name(self, low_path):
        for wt in sorted(self.worktree_roots, key=len, reverse=True):
            wlow = wt.lower()
            if not low_path.startswith(wlow + "/"):
                continue
            rest = low_path[len(wlow) + 1:].split("/")
            if wlow.endswith("/.codex/worktrees"):
                if len(rest) >= 2:
                    return rest[1]
                return rest[0]
            raw = rest[0]
            raw = re.sub(r"-\d{6,}$", "", raw)
            return raw
        return None

    def match_remote(self, remote):
        if not remote:
            return None
        r = remote.lower().strip()
        r = re.sub(r"\.git$", "", r)
        m = re.search(r"[:/]([^/:]+/[^/]+)$", r) if ("://" in r or r.startswith("git@")) else None
        if m:
            r = m.group(1)
        return self.remotes.get(r)

    def match_umbrella(self, path):
        if not path:
            return None
        low = path.lower().rstrip("/")
        for up, uorg, dprod, drepo in self.umbrellas:
            if low == up:
                return (uorg, dprod, drepo)
        return None

    def decode_claude_project_dir(self, proj_dir):
        if not proj_dir:
            return None
        # Build longest-first encoded prefix map dynamically from configured paths.
        candidates = set()
        for up, _, _, _ in self.umbrellas:
            candidates.add(up)
        for p in self.org_dirs:
            candidates.add(p)
        for p in self.worktree_roots:
            candidates.add(p)
        for p in self.extra_path_prefixes:
            candidates.add(p)
        for p, _ in self.paths:
            candidates.add(p)

        def encode(path):
            return re.sub(r"[^A-Za-z0-9]", "-", path)

        enc_map = sorted(((encode(c).lower(), c) for c in candidates if c), key=lambda x: -len(x[0]))
        low = proj_dir.lower()
        for enc, real in enc_map:
            if low == enc:
                return real
            if low.startswith(enc + "-"):
                return real.rstrip("/") + "/" + proj_dir[len(enc) + 1:]
        return proj_dir

    def resolve_path(self, path):
        """Return (org, product, repo) or None if unmapped; does NOT match umbrella roots."""
        if not path:
            return None
        clean = path
        if clean.startswith("file://"):
            clean = clean[7:]
            clean = re.sub(r"%20", " ", clean)
        low = clean.lower().rstrip("/")
        if self.match_umbrella(low):
            return None

        for rpath, rem in self.discovered_remotes.items():
            if low == rpath or low.startswith(rpath + "/"):
                hit = self.match_remote(rem)
                if hit:
                    return hit

        for prefix, target in self.paths:
            if low == prefix or low.startswith(prefix + "/"):
                return target
            if prefix.endswith("-") and low.startswith(prefix):
                return target

        wt_name = self._strip_worktree_repo_name(low)
        if wt_name:
            hit = self.names.get(wt_name.lower())
            if hit:
                return hit
            for k in sorted(self.names.keys(), key=len, reverse=True):
                if wt_name.lower().startswith(k + "-"):
                    return self.names[k]

        for needle, target in self.path_rules:
            if needle in low:
                return target
        return None


def canonical_session_id(agent, period):
    if agent == "codex":
        m = UUID_RE.search(period)
        return m.group(1).lower() if m else period
    return period


def token_weight(toks):
    return sum((toks.get(k) or 0) * w for k, w in COST_WEIGHTS.items())


def resolve_claude_entry(manifest, meta_claude, sid):
    info = meta_claude.get(sid)
    if not info:
        for k, v in meta_claude.items():
            if not v.get("is_subagent") and v.get("session_id") == sid:
                info = v
                break
    if not info:
        return ("unmapped", "unmapped", "unmapped"), "unmapped", None, f"missing-meta:{sid}"

    cwd = info.get("cwd") or manifest.decode_claude_project_dir(info.get("project_dir"))
    splits = info.get("splits")
    umb = manifest.match_umbrella(cwd)
    if umb:
        if splits:
            return None, "turn_split", (umb, splits), cwd
        uorg, dprod, drepo = umb
        if dprod and drepo:
            return (uorg, dprod, drepo), "exact", None, cwd
        if uorg == "cross-org":
            return ("unmapped", "unmapped", "unmapped"), "unattributed", None, cwd
        return (uorg, "unattributed", "unattributed"), "unattributed", None, cwd

    hit = manifest.resolve_path(cwd)
    if hit:
        return hit, "exact", None, cwd
    return ("unmapped", "unmapped", "unmapped"), "unmapped", None, cwd


def resolve_codex_entry(manifest, meta_codex, tid, seen=None):
    if seen is None:
        seen = set()
    if tid in seen:
        return ("unmapped", "unmapped", "unmapped"), "unmapped", None, f"cycle:{tid}"
    seen.add(tid)

    info = meta_codex.get(tid)
    if not info:
        return ("unmapped", "unmapped", "unmapped"), "unmapped", None, f"missing-meta:{tid}"

    cwd = info.get("cwd")
    git_url = info.get("git_url")
    splits = info.get("splits")
    umb = manifest.match_umbrella(cwd)
    if umb:
        if splits:
            return None, "turn_split", (umb, splits), cwd
        pid = info.get("parent_id")
        if pid and pid in meta_codex:
            p_res = resolve_codex_entry(manifest, meta_codex, pid, seen)
            if p_res[0] is None or p_res[0][0] != "unmapped":
                return p_res
        uorg, dprod, drepo = umb
        if dprod and drepo:
            return (uorg, dprod, drepo), "exact", None, cwd
        if uorg == "cross-org":
            return ("unmapped", "unmapped", "unmapped"), "unattributed", None, cwd
        return (uorg, "unattributed", "unattributed"), "unattributed", None, cwd

    hit = manifest.match_remote(git_url)
    if hit:
        return hit, "exact", None, f"{git_url} ({cwd})"
    hit = manifest.resolve_path(cwd)
    if hit:
        return hit, "exact", None, cwd
    pid = info.get("parent_id")
    if pid and pid in meta_codex:
        return resolve_codex_entry(manifest, meta_codex, pid, seen)
    return ("unmapped", "unmapped", "unmapped"), "unmapped", None, cwd


def resolve_antigravity_entry(manifest, meta_ag, cid, seen=None):
    if seen is None:
        seen = set()
    if cid in seen:
        return ("unmapped", "unmapped", "unmapped"), "unmapped", None, f"cycle:{cid}"
    seen.add(cid)

    info = meta_ag.get(cid)
    if not info:
        return ("unmapped", "unmapped", "unmapped"), "unmapped", None, f"missing-meta:{cid}"

    uris = info.get("workspace_uris") or []
    targets = []
    for u in uris:
        hit = manifest.resolve_path(u)
        if hit and hit not in targets:
            targets.append(hit)

    if len(targets) == 1:
        return targets[0], "exact", None, uris[0]
    if len(targets) > 1:
        products = {(t[0], t[1]) for t in targets}
        if len(products) == 1:
            org, prod = next(iter(products))
            return (org, prod, "multi-repo"), "exact", None, ",".join(uris)
        return None, "turn_split_even", targets, ",".join(uris)

    pid = info.get("parent_id")
    if pid and pid in meta_ag:
        return resolve_antigravity_entry(manifest, meta_ag, pid, seen)
    return ("unmapped", "unmapped", "unmapped"), "unmapped", None, ",".join(uris) or f"empty:{cid}"


def resolve_gemini_entry(manifest, meta_gm, sid):
    info = meta_gm.get(sid)
    if not info:
        return ("unmapped", "unmapped", "unmapped"), "unmapped", None, f"missing-meta:{sid}"
    pr = info.get("project_root")
    if pr:
        hit = manifest.resolve_path(pr)
        if hit:
            return hit, "exact", None, pr
        umb = manifest.match_umbrella(pr)
        if umb and umb[1] and umb[2]:
            return (umb[0], umb[1], umb[2]), "exact", None, pr
    return ("unmapped", "unmapped", "unmapped"), "unmapped", None, pr or info.get("tmp_name")


def resolve_copilot_entry(manifest, meta_cp, sid):
    info = meta_cp.get(sid)
    if not info:
        return ("unmapped", "unmapped", "unmapped"), "unmapped", None, f"missing-meta:{sid}"
    hit = manifest.match_remote(info.get("repository"))
    if hit:
        return hit, "exact", None, info.get("repository")
    hit = manifest.resolve_path(info.get("cwd"))
    if hit:
        return hit, "exact", None, info.get("cwd")
    return ("unmapped", "unmapped", "unmapped"), "unmapped", None, info.get("cwd") or info.get("repository")


def resolve_opencode_entry(manifest, meta_oc, sid, seen=None):
    if seen is None:
        seen = set()
    if sid in seen:
        return ("unmapped", "unmapped", "unmapped"), "unmapped", None, f"cycle:{sid}"
    seen.add(sid)
    info = meta_oc.get(sid)
    if not info:
        return ("unmapped", "unmapped", "unmapped"), "unmapped", None, f"missing-meta:{sid}"
    hit = manifest.resolve_path(info.get("directory"))
    if hit:
        return hit, "exact", None, info.get("directory")
    pid = info.get("parent_id")
    if pid and pid in meta_oc:
        return resolve_opencode_entry(manifest, meta_oc, pid, seen)
    return ("unmapped", "unmapped", "unmapped"), "unmapped", None, info.get("directory")


def allocate_splits(manifest, umb, splits, session_row):
    """Map raw split keys to (org, product, repo, attribution) and allocate exact session cost."""
    uorg, dprod, drepo = umb
    merged = defaultdict(lambda: {"input": 0.0, "output": 0.0, "reasoning": 0.0, "cache_write": 0.0, "cache_read": 0.0})
    for raw_key, toks in splits.items():
        if raw_key == "__UNATTRIBUTED__":
            if dprod and drepo:
                bkey = (uorg, dprod, drepo, "unattributed")
            elif uorg == "cross-org":
                bkey = ("unmapped", "unmapped", "unmapped", "unattributed")
            else:
                bkey = (uorg, "unattributed", "unattributed", "unattributed")
        else:
            hit = manifest.resolve_path(raw_key)
            if hit:
                bkey = (hit[0], hit[1], hit[2], "turn_split")
            else:
                sub_umb = manifest.match_umbrella(raw_key)
                if sub_umb and sub_umb[0] != "cross-org":
                    bkey = (sub_umb[0], "unattributed", "unattributed", "unattributed")
                elif uorg != "cross-org":
                    bkey = (uorg, "unattributed", "unattributed", "unattributed")
                else:
                    bkey = ("unmapped", "unmapped", "unmapped", "unattributed")
        for tk in ("input", "output", "reasoning", "cache_write", "cache_read"):
            merged[bkey][tk] += float(toks.get(tk) or 0.0)

    weights = {k: token_weight(v) for k, v in merged.items()}
    total_w = sum(weights.values())
    if total_w <= 0:
        n = len(merged)
        weights = {k: 1.0 / n for k in merged}
        total_w = 1.0

    total_cost = float(session_row.get("totalCost") or 0.0)
    total_toks = int(session_row.get("totalTokens") or 0)
    out = []
    for k, w in weights.items():
        frac = w / total_w
        out.append({
            "org": k[0],
            "product": k[1],
            "repo": k[2],
            "attribution": k[3],
            "cost": total_cost * frac,
            "tokens": total_toks * frac,
            "sessions": frac,
        })
    return out


def parse_date(row):
    md = row.get("metadata") or {}
    la = md.get("lastActivity") or md.get("firstActivity") or ""
    return la[:10] if len(la) >= 10 else ""


def load_device(cc_path, meta_path, device_label):
    with open(cc_path) as f:
        cc = json.load(f)
    with open(meta_path) as f:
        meta = json.load(f)
    return {
        "device": device_label or meta.get("device") or os.path.basename(cc_path),
        "ccusage": cc,
        "meta": meta,
    }


def fmt_usd(v):
    return f"${v:,.2f}"


def fmt_tok(v):
    if v >= 1e9:
        return f"{v/1e9:.2f}B"
    if v >= 1e6:
        return f"{v/1e6:.1f}M"
    if v >= 1e3:
        return f"{v/1e3:.1f}K"
    return f"{int(v)}"


def default_manifest_path():
    xdg = os.environ.get("XDG_CONFIG_HOME", os.path.join(os.path.expanduser("~"), ".config"))
    cand = os.path.join(xdg, "token-cost", "projects.toml")
    if os.path.exists(cand):
        return cand
    return os.path.join(os.path.dirname(__file__), "projects.example.toml")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--manifest", default=default_manifest_path())
    ap.add_argument("--print-meta-config", action="store_true", help="Emit JSON config for collect_meta.py and exit")
    ap.add_argument("--source", action="append", help="DEVICE:CCUSAGE_JSON:META_JSON (repeatable)")
    ap.add_argument("--since", default="", help="Filter lastActivity >= YYYY-MM-DD")
    ap.add_argument("--until", default="", help="Filter lastActivity <= YYYY-MM-DD")
    ap.add_argument("--device", default="", help="Restrict to one device")
    ap.add_argument("--agent", default="", help="Restrict to one agent")
    ap.add_argument("--level", choices=("org", "product", "repo"), default="repo")
    ap.add_argument("--format", choices=("table", "csv", "json"), default="table")
    ap.add_argument("--min-cost", type=float, default=0.0)
    ap.add_argument("--top-unmapped", type=int, default=20)
    args = ap.parse_args()

    manifest = Manifest(args.manifest)
    if args.print_meta_config:
        json.dump(manifest.meta_collector_config(), sys.stdout)
        return
    if not args.source:
        ap.error("--source is required unless --print-meta-config is passed")

    devices = []
    for spec in args.source:
        dev, cc_p, meta_p = spec.split(":", 2)
        d = load_device(cc_p, meta_p, dev)
        manifest.add_discovered_remotes(d["meta"].get("git_remotes"))
        devices.append(d)

    deduped = {}
    dup_count = 0
    for d in devices:
        dev = d["device"]
        for row in d["ccusage"].get("session", []):
            ag = row.get("agent", "unknown")
            if args.agent and ag != args.agent:
                continue
            dt = parse_date(row)
            if args.since and dt and dt < args.since:
                continue
            if args.until and dt and dt > args.until:
                continue
            csid = canonical_session_id(ag, row.get("period", ""))
            key = (ag, csid)
            if key in deduped:
                dup_count += 1
                prev_cost = float(deduped[key]["row"].get("totalCost") or 0.0)
                cur_cost = float(row.get("totalCost") or 0.0)
                if cur_cost <= prev_cost:
                    continue
            deduped[key] = {"device": dev, "row": row, "meta": d["meta"], "csid": csid, "date": dt}

    records = []
    unmapped_debug = defaultdict(lambda: {"cost": 0.0, "sessions": 0, "agents": set()})
    recon_cc = defaultdict(float)
    recon_attr = defaultdict(float)
    estimated_models = set()
    unpriced_models = set()
    lmstudio_summary = []

    for d in devices:
        tot = d["ccusage"].get("totals") or {}
        estimated_models.update(tot.get("estimatedModels") or [])
        unpriced_models.update(tot.get("unpricedModels") or [])
        lm = d["meta"].get("lmstudio") or {}
        if lm.get("conversation_count"):
            lmstudio_summary.append((d["device"], lm["conversation_count"], lm.get("total_bytes", 0)))

    for (ag, csid), item in deduped.items():
        dev = item["device"]
        if args.device and dev != args.device:
            continue
        row = item["row"]
        meta = item["meta"]
        cost = float(row.get("totalCost") or 0.0)
        toks = int(row.get("totalTokens") or 0)
        recon_cc[(dev, ag)] += cost

        if ag == "claude":
            target, attr, extra, dbg = resolve_claude_entry(manifest, meta.get("claude", {}), csid)
        elif ag == "codex":
            target, attr, extra, dbg = resolve_codex_entry(manifest, meta.get("codex", {}), csid)
        elif ag == "antigravity":
            target, attr, extra, dbg = resolve_antigravity_entry(manifest, meta.get("antigravity", {}), csid)
        elif ag == "gemini":
            target, attr, extra, dbg = resolve_gemini_entry(manifest, meta.get("gemini", {}), csid)
        elif ag == "copilot":
            target, attr, extra, dbg = resolve_copilot_entry(manifest, meta.get("copilot", {}), csid)
        elif ag == "opencode":
            target, attr, extra, dbg = resolve_opencode_entry(manifest, meta.get("opencode", {}), csid)
        else:
            target, attr, extra, dbg = ("unmapped", "unmapped", ag), "unmapped", None, f"{ag}:{csid}"

        if target is None and attr == "turn_split":
            umb, splits = extra
            for p in allocate_splits(manifest, umb, splits, row):
                p["device"] = dev
                p["agent"] = ag
                records.append(p)
                recon_attr[(dev, ag)] += p["cost"]
                if p["org"] == "unmapped":
                    unmapped_debug[f"umbrella:{dbg}"]["cost"] += p["cost"]
                    unmapped_debug[f"umbrella:{dbg}"]["sessions"] += p["sessions"]
                    unmapped_debug[f"umbrella:{dbg}"]["agents"].add(ag)
        elif target is None and attr == "turn_split_even":
            n = len(extra)
            for t in extra:
                rec = {
                    "org": t[0],
                    "product": t[1],
                    "repo": t[2],
                    "attribution": "turn_split",
                    "cost": cost / n,
                    "tokens": toks / n,
                    "sessions": 1.0 / n,
                    "device": dev,
                    "agent": ag,
                }
                records.append(rec)
                recon_attr[(dev, ag)] += rec["cost"]
        else:
            rec = {
                "org": target[0],
                "product": target[1],
                "repo": target[2],
                "attribution": attr,
                "cost": cost,
                "tokens": toks,
                "sessions": 1.0,
                "device": dev,
                "agent": ag,
            }
            records.append(rec)
            recon_attr[(dev, ag)] += cost
            if target[0] == "unmapped":
                unmapped_debug[str(dbg)]["cost"] += cost
                unmapped_debug[str(dbg)]["sessions"] += 1
                unmapped_debug[str(dbg)]["agents"].add(ag)

    def group_key(r):
        if args.level == "org":
            return (r["org"],)
        if args.level == "product":
            return (r["org"], r["product"])
        return (r["org"], r["product"], r["repo"])

    agg = defaultdict(lambda: {"exact": 0.0, "turn_split": 0.0, "unattributed": 0.0, "unmapped": 0.0, "total": 0.0, "tokens": 0.0, "sessions": 0.0, "by_agent": defaultdict(float), "by_device": defaultdict(float)})
    org_agg = defaultdict(lambda: {"exact": 0.0, "turn_split": 0.0, "unattributed": 0.0, "unmapped": 0.0, "total": 0.0, "tokens": 0.0, "sessions": 0.0})
    dev_agg = defaultdict(lambda: {"total": 0.0, "tokens": 0.0, "sessions": 0.0})
    ag_agg = defaultdict(lambda: {"total": 0.0, "tokens": 0.0, "sessions": 0.0})

    for r in records:
        k = group_key(r)
        b = agg[k]
        b[r["attribution"]] += r["cost"]
        b["total"] += r["cost"]
        b["tokens"] += r["tokens"]
        b["sessions"] += r["sessions"]
        b["by_agent"][r["agent"]] += r["cost"]
        b["by_device"][r["device"]] += r["cost"]

        ob = org_agg[r["org"]]
        ob[r["attribution"]] += r["cost"]
        ob["total"] += r["cost"]
        ob["tokens"] += r["tokens"]
        ob["sessions"] += r["sessions"]

        dev_agg[r["device"]]["total"] += r["cost"]
        dev_agg[r["device"]]["tokens"] += r["tokens"]
        dev_agg[r["device"]]["sessions"] += r["sessions"]

        ag_agg[r["agent"]]["total"] += r["cost"]
        ag_agg[r["agent"]]["tokens"] += r["tokens"]
        ag_agg[r["agent"]]["sessions"] += r["sessions"]

    if args.format == "json":
        payload = {
            "orgs": dict(org_agg),
            "rows": [
                {
                    "key": list(k),
                    "exact": v["exact"],
                    "turn_split": v["turn_split"],
                    "unattributed": v["unattributed"],
                    "unmapped": v["unmapped"],
                    "total": v["total"],
                    "tokens": v["tokens"],
                    "sessions": v["sessions"],
                    "by_agent": dict(v["by_agent"]),
                    "by_device": dict(v["by_device"]),
                }
                for k, v in sorted(agg.items(), key=lambda x: -x[1]["total"])
                if v["total"] >= args.min_cost
            ],
            "by_device": dict(dev_agg),
            "by_agent": dict(ag_agg),
            "deduped_sessions_dropped": dup_count,
            "reconciliation": {
                f"{dev}:{ag}": {"ccusage": recon_cc[(dev, ag)], "attributed": recon_attr[(dev, ag)], "delta": recon_attr[(dev, ag)] - recon_cc[(dev, ag)]}
                for (dev, ag) in sorted(set(recon_cc) | set(recon_attr))
            },
            "estimated_models": sorted(estimated_models),
            "unpriced_models": sorted(unpriced_models),
            "unmapped_top": [
                {"hint": h, "cost": v["cost"], "sessions": v["sessions"], "agents": sorted(v["agents"])}
                for h, v in sorted(unmapped_debug.items(), key=lambda x: -x[1]["cost"])[: args.top_unmapped]
            ],
            "lmstudio_local_zero_usd": [{"device": d, "conversations": c, "bytes": b} for d, c, b in lmstudio_summary],
        }
        json.dump(payload, sys.stdout, indent=2)
        print()
        return

    if args.format == "csv":
        w = csv.writer(sys.stdout)
        cols = ["org"] + (["product"] if args.level in ("product", "repo") else []) + (["repo"] if args.level == "repo" else [])
        w.writerow(cols + ["exact_usd", "turn_split_usd", "unattributed_usd", "unmapped_usd", "total_usd", "tokens", "sessions"])
        for k, v in sorted(agg.items(), key=lambda x: -x[1]["total"]):
            if v["total"] < args.min_cost:
                continue
            w.writerow(list(k) + [f"{v['exact']:.2f}", f"{v['turn_split']:.2f}", f"{v['unattributed']:.2f}", f"{v['unmapped']:.2f}", f"{v['total']:.2f}", int(v["tokens"]), f"{v['sessions']:.1f}"])
        return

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
    for dev, v in sorted(dev_agg.items(), key=lambda x: -x[1]["total"]):
        pct = (v["total"] / grand_total * 100) if grand_total else 0
        print(f"  {dev:<18} {fmt_usd(v['total']):>12}  ({pct:5.1f}%)  {fmt_tok(v['tokens']):>9}  {v['sessions']:>6.0f} sessions")

    print("\n=== BY AGENT ===")
    for ag, v in sorted(ag_agg.items(), key=lambda x: -x[1]["total"]):
        pct = (v["total"] / grand_total * 100) if grand_total else 0
        print(f"  {ag:<18} {fmt_usd(v['total']):>12}  ({pct:5.1f}%)  {fmt_tok(v['tokens']):>9}  {v['sessions']:>6.0f} sessions")

    if args.level != "org":
        print(f"\n=== BY {args.level.upper()} (min {fmt_usd(args.min_cost)}) ===")
        header = f"{'Org':<18} {'Product':<22}" + (f" {'Repo':<28}" if args.level == "repo" else "") + f" {'Exact':>11} {'Split':>10} {'Unattr':>10} {'Total':>11} {'Tokens':>8}"
        print(header)
        for k, v in sorted(agg.items(), key=lambda x: (x[0][0], -x[1]["total"])):
            if v["total"] < args.min_cost:
                continue
            row_s = f"{k[0]:<18} {k[1]:<22}" + (f" {k[2]:<28}" if args.level == "repo" else "")
            print(f"{row_s} {fmt_usd(v['exact']):>11} {fmt_usd(v['turn_split']):>10} {fmt_usd(v['unattributed'] + v['unmapped']):>10} {fmt_usd(v['total']):>11} {fmt_tok(v['tokens']):>8}")

    if unmapped_debug:
        print(f"\n=== TOP {args.top_unmapped} UNMAPPED ===")
        for h, v in sorted(unmapped_debug.items(), key=lambda x: -x[1]["cost"])[: args.top_unmapped]:
            print(f"  {fmt_usd(v['cost']):>11}  {v['sessions']:>5.1f}s  [{','.join(sorted(v['agents']))}]  {h}")

    print("\n=== RECONCILIATION (attributed vs ccusage) ===")
    bad = 0
    for dev, ag in sorted(set(recon_cc) | set(recon_attr)):
        cc_v = recon_cc[(dev, ag)]
        at_v = recon_attr[(dev, ag)]
        delta = at_v - cc_v
        flag = "  <-- CHECK" if abs(delta) > 0.01 else ""
        if flag:
            bad += 1
        print(f"  {dev:<14} {ag:<12} ccusage={fmt_usd(cc_v):>12}  attr={fmt_usd(at_v):>12}  delta={delta:+.4f}{flag}")
    print(f"  cross-device duplicate sessions dropped: {dup_count}")
    if estimated_models:
        print(f"  estimated-price models: {', '.join(sorted(estimated_models))}")
    if unpriced_models:
        print(f"  unpriced models ($0): {', '.join(sorted(unpriced_models))}")
    if lmstudio_summary:
        print("  LM Studio local ($0, excluded from USD): " + ", ".join(f"{d}: {c} chats ({b/1e6:.1f} MB)" for d, c, b in lmstudio_summary))
    if bad:
        sys.exit(2)


if __name__ == "__main__":
    main()
