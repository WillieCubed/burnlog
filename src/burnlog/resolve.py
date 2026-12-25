"""Session attribution, subagent inheritance, model-keyed splitting, and deduplication."""

from collections import defaultdict

from .common import canonical_session_id, parse_date, token_weight

UNMAPPED = ("unmapped", "unmapped", "unmapped")
_TOK_KEYS = ("input", "output", "reasoning", "cache_write", "cache_read")


def _umbrella_fallback(umb, cwd):
    uorg, dprod, drepo = umb
    if dprod and drepo:
        return (uorg, dprod, drepo), "exact", None, cwd
    if uorg == "cross-org":
        return UNMAPPED, "unattributed", None, cwd
    return (uorg, "unattributed", "unattributed"), "unattributed", None, cwd


def resolve_claude_entry(manifest, meta_claude, sid, host_home=None):
    info = meta_claude.get(sid)
    if not info:
        info = next(
            (v for v in meta_claude.values() if not v.get("is_subagent") and v.get("session_id") == sid),
            None,
        )
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{sid}"

    cwd = info.get("cwd") or manifest.decode_claude_project_dir(info.get("project_dir"), host_home=host_home)
    umb = manifest.match_umbrella(cwd, host_home=host_home)
    if umb:
        if info.get("splits"):
            return None, "turn_split", (umb, info["splits"], info.get("splits_by_model")), cwd
        return _umbrella_fallback(umb, cwd)

    hit = manifest.resolve_path(cwd, host_home=host_home)
    return (hit, "exact", None, cwd) if hit else (UNMAPPED, "unmapped", None, cwd)


def resolve_codex_entry(manifest, meta_codex, tid, seen=None, host_home=None):
    seen = set() if seen is None else seen
    if tid in seen:
        return UNMAPPED, "unmapped", None, f"cycle:{tid}"
    seen.add(tid)

    info = meta_codex.get(tid)
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{tid}"

    cwd = info.get("cwd")
    umb = manifest.match_umbrella(cwd, host_home=host_home)
    if umb:
        if info.get("splits"):
            return None, "turn_split", (umb, info["splits"], info.get("splits_by_model")), cwd
        pid = info.get("parent_id")
        if pid and pid in meta_codex:
            parent_res = resolve_codex_entry(manifest, meta_codex, pid, seen, host_home=host_home)
            if parent_res[0] is None or parent_res[0][0] != "unmapped":
                return parent_res
        return _umbrella_fallback(umb, cwd)

    hit = manifest.match_remote(info.get("git_url"))
    if hit:
        return hit, "exact", None, f"{info.get('git_url')} ({cwd})"
    hit = manifest.resolve_path(cwd, host_home=host_home)
    if hit:
        return hit, "exact", None, cwd
    pid = info.get("parent_id")
    if pid and pid in meta_codex:
        return resolve_codex_entry(manifest, meta_codex, pid, seen, host_home=host_home)
    return UNMAPPED, "unmapped", None, cwd


def resolve_antigravity_entry(manifest, meta_ag, cid, seen=None, host_home=None):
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
        hit = manifest.resolve_path(uri, host_home=host_home)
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
        return resolve_antigravity_entry(manifest, meta_ag, pid, seen, host_home=host_home)
    return UNMAPPED, "unmapped", None, ",".join(uris) or f"empty:{cid}"


def resolve_gemini_entry(manifest, meta_gm, sid, host_home=None):
    info = meta_gm.get(sid)
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{sid}"
    project_root = info.get("project_root")
    if project_root:
        hit = manifest.resolve_path(project_root, host_home=host_home)
        if hit:
            return hit, "exact", None, project_root
        umb = manifest.match_umbrella(project_root, host_home=host_home)
        if umb and umb[1] and umb[2]:
            return (umb[0], umb[1], umb[2]), "exact", None, project_root
    return UNMAPPED, "unmapped", None, project_root or info.get("tmp_name")


def resolve_copilot_entry(manifest, meta_cp, sid, host_home=None):
    info = meta_cp.get(sid)
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{sid}"
    hit = manifest.match_remote(info.get("repository"))
    if hit:
        return hit, "exact", None, info.get("repository")
    hit = manifest.resolve_path(info.get("cwd"), host_home=host_home)
    if hit:
        return hit, "exact", None, info.get("cwd")
    return UNMAPPED, "unmapped", None, info.get("cwd") or info.get("repository")


