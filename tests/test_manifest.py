import os
import unittest

from token_cost.manifest import Manifest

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
            f"{self.home}/projects/acme/widget-web".lower(),
        )
