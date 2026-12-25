import os
import tempfile
import unittest

from burnlog.manifest import Manifest

ROOT = os.path.dirname(os.path.dirname(__file__))
EXAMPLE_MANIFEST = os.path.join(ROOT, "projects.example.toml")


class ManifestTests(unittest.TestCase):
    def setUp(self):
        self.manifest = Manifest(EXAMPLE_MANIFEST)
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
            "~/projects/acme/widget-web",
        )

    def test_cross_host_tilde_config_and_foreign_home(self):
        cfg = self.manifest.meta_collector_config()
        self.assertTrue(all(p == "~" or p.startswith("~/") for p in cfg["umbrella_paths"]))
        self.assertNotIn(self.home, str(cfg))
        hit = self.manifest.resolve_path("/home/alice/Projects/acme/widget-web/src/main.py", host_home="/home/alice")
        self.assertEqual(hit, ("acme", "widget", "widget-web"))
        enc_foreign = "-home-alice-Projects-acme-widget-web"
        self.assertEqual(
            self.manifest.decode_claude_project_dir(enc_foreign, host_home="/home/alice").lower(),
            "~/projects/acme/widget-web",
        )

    def test_ambiguous_repo_names_computed_from_manifest(self):
        with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as tf:
            tf.write(
                '[orgs.a]\nlabel = "A"\n[orgs.b]\nlabel = "B"\n'
                '[[repos]]\norg = "a"\nproduct = "p1"\nrepo = "website"\npaths = ["~/Projects/a/website"]\n'
                '[[repos]]\norg = "b"\nproduct = "p2"\nrepo = "website"\npaths = ["~/Projects/b/website"]\n'
                '[[repos]]\norg = "a"\nproduct = "p1"\nrepo = "unique-app"\npaths = ["~/Projects/a/unique-app"]\n'
            )
            fp = tf.name
        try:
            m = Manifest(fp)
            self.assertEqual(m.meta_collector_config()["ambiguous_repo_names"], ["website"])
        finally:
            os.unlink(fp)
