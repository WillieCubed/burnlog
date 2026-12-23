"""Device config loading, cache staleness checks, and local/SSH collection."""

import base64
import json
import os
import shlex
import subprocess
import sys
import time
import tomllib

from .common import default_cache_dir, fmt_age
from .manifest import Manifest

REMOTE_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "remote")
DEFAULT_CCUSAGE_CMD = ["npx", "-y", "ccusage@latest", "session", "--json", "--by-agent"]


def load_devices_config(devices_path):
    with open(devices_path, "rb") as handle:
        cfg = tomllib.load(handle)
    cache_dir = (
        os.environ.get("BURNLOG_CACHE")
        or os.environ.get("TOKEN_COST_CACHE")
        or cfg.get("cache_dir")
        or default_cache_dir()
    )
    return os.path.expanduser(cache_dir), cfg.get("devices") or []


def is_stale(path, refresh=False, max_age_secs=None):
    if refresh or not os.path.exists(path) or os.path.getsize(path) == 0:
        return True
    if max_age_secs is not None:
        return (time.time() - os.path.getmtime(path)) > max_age_secs
    return False


def load_device_bundle(cc_path, meta_path, device_label):
    with open(cc_path) as handle:
        ccusage = json.load(handle)
    with open(meta_path) as handle:
        meta = json.load(handle)
    return {
        "device": device_label or meta.get("device") or os.path.basename(cc_path),
        "ccusage": ccusage,
        "meta": meta,
    }


def _run_ccusage(device, out_path):
    name = device["name"]
    cc_cmd = device.get("ccusage_cmd") or DEFAULT_CCUSAGE_CMD
    print(f"[burnlog] Collecting ccusage from {name}...", file=sys.stderr, flush=True)
    with open(out_path, "wb") as out_f:
        if device.get("local"):
            subprocess.run(cc_cmd, stdout=out_f, check=True)
        else:
            remote_cmd = " ".join(shlex.quote(part) for part in cc_cmd)
            subprocess.run(
                ["ssh", "-n", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", device["ssh_host"], remote_cmd],
                stdout=out_f,
                check=True,
            )


def _run_meta(device, out_path, meta_cfg_json):
    name = device["name"]
    script_path = os.path.join(REMOTE_DIR, "collect_meta.py")
    print(f"[burnlog] Collecting metadata from {name}...", file=sys.stderr, flush=True)
    with open(out_path, "wb") as out_f:
        if device.get("local"):
            env = dict(os.environ)
            env["BURNLOG_META_CONFIG_JSON"] = meta_cfg_json
            subprocess.run([sys.executable, script_path], stdout=out_f, env=env, check=True)
        else:
            b64_cfg = base64.b64encode(meta_cfg_json.encode("utf-8")).decode("ascii")
            remote_cmd = f"BURNLOG_META_CONFIG_JSON=\"$(printf '%s' '{b64_cfg}' | base64 -d)\" python3 -"
            with open(script_path, "rb") as src_f:
                subprocess.run(
                    ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", device["ssh_host"], remote_cmd],
                    stdin=src_f,
                    stdout=out_f,
                    check=True,
                )


def _run_hours(device, out_path):
    name = device["name"]
    script_path = os.path.join(REMOTE_DIR, "collect_hours.py")
    print(f"[burnlog] Collecting active hours from {name}...", file=sys.stderr, flush=True)
    with open(out_path, "wb") as out_f:
        if device.get("local"):
            subprocess.run([sys.executable, script_path], stdout=out_f, check=True)
        else:
            with open(script_path, "rb") as src_f:
                subprocess.run(
                    ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", device["ssh_host"], "python3 -"],
                    stdin=src_f,
                    stdout=out_f,
                    check=True,
                )


def ensure_report_cache(devices_path, manifest_path, refresh=False, max_age_secs=None):
    cache_dir, devices = load_devices_config(devices_path)
    os.makedirs(cache_dir, exist_ok=True)
    manifest = Manifest(manifest_path)
    meta_cfg_json = json.dumps(manifest.meta_collector_config())

    sources = []
    ages = {}
    for device in devices:
        name = device["name"]
        cc_out = os.path.join(cache_dir, f"{name}-ccusage.json")
        meta_out = os.path.join(cache_dir, f"{name}-meta.json")
        if is_stale(cc_out, refresh=refresh, max_age_secs=max_age_secs):
            _run_ccusage(device, cc_out)
        if is_stale(meta_out, refresh=refresh, max_age_secs=max_age_secs):
            _run_meta(device, meta_out, meta_cfg_json)
        sources.append((name, cc_out, meta_out))
        ages[name] = {"ccusage": fmt_age(cc_out), "meta": fmt_age(meta_out)}
    return sources, ages, cache_dir, devices


def ensure_hours_cache(devices, cache_dir, refresh=False, max_age_secs=None):
    hours_by_dev = {}
    for device in devices:
        name = device["name"]
        out_path = os.path.join(cache_dir, f"{name}-hours.json")
        if is_stale(out_path, refresh=refresh, max_age_secs=max_age_secs):
            _run_hours(device, out_path)
        with open(out_path) as handle:
            hours_by_dev[name] = json.load(handle)
    return hours_by_dev
