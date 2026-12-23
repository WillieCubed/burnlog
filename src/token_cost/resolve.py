"""Session attribution, subagent inheritance, splitting, and deduplication."""

from collections import defaultdict

from .common import canonical_session_id, parse_date, token_weight

UNMAPPED = ("unmapped", "unmapped", "unmapped")


def _umbrella_fallback(umb, cwd):
    uorg, dprod, drepo = umb
    if dprod and drepo:
        return (uorg, dprod, drepo), "exact", None, cwd
    if uorg == "cross-org":
        return UNMAPPED, "unattributed", None, cwd
    return (uorg, "unattributed", "unattributed"), "unattributed", None, cwd


def resolve_claude_entry(manifest, meta_claude, sid):
    info = meta_claude.get(sid)
    if not info:
        info = next(
            (v for v in meta_claude.values() if not v.get("is_subagent") and v.get("session_id") == sid),
            None,
        )
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{sid}"

    cwd = info.get("cwd") or manifest.decode_claude_project_dir(info.get("project_dir"))
    umb = manifest.match_umbrella(cwd)
    if umb:
        if info.get("splits"):
            return None, "turn_split", (umb, info["splits"]), cwd
        return _umbrella_fallback(umb, cwd)

    hit = manifest.resolve_path(cwd)
    return (hit, "exact", None, cwd) if hit else (UNMAPPED, "unmapped", None, cwd)


def resolve_codex_entry(manifest, meta_codex, tid, seen=None):
    seen = set() if seen is None else seen
    if tid in seen:
        return UNMAPPED, "unmapped", None, f"cycle:{tid}"
    seen.add(tid)

    info = meta_codex.get(tid)
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{tid}"

    cwd = info.get("cwd")
    umb = manifest.match_umbrella(cwd)
    if umb:
        if info.get("splits"):
            return None, "turn_split", (umb, info["splits"]), cwd
        pid = info.get("parent_id")
        if pid and pid in meta_codex:
            parent_res = resolve_codex_entry(manifest, meta_codex, pid, seen)
            if parent_res[0] is None or parent_res[0][0] != "unmapped":
                return parent_res
        return _umbrella_fallback(umb, cwd)

    hit = manifest.match_remote(info.get("git_url"))
    if hit:
        return hit, "exact", None, f"{info.get('git_url')} ({cwd})"
    hit = manifest.resolve_path(cwd)
    if hit:
        return hit, "exact", None, cwd
    pid = info.get("parent_id")
    if pid and pid in meta_codex:
        return resolve_codex_entry(manifest, meta_codex, pid, seen)
    return UNMAPPED, "unmapped", None, cwd


def resolve_antigravity_entry(manifest, meta_ag, cid, seen=None):
    seen = set() if seen is None else seen
    if cid in seen:
        return UNMAPPED, "unmapped", None, f"cycle:{cid}"
    seen.add(cid)

    info = meta_ag.get(cid)
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{cid}"

    uris = info.get("workspace_uris") or []
    targets = []
    for uri in uris:
        hit = manifest.resolve_path(uri)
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
    return UNMAPPED, "unmapped", None, ",".join(uris) or f"empty:{cid}"


def resolve_gemini_entry(manifest, meta_gm, sid):
    info = meta_gm.get(sid)
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{sid}"
    project_root = info.get("project_root")
    if project_root:
        hit = manifest.resolve_path(project_root)
        if hit:
            return hit, "exact", None, project_root
        umb = manifest.match_umbrella(project_root)
        if umb and umb[1] and umb[2]:
            return (umb[0], umb[1], umb[2]), "exact", None, project_root
    return UNMAPPED, "unmapped", None, project_root or info.get("tmp_name")


def resolve_copilot_entry(manifest, meta_cp, sid):
    info = meta_cp.get(sid)
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{sid}"
    hit = manifest.match_remote(info.get("repository"))
    if hit:
        return hit, "exact", None, info.get("repository")
    hit = manifest.resolve_path(info.get("cwd"))
    if hit:
        return hit, "exact", None, info.get("cwd")
    return UNMAPPED, "unmapped", None, info.get("cwd") or info.get("repository")


def resolve_opencode_entry(manifest, meta_oc, sid, seen=None):
    seen = set() if seen is None else seen
    if sid in seen:
        return UNMAPPED, "unmapped", None, f"cycle:{sid}"
    seen.add(sid)

    info = meta_oc.get(sid)
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{sid}"
    hit = manifest.resolve_path(info.get("directory"))
    if hit:
        return hit, "exact", None, info.get("directory")
    pid = info.get("parent_id")
    if pid and pid in meta_oc:
        return resolve_opencode_entry(manifest, meta_oc, pid, seen)
    return UNMAPPED, "unmapped", None, info.get("directory")


RESOLVERS = {
    "claude": ("claude", resolve_claude_entry),
    "codex": ("codex", resolve_codex_entry),
    "antigravity": ("antigravity", resolve_antigravity_entry),
    "gemini": ("gemini", resolve_gemini_entry),
    "copilot": ("copilot", resolve_copilot_entry),
    "opencode": ("opencode", resolve_opencode_entry),
}


def resolve_session(manifest, meta, agent, csid):
    entry = RESOLVERS.get(agent)
    if not entry:
        return ("unmapped", "unmapped", agent), "unmapped", None, f"{agent}:{csid}"
    meta_key, fn = entry
    return fn(manifest, meta.get(meta_key, {}), csid)


def allocate_splits(manifest, umb, splits, session_row):
    """Map raw split keys to canonical buckets and conserve session totalCost."""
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
        weights = {k: 1.0 / len(merged) for k in merged}
        total_w = 1.0

    total_cost = float(session_row.get("totalCost") or 0.0)
    total_toks = int(session_row.get("totalTokens") or 0)
    return [
        {
            "org": k[0],
            "product": k[1],
            "repo": k[2],
            "attribution": k[3],
            "cost": total_cost * (w / total_w),
            "tokens": total_toks * (w / total_w),
            "sessions": w / total_w,
        }
        for k, w in weights.items()
    ]


def dedupe_sessions(devices, agent_filter="", since="", until=""):
    """Deduplicate sessions across devices by (agent, canonical_session_id)."""
    deduped = {}
    dup_count = 0
    for dev in devices:
        dev_name = dev["device"]
        for row in dev["ccusage"].get("session", []):
            ag = row.get("agent", "unknown")
            if agent_filter and ag != agent_filter:
                continue
            dt_s = parse_date(row)
            if since and dt_s and dt_s < since:
                continue
            if until and dt_s and dt_s > until:
                continue
            csid = canonical_session_id(ag, row.get("period", ""))
            key = (ag, csid)
            if key in deduped:
                dup_count += 1
                if float(row.get("totalCost") or 0.0) <= float(deduped[key]["row"].get("totalCost") or 0.0):
                    continue
            deduped[key] = {"device": dev_name, "row": row, "meta": dev["meta"], "csid": csid, "date": dt_s}
    return deduped, dup_count
