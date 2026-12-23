import json
import os
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(__file__))
sys.path.insert(0, ROOT)

import analyze_tools as at
import cli
import collect_hours as ch
import collect_meta as cm
import token_cost as tc


EXAMPLE_MANIFEST = os.path.join(ROOT, "projects.example.toml")


class ManifestTests(unittest.TestCase):
    def setUp(self):
        self.manifest = tc.Manifest(EXAMPLE_MANIFEST)
        self.home = os.path.expanduser("~")

    def test_remote_precedence_and_case_folding(self):
        self.manifest.add_discovered_remotes({
            f"{self.home}/Projects/acme/custom-checkout": "git@github.com:ACME/widget-web.git",
        })
        hit = self.manifest.resolve_path(f"{self.home}/projects/acme/custom-checkout/src/app.ts")
        self.assertEqual(hit, ("acme", "widget", "widget-web"))

    def test_worktree_stripping_for_codex_and_antigravity(self):
        c_hit = self.manifest.resolve_path(f"{self.home}/.codex/worktrees/ab12/widget-mobile")
        a_hit = self.manifest.resolve_path(f"{self.home}/.gemini/antigravity/worktrees/widget-web/branch-x")
        self.assertEqual(c_hit, ("acme", "widget", "widget-mobile"))
        self.assertEqual(a_hit, ("acme", "widget", "widget-web"))

    def test_umbrella_returns_none_from_resolve_path(self):
        umb = f"{self.home}/Projects/acme"
        self.assertIsNotNone(self.manifest.match_umbrella(umb))
        self.assertIsNone(self.manifest.resolve_path(umb))

    def test_path_rule_matches_scratch_workspace(self):
        hit = self.manifest.resolve_path(f"{self.home}/Library/Application Support/Claude/scratch-workspaces/abc")
        self.assertEqual(hit, ("personal", "misc", "claude-desktop-scratch"))

    def test_claude_dir_decoding(self):
        enc = "-" + f"{self.home}/Projects/acme/widget-web".strip("/").replace("/", "-")
        self.assertEqual(
            self.manifest.decode_claude_project_dir(enc).lower(),
            f"{self.home}/projects/acme/widget-web".lower(),
        )