def resolve_opencode_entry(manifest, meta_oc, sid, seen=None, host_home=None):
    seen = set() if seen is None else seen
    if sid in seen:
        return UNMAPPED, "unmapped", None, f"cycle:{sid}"
    seen.add(sid)

    info = meta_oc.get(sid)
    if not info:
        return UNMAPPED, "unmapped", None, f"missing-meta:{sid}"
    hit = manifest.resolve_path(info.get("directory"), host_home=host_home)
    if hit:
        return hit, "exact", None, info.get("directory")
    pid = info.get("parent_id")
    if pid and pid in meta_oc:
        return resolve_opencode_entry(manifest, meta_oc, pid, seen, host_home=host_home)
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
    return fn(manifest, meta.get(meta_key, {}), csid, host_home=meta.get("home"))


def resolve_session_with_fallback(manifest, item, agent, csid):
    """Resolve using the winning device's metadata, falling back on missing-meta."""
    res = resolve_session(manifest, item["meta"], agent, csid)
    used_meta = item["meta"]
    if str(res[3]).startswith("missing-meta:"):
        for _alt_dev, alt_meta in item.get("alt_metas") or []:
            cand = resolve_session(manifest, alt_meta, agent, csid)
            if not str(cand[3]).startswith("missing-meta:"):
                return cand, alt_meta
    return res, used_meta


def _bucket_key_for_split(manifest, umb, raw_key, host_home=None):
    uorg, dprod, drepo = umb
    if raw_key == "__UNATTRIBUTED__":
        if dprod and drepo:
            return (uorg, dprod, drepo, "unattributed")
        if uorg == "cross-org":
            return ("unmapped", "unmapped", "unmapped", "unattributed")
        return (uorg, "unattributed", "unattributed", "unattributed")
    hit = manifest.resolve_path(raw_key, host_home=host_home)
    if hit:
        return (hit[0], hit[1], hit[2], "turn_split")
    sub_umb = manifest.match_umbrella(raw_key, host_home=host_home)
    if sub_umb and sub_umb[0] != "cross-org":
        return (sub_umb[0], "unattributed", "unattributed", "unattributed")
    if uorg != "cross-org":
        return (uorg, "unattributed", "unattributed", "unattributed")
    return ("unmapped", "unmapped", "unmapped", "unattributed")


def _map_split_buckets(manifest, umb, raw_splits, host_home=None):
    merged = defaultdict(lambda: {tk: 0.0 for tk in _TOK_KEYS})
    for raw_key, toks in raw_splits.items():
        bkey = _bucket_key_for_split(manifest, umb, raw_key, host_home=host_home)
        for tk in _TOK_KEYS:
            merged[bkey][tk] += float(toks.get(tk) or 0.0)
    return merged


def _weights_for_buckets(bucket_map):
    weights = {k: token_weight(v) for k, v in bucket_map.items()}
    total_w = sum(weights.values())
    if total_w <= 0 and bucket_map:
        weights = {k: 1.0 / len(bucket_map) for k in bucket_map}
        total_w = 1.0
    return weights, total_w


def _breakdown_tokens(entry):
    return (
        float(entry.get("inputTokens") or 0.0)
        + float(entry.get("outputTokens") or 0.0)
        + float(entry.get("cacheCreationTokens") or 0.0)
        + float(entry.get("cacheCreation1hTokens") or 0.0)
        + float(entry.get("cacheReadTokens") or 0.0)
    )


