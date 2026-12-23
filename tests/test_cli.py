import json
import os
import subprocess
import sys
import tempfile
import unittest

from token_cost.common import parse_duration_seconds
from token_cost.setup import discover_repos_for_init, render_toml_manifest

ROOT = os.path.dirname(os.path.dirname(__file__))
EXAMPLE_MANIFEST = os.path.join(ROOT, "projects.example.toml")


class CliTests(unittest.TestCase):
    def _run(self, *args):
        env = dict(os.environ)
        env["PYTHONPATH"] = os.path.join(ROOT, "src")
        return subprocess.run(
            [sys.executable, "-m", "token_cost", *args],
            capture_output=True,
            text=True,
            env=env,
            check=True,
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

    def test_doctor_json_reports_missing_files(self):
        with tempfile.TemporaryDirectory() as td:
            proc = self._run(
                "--manifest", os.path.join(td, "missing-projects.toml"),
                "--devices", os.path.join(td, "missing-devices.toml"),
                "doctor", "--offline", "--format", "json",
            )
            payload = json.loads(proc.stdout)
            self.assertFalse(payload["manifest_exists"])
            self.assertFalse(payload["devices_exists"])
            self.assertTrue(any("Missing manifest" in w for w in payload["warnings"]))

    def test_top_and_hours_json_from_cached_fixtures(self):
        with tempfile.TemporaryDirectory() as td:
            manifest_p = os.path.join(td, "projects.toml")
            devices_p = os.path.join(td, "devices.toml")
            cache_dir = os.path.join(td, "cache")
            os.makedirs(cache_dir)
            with open(EXAMPLE_MANIFEST) as src, open(manifest_p, "w") as dst:
                dst.write(src.read())
            with open(devices_p, "w") as handle:
                handle.write(f'cache_dir = "{cache_dir}"\n\n[[devices]]\nname = "dev1"\nlocal = true\n')
            home = os.path.expanduser("~")
            with open(os.path.join(cache_dir, "dev1-ccusage.json"), "w") as handle:
                json.dump({"session": [{"agent": "claude", "period": "s1", "totalCost": 42.5, "totalTokens": 5000, "modelsUsed": ["m1"], "metadata": {"lastActivity": "2026-10-05T00:00:00Z"}}], "totals": {}}, handle)
            with open(os.path.join(cache_dir, "dev1-meta.json"), "w") as handle:
                json.dump({"claude": {"s1": {"cwd": f"{home}/Projects/acme/widget-web", "project_dir": "", "is_subagent": False}}}, handle)
            with open(os.path.join(cache_dir, "dev1-hours.json"), "w") as handle:
                json.dump({"by_agent_mins": {"claude": [100, 102, 105]}, "session_active_mins": {"claude": {"s1": 6}}}, handle)

            top_rows = json.loads(self._run("--manifest", manifest_p, "--devices", devices_p, "top", "--limit", "5", "--format", "json").stdout)
            self.assertEqual(top_rows[0]["location"], "acme/widget/widget-web")

            hrs = json.loads(self._run("--manifest", manifest_p, "--devices", devices_p, "hours", "--format", "json").stdout)
            self.assertAlmostEqual(hrs["bridged_15m_hours"], 6 / 60, places=6)
            self.assertAlmostEqual(hrs["usd_per_15m_hour"], 425.0, places=4)