class AttributionAndReconciliationTests(unittest.TestCase):
    def setUp(self):
        self.manifest = tc.Manifest(EXAMPLE_MANIFEST)
        self.home = os.path.expanduser("~")

    def test_codex_canonical_id_and_parent_inheritance(self):
        raw_period = "rollout-2026-10-01T12-00-00-01234567-89ab-cdef-0123-456789abcdef"
        self.assertEqual(
            tc.canonical_session_id("codex", raw_period),
            "01234567-89ab-cdef-0123-456789abcdef",
        )
        meta_codex = {
            "parent-1": {"cwd": f"{self.home}/Projects/acme/widget-web", "parent_id": None},
            "child-1": {"cwd": f"{self.home}/Projects/acme", "parent_id": "parent-1"},
        }
        tgt, attr, _, _ = tc.resolve_codex_entry(self.manifest, meta_codex, "child-1")
        self.assertEqual(tgt, ("acme", "widget", "widget-web"))
        self.assertEqual(attr, "exact")

    def test_antigravity_single_product_multi_repo_rollup(self):
        meta_ag = {
            "conv-1": {
                "workspace_uris": [
                    f"file://{self.home}/Projects/acme/widget-web",
                    f"file://{self.home}/Projects/acme/widget-mobile",
                ],
                "parent_id": None,
            }
        }
        tgt, attr, _, _ = tc.resolve_antigravity_entry(self.manifest, meta_ag, "conv-1")
        self.assertEqual(tgt, ("acme", "widget", "multi-repo"))
        self.assertEqual(attr, "exact")

    def test_allocate_splits_conserves_exact_session_cost(self):
        splits = {
            f"{self.home}/Projects/acme/widget-web": {"input": 100, "output": 20, "reasoning": 0, "cache_write": 0, "cache_read": 0},
            f"{self.home}/Projects/acme/widget-mobile": {"input": 100, "output": 0, "reasoning": 0, "cache_write": 0, "cache_read": 0},
            "__UNATTRIBUTED__": {"input": 50, "output": 0, "reasoning": 0, "cache_write": 0, "cache_read": 0},
        }
        parts = tc.allocate_splits(self.manifest, ("acme", None, None), splits, {"totalCost": 100.0, "totalTokens": 350})
        self.assertAlmostEqual(sum(p["cost"] for p in parts), 100.0, places=9)
        by_repo = {p["repo"]: p for p in parts}
        self.assertEqual(by_repo["unattributed"]["org"], "acme")
        self.assertGreater(by_repo["widget-web"]["cost"], by_repo["widget-mobile"]["cost"])

    def test_cli_dedupes_across_devices_and_reconciles(self):
        with tempfile.TemporaryDirectory() as td:
            cc_a = os.path.join(td, "a-cc.json")
            meta_a = os.path.join(td, "a-meta.json")
            cc_b = os.path.join(td, "b-cc.json")
            meta_b = os.path.join(td, "b-meta.json")
            with open(cc_a, "w") as f:
                json.dump({
                    "session": [
                        {"agent": "claude", "period": "s1", "totalCost": 10.0, "totalTokens": 1000, "metadata": {"lastActivity": "2026-10-01T00:00:00Z"}},
                        {"agent": "claude", "period": "s-dup", "totalCost": 5.0, "totalTokens": 500, "metadata": {"lastActivity": "2026-10-02T00:00:00Z"}},
                    ],
                    "totals": {},
                }, f)
            with open(meta_a, "w") as f:
                json.dump({
                    "claude": {
                        "s1": {"cwd": f"{self.home}/Projects/acme/widget-web", "project_dir": "", "is_subagent": False},
                        "s-dup": {"cwd": f"{self.home}/Projects/personal/notes-app", "project_dir": "", "is_subagent": False},
                    }
                }, f)
            with open(cc_b, "w") as f:
                json.dump({
                    "session": [
                        {"agent": "claude", "period": "s-dup", "totalCost": 8.0, "totalTokens": 800, "metadata": {"lastActivity": "2026-10-03T00:00:00Z"}},
                    ],
                    "totals": {},
                }, f)
            with open(meta_b, "w") as f:
                json.dump({
                    "claude": {
                        "s-dup": {"cwd": f"{self.home}/Projects/personal/notes-app", "project_dir": "", "is_subagent": False},
                    }
                }, f)

            r = subprocess.run(
                [
                    sys.executable,
                    os.path.join(ROOT, "token_cost.py"),
                    "--manifest", EXAMPLE_MANIFEST,
                    "--source", f"devA:{cc_a}:{meta_a}",
                    "--source", f"devB:{cc_b}:{meta_b}",
                    "--format", "json",
                ],
                capture_output=True,
                text=True,
                check=True,
            )
            payload = json.loads(r.stdout)
            self.assertEqual(payload["deduped_sessions_dropped"], 1)
            self.assertAlmostEqual(payload["orgs"]["acme"]["total"], 10.0)
            self.assertAlmostEqual(payload["orgs"]["personal"]["total"], 8.0)
            for rec in payload["reconciliation"].values():
                self.assertAlmostEqual(rec["delta"], 0.0, places=6)