def allocate_splits(manifest, umb, splits, session_row, splits_by_model=None, host_home=None):
    """Map raw split keys to canonical buckets and conserve exact session totalCost.

    When `splits_by_model` and `session_row["modelBreakdowns"]` are present,
    each model's exact `cost` is allocated strictly across that model's turns.
    """
    total_cost = float(session_row.get("totalCost") or 0.0)
    total_toks = float(session_row.get("totalTokens") or 0)
    breakdowns = session_row.get("modelBreakdowns") or []

    if splits_by_model and breakdowns:
        cost_by_bkey = defaultdict(float)
        toks_by_bkey = defaultdict(float)
        matched_models = set()
        allocated_cost = 0.0
        allocated_toks = 0.0

        for bd in breakdowns:
            mname = bd.get("modelName")
            if not mname or mname not in splits_by_model:
                continue
            m_buckets = _map_split_buckets(manifest, umb, splits_by_model[mname], host_home=host_home)
            if not m_buckets:
                continue
            weights, total_w = _weights_for_buckets(m_buckets)
            if total_w <= 0:
                continue
            m_cost = float(bd.get("cost") or 0.0)
            m_toks = _breakdown_tokens(bd)
            matched_models.add(mname)
            allocated_cost += m_cost
            allocated_toks += m_toks
            for bkey, w in weights.items():
                frac = w / total_w
                cost_by_bkey[bkey] += m_cost * frac
                toks_by_bkey[bkey] += m_toks * frac

        if matched_models:
            rem_cost = total_cost - allocated_cost
            rem_toks = max(0.0, total_toks - allocated_toks)
            if abs(rem_cost) > 1e-12 or rem_toks > 0:
                unmatched_raw = defaultdict(lambda: {tk: 0.0 for tk in _TOK_KEYS})
                for mname, smap in splits_by_model.items():
                    if mname in matched_models:
                        continue
                    for rk, tdict in smap.items():
                        for tk in _TOK_KEYS:
                            unmatched_raw[rk][tk] += float(tdict.get(tk) or 0.0)
                fallback_raw = unmatched_raw if unmatched_raw else splits
                fb_buckets = _map_split_buckets(manifest, umb, fallback_raw, host_home=host_home)
                fb_weights, fb_total_w = _weights_for_buckets(fb_buckets)
                if fb_total_w > 0:
                    for bkey, w in fb_weights.items():
                        frac = w / fb_total_w
                        cost_by_bkey[bkey] += rem_cost * frac
                        toks_by_bkey[bkey] += rem_toks * frac

            if cost_by_bkey:
                total_assigned_toks = sum(toks_by_bkey.values())
                denom_sess = abs(total_cost) if abs(total_cost) > 1e-12 else sum(abs(v) for v in cost_by_bkey.values()) or 1.0
                return [
                    {
                        "org": k[0],
                        "product": k[1],
                        "repo": k[2],
                        "attribution": k[3],
                        "cost": c_val,
                        "tokens": (
                            total_toks * (toks_by_bkey[k] / total_assigned_toks)
                            if total_assigned_toks > 0 else 0.0
                        ),
                        "sessions": abs(c_val) / denom_sess,
                    }
                    for k, c_val in cost_by_bkey.items()
                ]

    merged = _map_split_buckets(manifest, umb, splits, host_home=host_home)
    weights, total_w = _weights_for_buckets(merged)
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


def dedupe_sessions(devices, agent_filter="", since="", until="", device_filter="", include_undated=False):
    """Deduplicate sessions across devices by (agent, canonical_session_id).

    Filters `device_filter` before deduplication so single-device reports keep
    synced sessions present on that device, excludes undated rows when a date
    bound is active unless `include_undated=True`, keeps losing copies in
    `alt_metas`, and breaks exact cost ties deterministically by device name.
    """
    scoped = [d for d in devices if not device_filter or d["device"] == device_filter]
    has_date_bound = bool(since or until)
    deduped = {}
    dup_count = 0
    for dev in scoped:
        dev_name = dev["device"]
        dev_meta = dev["meta"]
        for row in dev["ccusage"].get("session", []):
            ag = row.get("agent", "unknown")
            if agent_filter and ag != agent_filter:
                continue
            dt_s = parse_date(row)
            if has_date_bound and not dt_s and not include_undated:
                continue
            if since and dt_s and dt_s < since:
                continue
            if until and dt_s and dt_s > until:
                continue
            csid = canonical_session_id(ag, row.get("period", ""))
            key = (ag, csid)
            new_cost = float(row.get("totalCost") or 0.0)
            if key in deduped:
                dup_count += 1
                existing = deduped[key]
                old_cost = float(existing["row"].get("totalCost") or 0.0)
                old_dev = existing["device"]
                alt_metas = list(existing.get("alt_metas") or [])
                if new_cost > old_cost or (new_cost == old_cost and dev_name < old_dev):
                    alt_metas.insert(0, (old_dev, existing["meta"]))
                    deduped[key] = {
                        "device": dev_name,
                        "row": row,
                        "meta": dev_meta,
                        "alt_metas": alt_metas,
                        "csid": csid,
                        "date": dt_s,
                    }
                else:
                    alt_metas.append((dev_name, dev_meta))
                    existing["alt_metas"] = alt_metas
            else:
                deduped[key] = {
                    "device": dev_name,
                    "row": row,
                    "meta": dev_meta,
                    "alt_metas": [],
                    "csid": csid,
                    "date": dt_s,
                }
    return deduped, dup_count
