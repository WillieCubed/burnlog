import importlib.util
import json
import os
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(__file__))


def _load_remote(name):
    path = os.path.join(ROOT, "src", "token_cost", "remote", f"{name}.py")
    spec = importlib.util.spec_from_file_location(f"remote_{name}", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


cm = _load_remote("collect_meta")
ch = _load_remote("collect_hours")


class RemoteCollectorTests(unittest.TestCase):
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
            bucket = splits[f"{self.home}/Projects/acme/widget-mobile"]
            self.assertEqual(bucket["input"], 230)
            self.assertEqual(bucket["cache_read"], 310)
            self.assertEqual(bucket["output"], 55)
        finally:
            os.unlink(fp)

    def test_collect_hours_bridging(self):
        self.assertEqual(ch.bridged_minutes({10, 12, 20, 100}, max_gap=15), 12)