class CollectorAndToolsTests(unittest.TestCase):
    def setUp(self):
        self.home = os.path.expanduser("~")

    def test_claude_umbrella_merges_streaming_message_id(self):
        cfg = cm.build_config({"umbrella_paths": [f"{self.home}/Projects/acme"], "org_dirs": [f"{self.home}/Projects/acme"]})
        lines = [
            {"type": "assistant", "cwd": f"{self.home}/Projects/acme", "timestamp": "2026-10-01T00:00:00Z", "message": {"id": "msg_1", "content": [{"type": "thinking", "thinking": "x"}], "usage": {"input_tokens": 10, "output_tokens": 50, "cache_read_input_tokens": 1000}}},
            {"type": "assistant", "cwd": f"{self.home}/Projects/acme", "timestamp": "2026-10-01T00:00:01Z", "message": {"id": "msg_1", "content": [{"type": "tool_use", "id": "tu_1", "name": "Read", "input": {"file_path": f"{self.home}/Projects/acme/widget-web/a.ts"}}], "usage": {"input_tokens": 10, "output_tokens": 50, "cache_read_input_tokens": 1000}}},
        ]
        with tempfile.NamedTemporaryFile("w", suffix=".jsonl", delete=False) as tf:
            for obj in lines:
                tf.write(json.dumps(obj) + "\n")
            fp = tf.name
        try:
            splits = cm.scan_claude_umbrella(fp, f"{self.home}/Projects/acme", cfg)
            self.assertIn(f"{self.home}/Projects/acme/widget-web", splits)
            self.assertNotIn("__UNATTRIBUTED__", splits)
            self.assertEqual(splits[f"{self.home}/Projects/acme/widget-web"]["cache_read"], 1000)

            turns, _ = at.scan_claude_session([fp])
            self.assertEqual(len(turns), 1)
            self.assertEqual(len(turns[0]["tools"]), 1)
            self.assertEqual(turns[0]["tools"][0]["cat"], "file_read_search")
        finally:
            os.unlink(fp)

    def test_codex_umbrella_delta_and_compaction_dedup(self):
        cfg = cm.build_config({"umbrella_paths": [f"{self.home}/Projects/acme"], "org_dirs": [f"{self.home}/Projects/acme"]})
        lines = [
            {"type": "turn_context", "payload": {"cwd": f"{self.home}/Projects/acme/widget-mobile"}},
            {"type": "event_msg", "payload": {"type": "token_count", "info": {"total_token_usage": {"input_tokens": 200, "cached_input_tokens": 100, "output_tokens": 20}}}},
            {"type": "event_msg", "payload": {"type": "token_count", "info": {"total_token_usage": {"input_tokens": 500, "cached_input_tokens": 300, "output_tokens": 50}}}},
            {"type": "token_usage_record", "payload": {"response_id": "r1", "usage": {"input_tokens": 40, "cached_input_tokens": 10, "output_tokens": 5}}},
            {"type": "token_usage_record", "payload": {"response_id": "r1", "usage": {"input_tokens": 40, "cached_input_tokens": 10, "output_tokens": 5}}},
        ]
        with tempfile.NamedTemporaryFile("w", suffix=".jsonl", delete=False) as tf:
            for obj in lines:
                tf.write(json.dumps(obj) + "\n")
            fp = tf.name
        try:
            splits = cm.scan_codex_umbrella(fp, f"{self.home}/Projects/acme", None, cfg)
            b = splits[f"{self.home}/Projects/acme/widget-mobile"]
            # (200-100) + (300-200) + (40-10) = 230 uncached input; 300 + 10 = 310 cached; 50 + 5 = 55 output
            self.assertEqual(b["input"], 230)
            self.assertEqual(b["cache_read"], 310)
            self.assertEqual(b["output"], 55)
        finally:
            os.unlink(fp)

    def test_bash_classification_and_gap_bridging(self):
        self.assertEqual(at.classify_bash("gh run watch 12345"), "ci_polling")
        self.assertEqual(at.classify_bash("gh pr checks 42"), "ci_polling")
        self.assertEqual(at.classify_bash("gh run view 12345 --log-failed"), "ci_log_reading")
        self.assertEqual(at.classify_bash("tail -n 200 build.log"), "ci_log_reading")
        self.assertEqual(at.classify_bash("cargo test --workspace"), "build_and_test")
        self.assertEqual(at.classify_bash("sleep 30"), "sleep_wait")
        self.assertEqual(at.classify_bash("git status -s"), "git_and_pr")
        self.assertEqual(at.classify_codex_tool("exec", "tools.view_image({path: 'a.png'})")[0], "images_and_screenshots")

        self.assertEqual(ch.bridged_minutes({10, 12, 20, 100}, max_gap=15), 12)
        self.assertEqual(at.active_seconds_merged([0.0, 10.0, 10.0, 1200.0, 1205.0], max_gap=900), 15.0)


