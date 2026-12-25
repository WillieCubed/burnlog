"""Device config loading, atomic validated cache writes, and parallel collection."""

import base64
import json
import os
import shlex
import subprocess
import sys
import tempfile
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor

from .common import default_cache_dir, fmt_age
from .manifest import Manifest
from .validate import (
    META_SCHEMA_VERSION,
    compute_config_hash,
    validate_ccusage_payload,
    validate_hours_payload,
    validate_meta_payload,
)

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


def is_meta_stale(path, expected_config_hash, refresh=False, max_age_secs=None):
    if is_stale(path, refresh=refresh, max_age_secs=max_age_secs):
        return True
    try:
        with open(path, "r", encoding="utf-8") as handle:
            data = json.load(handle)
    except (OSError, ValueError):
        return True
    if not isinstance(data, dict):
        return True
    if data.get("schema_version") != META_SCHEMA_VERSION:
        return True
    return data.get("config_hash") != expected_config_hash


def _write_validated_json_atomic(out_path, raw_bytes, validator):
    try:
        data = json.loads(raw_bytes.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as exc:
        raise ValueError(f"Collector produced invalid JSON for {out_path}: {exc}") from exc
    validator(data)

    out_dir = os.path.dirname(os.path.abspath(out_path))
    os.makedirs(out_dir, exist_ok=True)
    tmp_path = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="wb", dir=out_dir, prefix=".burnlog-tmp-", suffix=".json", delete=False
        ) as tf:
            tmp_path = tf.name
            tf.write(raw_bytes)
            tf.flush()
            os.fsync(tf.fileno())
        os.replace(tmp_path, out_path)
        tmp_path = None
    finally:
        if tmp_path and os.path.exists(tmp_path):
            try:
                os.unlink(tmp_path)
            except OSError:
                pass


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
    if device.get("local"):
        proc = subprocess.run(cc_cmd, stdout=subprocess.PIPE, check=True)
    else:
        remote_cmd = " ".join(shlex.quote(part) for part in cc_cmd)
        proc = subprocess.run(
            ["ssh", "-n", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", device["ssh_host"], remote_cmd],
            stdout=subprocess.PIPE,
            check=True,
        )
    _write_validated_json_atomic(out_path, proc.stdout, validate_ccusage_payload)


def _run_meta(device, out_path, meta_cfg_json):
    name = device["name"]
    script_path = os.path.join(REMOTE_DIR, "collect_meta.py")
    b64_cfg = base64.urlsafe_b64encode(meta_cfg_json.encode("utf-8")).decode("ascii")
    print(f"[burnlog] Collecting metadata from {name}...", file=sys.stderr, flush=True)
    if device.get("local"):
        proc = subprocess.run(
            [sys.executable, script_path, "--config-b64", b64_cfg],
            stdout=subprocess.PIPE,
            check=True,
        )
    else:
        remote_cmd = f"python3 - --config-b64 {shlex.quote(b64_cfg)}"
        with open(script_path, "rb") as src_f:
            proc = subprocess.run(
                ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", device["ssh_host"], remote_cmd],
                stdin=src_f,
                stdout=subprocess.PIPE,
                check=True,
            )
    _write_validated_json_atomic(out_path, proc.stdout, validate_meta_payload)


def _run_hours(device, out_path):
    name = device["name"]
    script_path = os.path.join(REMOTE_DIR, "collect_hours.py")
    print(f"[burnlog] Collecting active hours from {name}...", file=sys.stderr, flush=True)
    if device.get("local"):
        proc = subprocess.run([sys.executable, script_path], stdout=subprocess.PIPE, check=True)
    else:
        with open(script_path, "rb") as src_f:
            proc = subprocess.run(
                ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", device["ssh_host"], "python3 -"],
                stdin=src_f,
                stdout=subprocess.PIPE,
                check=True,
            )
    _write_validated_json_atomic(out_path, proc.stdout, validate_hours_payload)


def ensure_report_cache(devices_path, manifest_path, refresh=False, max_age_secs=None, device_filter=""):
    cache_dir, devices = load_devices_config(devices_path)
    if device_filter:
        devices = [d for d in devices if d.get("name") == device_filter]
        if not devices:
            raise SystemExit(f"Device '{device_filter}' is not configured in {devices_path}.")
    os.makedirs(cache_dir, exist_ok=True)
    manifest = Manifest(manifest_path)
    meta_cfg = manifest.meta_collector_config()
    meta_cfg_json = json.dumps(meta_cfg, sort_keys=True, separators=(",", ":"))
    expected_hash = compute_config_hash(meta_cfg)

    sources = []
    tasks = []
    for device in devices:
        name = device["name"]
        cc_out = os.path.join(cache_dir, f"{name}-ccusage.json")
        meta_out = os.path.join(cache_dir, f"{name}-meta.json")
        if is_stale(cc_out, refresh=refresh, max_age_secs=max_age_secs):
            tasks.append((_run_ccusage, (device, cc_out)))
        if is_meta_stale(meta_out, expected_hash, refresh=refresh, max_age_secs=max_age_secs):
            tasks.append((_run_meta, (device, meta_out, meta_cfg_json)))
        sources.append((name, cc_out, meta_out))

    if len(tasks) == 1:
        fn, args = tasks[0]
        fn(*args)
    elif tasks:
        max_workers = min(len(tasks), max(2, len(devices) * 2))
        with ThreadPoolExecutor(max_workers=max_workers) as pool:
            futures = [pool.submit(fn, *args) for fn, args in tasks]
            for fut in futures:
                fut.result()

    ages = {
        name: {"ccusage": fmt_age(cc_out), "meta": fmt_age(meta_out)}
        for name, cc_out, meta_out in sources
    }
    return sources, ages, cache_dir, devices


def ensure_hours_cache(devices, cache_dir, refresh=False, max_age_secs=None, device_filter=""):
    if device_filter:
        devices = [d for d in devices if d.get("name") == device_filter]
        if not devices:
            raise SystemExit(f"Device '{device_filter}' is not configured.")
    os.makedirs(cache_dir, exist_ok=True)
    tasks = []
    paths = []
    for device in devices:
        name = device["name"]
        out_path = os.path.join(cache_dir, f"{name}-hours.json")
        if is_stale(out_path, refresh=refresh, max_age_secs=max_age_secs):
            tasks.append((device, out_path))
        paths.append((name, out_path))

    if len(tasks) == 1:
        _run_hours(*tasks[0])
    elif tasks:
        with ThreadPoolExecutor(max_workers=len(tasks)) as pool:
            futures = [pool.submit(_run_hours, dev, out_p) for dev, out_p in tasks]
            for fut in futures:
                fut.result()

    hours_by_dev = {}
    for name, out_path in paths:
        with open(out_path) as handle:
            hours_by_dev[name] = json.load(handle)
    return hours_by_dev
