import argparse
import json
import os
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from burnlog import cli
from burnlog.common import parse_duration_seconds
from burnlog.manifest import Manifest
from burnlog.setup import discover_repos_for_init, render_toml_manifest
from burnlog.validate import META_SCHEMA_VERSION, compute_config_hash

ROOT = os.path.dirname(os.path.dirname(__file__))
EXAMPLE_MANIFEST = os.path.join(ROOT, "projects.example.toml")


class CliTests(unittest.TestCase):
    def _run(self, *args, check=True):
        env = dict(os.environ)
        env["PYTHONPATH"] = os.path.join(ROOT, "src")
        return subprocess.run(
            [sys.executable, "-m", "burnlog", *args],
            capture_output=True,
            text=True,
            env=env,
            check=check,
        )

    def test_parse_duration_seconds(self):
        self.assertEqual(parse_duration_seconds("30m"), 1800)
        self.assertEqual(parse_duration_seconds("6h"), 21600)
        self.assertEqual(parse_duration_seconds("2d"), 172800)
        with self.assertRaises(ValueError):
            parse_duration_seconds("forever")

    def test_init_discovers_org_and_personal_repos(self):
        with tempfile.TemporaryDirectory() as td:
            os.makedirs(os.path.join(td, "Acme", "widget", ".git"))
            os.makedirs(os.path.join(td, "standalone", ".git"))
            orgs, umbrellas, repos = discover_repos_for_init(td)
            self.assertIn("acme", orgs)
            self.assertIn("personal", orgs)
            self.assertIn(("acme", "widget"), {(o, r) for o, _, r, _, _ in repos})
            self.assertIn(("personal", "standalone"), {(o, r) for o, _, r, _, _ in repos})
            text = render_toml_manifest(orgs, umbrellas, repos, [u for u, _ in umbrellas])
            self.assertIn("[orgs.acme]", text)
            self.assertIn('repo = "widget"', text)

    def test_doctor_json_reports_missing_files_and_zstd_stdlib(self):
        with tempfile.TemporaryDirectory() as td:
            proc = self._run(
                "--manifest", os.path.join(td, "missing-projects.toml"),
                "--devices", os.path.join(td, "missing-devices.toml"),
                "doctor", "--offline", "--format", "json",
            )
            payload = json.loads(proc.stdout)
            self.assertFalse(payload["manifest_exists"])
            self.assertFalse(payload["devices_exists"])
            self.assertIn("zstd_stdlib", payload)
            self.assertTrue(any("Missing manifest" in w for w in payload["warnings"]))

    def test_tools_rejects_remote_device(self):
        with tempfile.TemporaryDirectory() as td:
            devices_p = os.path.join(td, "devices.toml")
            with open(devices_p, "w") as handle:
                handle.write(
                    f'cache_dir = "{td}"\n\n'
                    '[[devices]]\nname = "laptop"\nssh_host = "laptop.example"\nlocal = false\n'
                )
            proc = self._run(
                "--manifest", EXAMPLE_MANIFEST,
                "--devices", devices_p,
                "tools", "--device", "laptop",
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("remote", proc.stderr.lower())

    def test_hours_refresh_syncs_report_cache(self):
        args = argparse.Namespace(devices="d.toml", manifest="p.toml", refresh=True, max_age="", device="d1", format="json")
        with patch("burnlog.cli.ensure_report_cache", return_value=([], {}, "/tmp", [])) as mock_rep, patch(
            "burnlog.cli.ensure_hours_cache", return_value={}
        ) as mock_hrs, patch("burnlog.cli.compute_hours", return_value={}), patch("burnlog.cli.render_hours"):
            cli._cmd_hours(args)
        mock_rep.assert_called_once_with("d.toml", "p.toml", refresh=True, max_age_secs=None, device_filter="d1")
        mock_hrs.assert_called_once_with([], "/tmp", refresh=True, max_age_secs=None, device_filter="d1")

    def test_top_and_hours_json_from_cached_fixtures(self):
        with tempfile.TemporaryDirectory() as td:
            manifest_p = os.path.join(td, "projects.toml")
            devices_p = os.path.join(td, "devices.toml")
            cache_dir = os.path.join(td, "cache")
            os.makedirs(cache_dir)
            with open(EXAMPLE_MANIFEST) as src, open(manifest_p, "w") as dst:
                dst.write(src.read())
            cfg_hash = compute_config_hash(Manifest(manifest_p).meta_collector_config())
            with open(devices_p, "w") as handle:
                handle.write(f'cache_dir = "{cache_dir}"\n\n[[devices]]\nname = "dev1"\nlocal = true\n')
            with open(os.path.join(cache_dir, "dev1-ccusage.json"), "w") as handle:
                json.dump({"session": [{"agent": "claude", "period": "s1", "totalCost": 42.5, "totalTokens": 5000, "modelsUsed": ["m1"], "metadata": {"lastActivity": "2026-10-05T00:00:00Z"}}], "totals": {}}, handle)
            with open(os.path.join(cache_dir, "dev1-meta.json"), "w") as handle:
                json.dump({
                    "schema_version": META_SCHEMA_VERSION,
                    "config_hash": cfg_hash,
                    "claude": {"s1": {"cwd": "~/Projects/acme/widget-web", "project_dir": "", "is_subagent": False}},
                    "codex": {},
                }, handle)
            with open(os.path.join(cache_dir, "dev1-hours.json"), "w") as handle:
                json.dump({"by_agent_mins": {"claude": [100, 102, 105]}, "session_active_mins": {"claude": {"s1": 6}}}, handle)

            top_rows = json.loads(self._run("--manifest", manifest_p, "--devices", devices_p, "top", "--limit", "5", "--format", "json").stdout)
            self.assertEqual(top_rows[0]["location"], "acme/widget/widget-web")

            hrs = json.loads(self._run("--manifest", manifest_p, "--devices", devices_p, "hours", "--format", "json").stdout)
            self.assertAlmostEqual(hrs["bridged_15m_hours"], 6 / 60, places=6)
            self.assertAlmostEqual(hrs["usd_per_15m_hour"], 425.0, places=4)
