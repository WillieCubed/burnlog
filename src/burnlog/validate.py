"""Schema validation and config hashing for cached collector payloads."""

import hashlib
import json

META_SCHEMA_VERSION = 2
_REQUIRED_SESSION_KEYS = ("agent", "period", "totalCost", "totalTokens")


def compute_config_hash(meta_cfg):
    canonical = json.dumps(meta_cfg, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(canonical).hexdigest()


def validate_ccusage_payload(data):
    if not isinstance(data, dict):
        raise ValueError("ccusage output must be a JSON object.")
    sessions = data.get("session")
    if not isinstance(sessions, list):
        raise ValueError("ccusage output is missing top-level 'session' list.")
    session_cost = 0.0
    for idx, row in enumerate(sessions):
        if not isinstance(row, dict):
            raise ValueError(f"ccusage session[{idx}] must be an object.")
        missing = [k for k in _REQUIRED_SESSION_KEYS if k not in row]
        if missing:
            raise ValueError(f"ccusage session[{idx}] is missing required key(s): {', '.join(missing)}.")
        session_cost += float(row.get("totalCost") or 0.0)
    totals = data.get("totals") or {}
    if not isinstance(totals, dict):
        raise ValueError("ccusage 'totals' field must be an object.")
    totals_cost = float(totals.get("totalCost") or 0.0)
    if totals_cost > 0.01 and session_cost == 0.0:
        raise ValueError(
            f"ccusage schema mismatch: totals.totalCost is {totals_cost:.2f} but summed session totalCost is 0.00."
        )
    return data


def validate_meta_payload(data):
    if not isinstance(data, dict):
        raise ValueError("Metadata collector output must be a JSON object.")
    for key in ("claude", "codex"):
        if key not in data or not isinstance(data[key], dict):
            raise ValueError(f"Metadata collector output is missing object key '{key}'.")
    return data


def validate_hours_payload(data):
    if not isinstance(data, dict):
        raise ValueError("Hours collector output must be a JSON object.")
    for key in ("by_agent_mins", "session_active_mins"):
        if key not in data or not isinstance(data[key], dict):
            raise ValueError(f"Hours collector output is missing object key '{key}'.")
    return data
