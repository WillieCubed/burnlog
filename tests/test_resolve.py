import io
import json
import os
import unittest
from contextlib import redirect_stdout

from burnlog.common import canonical_session_id
from burnlog.manifest import Manifest
from burnlog.report import aggregate, render_json
from burnlog.resolve import (
    allocate_splits,
    dedupe_sessions,
    resolve_antigravity_entry,
    resolve_codex_entry,
)

ROOT = os.path.dirname(os.path.dirname(__file__))
EXAMPLE_MANIFEST = os.path.join(ROOT, "projects.example.toml")


class ResolveAndReportTests(unittest.TestCase):
    def setUp(self):
        self.manifest = Manifest(EXAMPLE_MANIFEST)
        self.home = os.path.expanduser("~")

    def test_codex_canonical_id_and_parent_inheritance(self):
        raw_period = "rollout-2026-10-01T12-00-00-01234567-89ab-cdef-0123-456789abcdef"
        self.assertEqual(
            canonical_session_id("codex", raw_period),
            "01234567-89ab-cdef-0123-456789abcdef",
        )
        meta_codex = {
            "parent-1": {"cwd": f"{self.home}/Projects/acme/widget-web", "parent_id": None},
            "child-1": {"cwd": f"{self.home}/Projects/acme", "parent_id": "parent-1"},
        }
        tgt, attr, _, _ = resolve_codex_entry(self.manifest, meta_codex, "child-1")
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
        tgt, attr, _, _ = resolve_antigravity_entry(self.manifest, meta_ag, "conv-1")
        self.assertEqual(tgt, ("acme", "widget", "multi-repo"))
        self.assertEqual(attr, "exact")

    def test_allocate_splits_conserves_exact_session_cost(self):
        splits = {
            f"{self.home}/Projects/acme/widget-web": {"input": 100, "output": 20, "reasoning": 0, "cache_write": 0, "cache_read": 0},
            f"{self.home}/Projects/acme/widget-mobile": {"input": 100, "output": 0, "reasoning": 0, "cache_write": 0, "cache_read": 0},
            "__UNATTRIBUTED__": {"input": 50, "output": 0, "reasoning": 0, "cache_write": 0, "cache_read": 0},
        }
        parts = allocate_splits(self.manifest, ("acme", None, None), splits, {"totalCost": 100.0, "totalTokens": 350})
        self.assertAlmostEqual(sum(p["cost"] for p in parts), 100.0, places=9)
        by_repo = {p["repo"]: p for p in parts}
        self.assertEqual(by_repo["unattributed"]["org"], "acme")
        self.assertGreater(by_repo["widget-web"]["cost"], by_repo["widget-mobile"]["cost"])

    def test_allocate_splits_by_model_isolates_model_breakdowns(self):
        splits_by_model = {
            "expensive-model": {
                "~/Projects/acme/widget-web": {"input": 100, "output": 0, "reasoning": 0, "cache_write": 0, "cache_read": 0},
            },
            "cheap-model": {
                "~/Projects/acme/widget-mobile": {"input": 1000, "output": 0, "reasoning": 0, "cache_write": 0, "cache_read": 0},
            },
        }
        splits = {
            "~/Projects/acme/widget-web": {"input": 100, "output": 0, "reasoning": 0, "cache_write": 0, "cache_read": 0},
            "~/Projects/acme/widget-mobile": {"input": 1000, "output": 0, "reasoning": 0, "cache_write": 0, "cache_read": 0},
        }
        row = {
            "totalCost": 105.0,
            "totalTokens": 1100,
            "modelBreakdowns": [
                {"modelName": "expensive-model", "cost": 100.0, "inputTokens": 100, "outputTokens": 0},
                {"modelName": "cheap-model", "cost": 5.0, "inputTokens": 1000, "outputTokens": 0},
            ],
        }
        parts = allocate_splits(self.manifest, ("acme", None, None), splits, row, splits_by_model=splits_by_model)
        by_repo = {p["repo"]: p["cost"] for p in parts}
        self.assertAlmostEqual(by_repo["widget-web"], 100.0, places=9)
        self.assertAlmostEqual(by_repo["widget-mobile"], 5.0, places=9)

    def test_date_bounds_exclude_undated_unless_opted_in(self):
        devices = [{
            "device": "devA",
            "ccusage": {
                "session": [
                    {"agent": "gemini", "period": "u1", "totalCost": 4.0, "totalTokens": 100, "metadata": None},
                    {"agent": "claude", "period": "d1", "totalCost": 6.0, "totalTokens": 100, "metadata": {"lastActivity": "2026-10-05T00:00:00Z"}},
                ],
                "totals": {},
            },
            "meta": {},
        }]
        strict, _ = dedupe_sessions(devices, since="2026-10-01")
        self.assertEqual(set(strict.keys()), {("claude", "d1")})
        with_undated, _ = dedupe_sessions(devices, since="2026-10-01", include_undated=True)
        self.assertEqual(set(with_undated.keys()), {("claude", "d1"), ("gemini", "u1")})

    def test_device_filter_before_dedupe_and_alt_metas_fallback(self):
        devices = [
            {
                "device": "devB",
                "ccusage": {
                    "session": [
                        {"agent": "claude", "period": "s-win", "totalCost": 10.0, "totalTokens": 100, "metadata": {"lastActivity": "2026-10-01T00:00:00Z"}},
                        {"agent": "claude", "period": "s-tie", "totalCost": 7.0, "totalTokens": 100, "metadata": {"lastActivity": "2026-10-01T00:00:00Z"}},
                    ],
                    "totals": {},
                },
                "meta": {
                    "claude": {
                        "s-tie": {"cwd": "~/Projects/personal/notes-app", "project_dir": "", "is_subagent": False},
                    }
                },
            },
            {
                "device": "devA",
                "ccusage": {
                    "session": [
                        {"agent": "claude", "period": "s-win", "totalCost": 8.0, "totalTokens": 80, "metadata": {"lastActivity": "2026-10-01T00:00:00Z"}},
                        {"agent": "claude", "period": "s-tie", "totalCost": 7.0, "totalTokens": 100, "metadata": {"lastActivity": "2026-10-01T00:00:00Z"}},
                    ],
                    "totals": {},
                },
                "meta": {
                    "claude": {
                        "s-win": {"cwd": "~/Projects/acme/widget-web", "project_dir": "", "is_subagent": False},
                        "s-tie": {"cwd": "~/Projects/personal/notes-app", "project_dir": "", "is_subagent": False},
                    }
                },
            },
        ]
        # Single-device query keeps synced session even though devB had higher cost.
        only_a = aggregate(self.manifest, devices, device_filter="devA", level="repo")
        self.assertAlmostEqual(only_a["org_agg"]["acme"]["total"], 8.0)

        # Cross-device dedupe falls back to devA's meta when devB lacks s-win metadata,
        # and breaks the exact cost tie on s-tie deterministically to devA.
        both = aggregate(self.manifest, devices, level="repo")
        self.assertAlmostEqual(both["org_agg"]["acme"]["total"], 10.0)
        self.assertAlmostEqual(both["dev_agg"]["devA"]["total"], 7.0)
        self.assertAlmostEqual(both["dev_agg"]["devB"]["total"], 10.0)

    def test_dedupe_and_reconciliation_json(self):
        devices = [
            {
                "device": "devA",
                "ccusage": {
                    "session": [
                        {"agent": "claude", "period": "s1", "totalCost": 10.0, "totalTokens": 1000, "metadata": {"lastActivity": "2026-10-01T00:00:00Z"}},
                        {"agent": "claude", "period": "s-dup", "totalCost": 5.0, "totalTokens": 500, "metadata": {"lastActivity": "2026-10-02T00:00:00Z"}},
                    ],
                    "totals": {},
                },
                "meta": {
                    "claude": {
                        "s1": {"cwd": f"{self.home}/Projects/acme/widget-web", "project_dir": "", "is_subagent": False},
                        "s-dup": {"cwd": f"{self.home}/Projects/personal/notes-app", "project_dir": "", "is_subagent": False},
                    }
                },
            },
            {
                "device": "devB",
                "ccusage": {
                    "session": [
                        {"agent": "claude", "period": "s-dup", "totalCost": 8.0, "totalTokens": 800, "metadata": {"lastActivity": "2026-10-03T00:00:00Z"}},
                    ],
                    "totals": {},
                },
                "meta": {
                    "claude": {
                        "s-dup": {"cwd": f"{self.home}/Projects/personal/notes-app", "project_dir": "", "is_subagent": False},
                    }
                },
            },
        ]
        result = aggregate(self.manifest, devices, level="repo")
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = render_json(result)
        self.assertEqual(rc, 0)
        payload = json.loads(buf.getvalue())
        self.assertEqual(payload["deduped_sessions_dropped"], 1)
        self.assertAlmostEqual(payload["orgs"]["acme"]["total"], 10.0)
        self.assertAlmostEqual(payload["orgs"]["personal"]["total"], 8.0)
        for rec in payload["reconciliation"].values():
            self.assertAlmostEqual(rec["delta"], 0.0, places=6)
