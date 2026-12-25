import base64
import json
import os
import tempfile
import unittest
from unittest.mock import patch

from burnlog.cache import (
    _write_validated_json_atomic,
    ensure_report_cache,
    is_meta_stale,
)
from burnlog.validate import (
    META_SCHEMA_VERSION,
    compute_config_hash,
    validate_ccusage_payload,
    validate_hours_payload,
    validate_meta_payload,
)

ROOT = os.path.dirname(os.path.dirname(__file__))
EXAMPLE_MANIFEST = os.path.join(ROOT, "projects.example.toml")


class ValidationAndCacheTests(unittest.TestCase):
    def test_validate_ccusage_rejects_bad_schema_and_zero_sum(self):
        with self.assertRaises(ValueError):
            validate_ccusage_payload({"rows": []})
        with self.assertRaises(ValueError):
            validate_ccusage_payload({"session": [{"agent": "claude"}]})
        with self.assertRaises(ValueError):
            validate_ccusage_payload({
                "session": [{"agent": "claude", "period": "s1", "totalCost": 0.0, "totalTokens": 10}],
                "totals": {"totalCost": 120.5},
            })
        ok = validate_ccusage_payload({
            "session": [{"agent": "claude", "period": "s1", "totalCost": 12.5, "totalTokens": 100}],
            "totals": {"totalCost": 12.5},
        })
        self.assertEqual(len(ok["session"]), 1)

    def test_validate_meta_and_hours_payloads(self):
        with self.assertRaises(ValueError):
            validate_meta_payload({"claude": {}})
        validate_meta_payload({"claude": {}, "codex": {}})
        with self.assertRaises(ValueError):
            validate_hours_payload({"by_agent_mins": {}})
        validate_hours_payload({"by_agent_mins": {}, "session_active_mins": {}})

    def test_atomic_write_preserves_existing_file_on_failure(self):
        with tempfile.TemporaryDirectory() as td:
            target = os.path.join(td, "dev-ccusage.json")
            original = b'{"session":[],"totals":{}}'
            with open(target, "wb") as handle:
                handle.write(original)

            with self.assertRaises(ValueError):
                _write_validated_json_atomic(target, b"{not json", validate_ccusage_payload)
            with open(target, "rb") as handle:
                self.assertEqual(handle.read(), original)

            with self.assertRaises(ValueError):
                _write_validated_json_atomic(
                    target,
                    b'{"session":[],"totals":{"totalCost":50.0}}',
                    validate_ccusage_payload,
                )
            with open(target, "rb") as handle:
                self.assertEqual(handle.read(), original)
            leftovers = [f for f in os.listdir(td) if f.startswith(".burnlog-tmp-")]
            self.assertEqual(leftovers, [])

    def test_config_hash_invalidates_meta_only_and_collects_parallel(self):
        with tempfile.TemporaryDirectory() as td:
            cache_dir = os.path.join(td, "cache")
            os.makedirs(cache_dir)
            manifest_p = os.path.join(td, "projects.toml")
            devices_p = os.path.join(td, "devices.toml")
            with open(EXAMPLE_MANIFEST) as src, open(manifest_p, "w") as dst:
                dst.write(src.read())
            with open(devices_p, "w") as handle:
                handle.write(
                    f'cache_dir = "{cache_dir}"\n\n'
                    '[[devices]]\nname = "d1"\nlocal = true\n\n'
                    '[[devices]]\nname = "d2"\nlocal = true\n'
                )

            cc_calls = []
            meta_calls = []

            def fake_cc(device, out_path):
                cc_calls.append(device["name"])
                raw = json.dumps({"session": [], "totals": {}}).encode("utf-8")
                _write_validated_json_atomic(out_path, raw, validate_ccusage_payload)

            def fake_meta(device, out_path, meta_cfg_json):
                meta_calls.append(device["name"])
                cfg = json.loads(meta_cfg_json)
                raw = json.dumps({
                    "schema_version": META_SCHEMA_VERSION,
                    "config_hash": compute_config_hash(cfg),
                    "claude": {},
                    "codex": {},
                }).encode("utf-8")
                _write_validated_json_atomic(out_path, raw, validate_meta_payload)

            with patch("burnlog.cache._run_ccusage", side_effect=fake_cc), patch(
                "burnlog.cache._run_meta", side_effect=fake_meta
            ):
                ensure_report_cache(devices_p, manifest_p, refresh=False)
                self.assertEqual(sorted(cc_calls), ["d1", "d2"])
                self.assertEqual(sorted(meta_calls), ["d1", "d2"])

                # Warm cache skips both collectors.
                cc_calls.clear()
                meta_calls.clear()
                ensure_report_cache(devices_p, manifest_p, refresh=False)
                self.assertEqual(cc_calls, [])
                self.assertEqual(meta_calls, [])

                # Changing projects.toml invalidates meta only, leaving ccusage cached.
                with open(manifest_p, "a") as handle:
                    handle.write(
                        '\n[[repos]]\norg = "acme"\nproduct = "new"\nrepo = "dup-name"\n'
                        'paths = ["~/Projects/acme/dup-name"]\n'
                        '\n[[repos]]\norg = "personal"\nproduct = "new"\nrepo = "dup-name"\n'
                        'paths = ["~/Projects/personal/dup-name"]\n'
                    )
                ensure_report_cache(devices_p, manifest_p, refresh=False)
                self.assertEqual(cc_calls, [])
                self.assertEqual(sorted(meta_calls), ["d1", "d2"])

            meta_path = os.path.join(cache_dir, "d1-meta.json")
            self.assertTrue(is_meta_stale(meta_path, "different-hash"))

    def test_device_filter_scopes_cache_refresh(self):
        with tempfile.TemporaryDirectory() as td:
            cache_dir = os.path.join(td, "cache")
            os.makedirs(cache_dir)
            manifest_p = os.path.join(td, "projects.toml")
            devices_p = os.path.join(td, "devices.toml")
            with open(EXAMPLE_MANIFEST) as src, open(manifest_p, "w") as dst:
                dst.write(src.read())
            with open(devices_p, "w") as handle:
                handle.write(
                    f'cache_dir = "{cache_dir}"\n\n'
                    '[[devices]]\nname = "d1"\nlocal = true\n\n'
                    '[[devices]]\nname = "d2"\nssh_host = "offline.example"\nlocal = false\n'
                )
            seen = []

            def fake_cc(device, out_path):
                seen.append(("cc", device["name"]))
                _write_validated_json_atomic(out_path, b'{"session":[],"totals":{}}', validate_ccusage_payload)

            def fake_meta(device, out_path, meta_cfg_json):
                seen.append(("meta", device["name"]))
                raw = json.dumps({
                    "schema_version": META_SCHEMA_VERSION,
                    "config_hash": compute_config_hash(json.loads(meta_cfg_json)),
                    "claude": {},
                    "codex": {},
                }).encode("utf-8")
                _write_validated_json_atomic(out_path, raw, validate_meta_payload)

            with patch("burnlog.cache._run_ccusage", side_effect=fake_cc), patch(
                "burnlog.cache._run_meta", side_effect=fake_meta
            ):
                ensure_report_cache(devices_p, manifest_p, refresh=True, device_filter="d1")
                self.assertEqual(sorted(seen), [("cc", "d1"), ("meta", "d1")])
                with self.assertRaises(SystemExit):
                    ensure_report_cache(devices_p, manifest_p, refresh=False, device_filter="missing")

    def test_config_b64_urlsafe_roundtrip(self):
        payload = {"umbrella_paths": ["~/Projects/a+b/c=d"], "ambiguous_repo_names": ["website"]}
        raw = json.dumps(payload, sort_keys=True, separators=(",", ":"))
        enc = base64.urlsafe_b64encode(raw.encode("utf-8")).decode("ascii")
        dec = json.loads(base64.urlsafe_b64decode(enc.encode("ascii")).decode("utf-8"))
        self.assertEqual(dec, payload)