class CliUxTests(unittest.TestCase):
    def test_parse_duration_seconds(self):
        self.assertEqual(cli.parse_duration_seconds("30m"), 1800)
        self.assertEqual(cli.parse_duration_seconds("6h"), 21600)
        self.assertEqual(cli.parse_duration_seconds("2d"), 172800)
        with self.assertRaises(ValueError):
            cli.parse_duration_seconds("forever")

    def test_init_discovers_org_and_personal_repos(self):
        with tempfile.TemporaryDirectory() as td:
            org_repo = os.path.join(td, "Acme", "widget")
            os.makedirs(os.path.join(org_repo, ".git"))
            solo_repo = os.path.join(td, "standalone")
            os.makedirs(os.path.join(solo_repo, ".git"))
            orgs, umbrellas, repos = cli.discover_repos_for_init(td)
            self.assertIn("acme", orgs)
            self.assertIn("personal", orgs)
            names = {(o, r) for o, _, r, _, _ in repos}
            self.assertIn(("acme", "widget"), names)
            self.assertIn(("personal", "standalone"), names)
            text = cli.render_toml_manifest(orgs, umbrellas, repos, [u for u, _ in umbrellas])
            self.assertIn("[orgs.acme]", text)
            self.assertIn('repo = "widget"', text)

    def test_doctor_json_reports_missing_files_cleanly(self):
        with tempfile.TemporaryDirectory() as td:
            r = subprocess.run(
                [
                    sys.executable,
                    os.path.join(ROOT, "cli.py"),
                    "--manifest", os.path.join(td, "missing-projects.toml"),
                    "--devices", os.path.join(td, "missing-devices.toml"),
                    "doctor",
                    "--offline",
                    "--format", "json",
                ],
                capture_output=True,
                text=True,
                check=True,
            )
            payload = json.loads(r.stdout)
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
            with open(devices_p, "w") as f:
                f.write(f'cache_dir = "{cache_dir}"\n\n[[devices]]\nname = "dev1"\nlocal = true\n')
            home = os.path.expanduser("~")
            with open(os.path.join(cache_dir, "dev1-ccusage.json"), "w") as f:
                json.dump({"session": [{"agent": "claude", "period": "s1", "totalCost": 42.5, "totalTokens": 5000, "modelsUsed": ["m1"], "metadata": {"lastActivity": "2026-10-05T00:00:00Z"}}], "totals": {}}, f)
            with open(os.path.join(cache_dir, "dev1-meta.json"), "w") as f:
                json.dump({"claude": {"s1": {"cwd": f"{home}/Projects/acme/widget-web", "project_dir": "", "is_subagent": False}}}, f)
            with open(os.path.join(cache_dir, "dev1-hours.json"), "w") as f:
                json.dump({"by_agent_mins": {"claude": [100, 102, 105]}, "session_active_mins": {"claude": {"s1": 6}}}, f)

            r_top = subprocess.run(
                [sys.executable, os.path.join(ROOT, "cli.py"), "--manifest", manifest_p, "--devices", devices_p, "top", "--limit", "5", "--format", "json"],
                capture_output=True, text=True, check=True,
            )
            top_rows = json.loads(r_top.stdout)
            self.assertEqual(len(top_rows), 1)
            self.assertEqual(top_rows[0]["location"], "acme/widget/widget-web")

            r_hrs = subprocess.run(
                [sys.executable, os.path.join(ROOT, "cli.py"), "--manifest", manifest_p, "--devices", devices_p, "hours", "--format", "json"],
                capture_output=True, text=True, check=True,
            )
            hrs = json.loads(r_hrs.stdout)
            self.assertAlmostEqual(hrs["bridged_15m_hours"], 6 / 60, places=6)
            self.assertAlmostEqual(hrs["usd_per_15m_hour"], 425.0, places=4)


if __name__ == "__main__":
    unittest.main()
