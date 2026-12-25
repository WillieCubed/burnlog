import json
import os
import tempfile
import unittest

from burnlog.common import active_seconds_merged
from burnlog.tools import (
    allocate_turn_costs,
    classify_bash,
    classify_codex_tool,
    scan_claude_session,
    scan_codex_session,
)


class ToolsTests(unittest.TestCase):
    def test_bash_and_codex_classification(self):
        self.assertEqual(classify_bash("gh run watch 12345"), "ci_polling")
        self.assertEqual(classify_bash("gh pr checks 42"), "ci_polling")
        self.assertEqual(classify_bash("gh run view 12345 --log-failed"), "ci_log_reading")
        self.assertEqual(classify_bash("tail -n 200 build.log"), "ci_log_reading")
        self.assertEqual(classify_bash("cargo test --workspace"), "build_and_test")
        self.assertEqual(classify_bash("sleep 30"), "sleep_wait")
        self.assertEqual(classify_bash("git status -s"), "git_and_pr")
        self.assertEqual(classify_codex_tool("exec", "tools.view_image({path: 'a.png'})")[0], "images_and_screenshots")
        self.assertEqual(active_seconds_merged([0.0, 10.0, 10.0, 1200.0, 1205.0], max_gap=900), 15.0)

    def test_claude_session_merges_split_message_id_and_model(self):
        lines = [
            {"type": "assistant", "timestamp": "2026-10-01T00:00:00Z", "message": {"id": "m1", "model": "claude-opus-5", "content": [{"type": "thinking", "thinking": "x"}], "usage": {"input_tokens": 10, "output_tokens": 50, "cache_read_input_tokens": 1000}}},
            {"type": "assistant", "timestamp": "2026-10-01T00:00:01Z", "message": {"id": "m1", "content": [{"type": "tool_use", "id": "tu1", "name": "Read", "input": {"file_path": "/a.ts"}}], "usage": {"input_tokens": 10, "output_tokens": 50, "cache_read_input_tokens": 1000}}},
        ]
        with tempfile.NamedTemporaryFile("w", suffix=".jsonl", delete=False) as tf:
            for obj in lines:
                tf.write(json.dumps(obj) + "\n")
            fp = tf.name
        try:
            turns, _ = scan_claude_session([fp])
            self.assertEqual(len(turns), 1)
            self.assertEqual(turns[0]["model"], "claude-opus-5")
            self.assertEqual(len(turns[0]["tools"]), 1)
            self.assertEqual(turns[0]["tools"][0]["cat"], "file_read_search")
        finally:
            os.unlink(fp)

    def test_codex_session_handles_compaction_dedup_and_model(self):
        lines = [
            {"type": "turn_context", "timestamp": "2026-10-01T00:00:00Z", "payload": {"model": "gpt-6-sol"}},
            {"type": "token_usage_record", "timestamp": "2026-10-01T00:00:01Z", "payload": {"response_id": "r1", "usage": {"input_tokens": 100, "cached_input_tokens": 20, "output_tokens": 10}}},
            {"type": "token_usage_record", "timestamp": "2026-10-01T00:00:02Z", "payload": {"response_id": "r1", "usage": {"input_tokens": 100, "cached_input_tokens": 20, "output_tokens": 10}}},
        ]
        with tempfile.NamedTemporaryFile("w", suffix=".jsonl", delete=False) as tf:
            for obj in lines:
                tf.write(json.dumps(obj) + "\n")
            fp = tf.name
        try:
            turns, _ = scan_codex_session(fp, None)
            self.assertEqual(len(turns), 1)
            self.assertEqual(turns[0]["model"], "gpt-6-sol")
        finally:
            os.unlink(fp)

    def test_allocate_turn_costs_per_model(self):
        turns = [
            {"w": 100.0, "model": "expensive", "tools": []},
            {"w": 1000.0, "model": "cheap", "tools": []},
        ]
        costs = allocate_turn_costs(
            turns,
            105.0,
            [
                {"modelName": "expensive", "cost": 100.0},
                {"modelName": "cheap", "cost": 5.0},
            ],
        )
        self.assertAlmostEqual(costs[0], 100.0, places=9)
        self.assertAlmostEqual(costs[1], 5.0, places=9)
