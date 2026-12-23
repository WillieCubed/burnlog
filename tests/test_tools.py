import json
import os
import tempfile
import unittest

from token_cost.common import active_seconds_merged
from token_cost.tools import classify_bash, classify_codex_tool, scan_claude_session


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

    def test_claude_session_merges_split_message_id(self):
        lines = [
            {"type": "assistant", "timestamp": "2026-10-01T00:00:00Z", "message": {"id": "m1", "content": [{"type": "thinking", "thinking": "x"}], "usage": {"input_tokens": 10, "output_tokens": 50, "cache_read_input_tokens": 1000}}},
            {"type": "assistant", "timestamp": "2026-10-01T00:00:01Z", "message": {"id": "m1", "content": [{"type": "tool_use", "id": "tu1", "name": "Read", "input": {"file_path": "/a.ts"}}], "usage": {"input_tokens": 10, "output_tokens": 50, "cache_read_input_tokens": 1000}}},
        ]
        with tempfile.NamedTemporaryFile("w", suffix=".jsonl", delete=False) as tf:
            for obj in lines:
                tf.write(json.dumps(obj) + "\n")
            fp = tf.name
        try:
            turns, _ = scan_claude_session([fp])
            self.assertEqual(len(turns), 1)
            self.assertEqual(len(turns[0]["tools"]), 1)
            self.assertEqual(turns[0]["tools"][0]["cat"], "file_read_search")
        finally:
            os.unlink(fp)
