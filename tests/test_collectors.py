import importlib.util
import io
import json
import os
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch

ROOT = os.path.dirname(os.path.dirname(__file__))


def _load_remote(name):
    path = os.path.join(ROOT, "src", "burnlog", "remote", f"{name}.py")
    spec = importlib.util.spec_from_file_location(f"remote_{name}", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


cm = _load_remote("collect_meta")
ch = _load_remote("collect_hours")


class RemoteCollectorTests(unittest.TestCase):
    def setUp(self):
        self.home = os.path.expanduser("~")

    def test_claude_umbrella_merges_streaming_message_id_and_tracks_model(self):
        cfg = cm.build_config({"umbrella_paths": ["~/Projects/acme"], "org_dirs": ["~/Projects/acme"]})
        lines = [
            {"type": "assistant", "cwd": f"{self.home}/Projects/acme", "timestamp": "2026-10-01T00:00:00Z", "message": {"id": "msg_1", "model": "claude-opus-5", "content": [{"type": "thinking", "thinking": "x"}], "usage": {"input_tokens": 10, "output_tokens": 50, "cache_read_input_tokens": 1000}}},
            {"type": "assistant", "cwd": f"{self.home}/Projects/acme", "timestamp": "2026-10-01T00:00:01Z", "message": {"id": "msg_1", "model": "claude-opus-5", "content": [{"type": "tool_use", "id": "tu_1", "name": "Read", "input": {"file_path": f"{self.home}/Projects/acme/widget-web/a.ts"}}], "usage": {"input_tokens": 10, "output_tokens": 50, "cache_read_input_tokens": 1000}}},
        ]
        with tempfile.NamedTemporaryFile("w", suffix=".jsonl", delete=False) as tf:
            for obj in lines:
                tf.write(json.dumps(obj) + "\n")
            fp = tf.name
        try:
            splits, by_model = cm.scan_claude_umbrella(fp, f"{self.home}/Projects/acme", cfg)
            self.assertIn("~/Projects/acme/widget-web", splits)
            self.assertNotIn("__UNATTRIBUTED__", splits)
            self.assertEqual(splits["~/Projects/acme/widget-web"]["cache_read"], 1000)
            self.assertIn("claude-opus-5", by_model)
            self.assertEqual(by_model["claude-opus-5"]["~/Projects/acme/widget-web"]["cache_read"], 1000)
        finally:
            os.unlink(fp)

    def test_claude_merges_subagent_splits_into_parent(self):
        with tempfile.TemporaryDirectory() as td:
            proj = os.path.join(td, "projects", "-umbrella")
            sub = os.path.join(proj, "parent-1", "subagents")
            os.makedirs(sub)
            with open(os.path.join(proj, "parent-1.jsonl"), "w") as handle:
                handle.write(json.dumps({
                    "type": "assistant",
                    "sessionId": "parent-1",
                    "cwd": f"{self.home}/Projects/acme",
                    "message": {
                        "id": "m1",
                        "model": "claude-opus-5",
                        "content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": f"{self.home}/Projects/acme/web/a.ts"}}],
                        "usage": {"input_tokens": 100, "output_tokens": 10},
                    },
                }) + "\n")
            with open(os.path.join(sub, "agent-sub1.jsonl"), "w") as handle:
                handle.write(json.dumps({
                    "type": "assistant",
                    "sessionId": "parent-1",
                    "cwd": f"{self.home}/Projects/acme",
                    "message": {
                        "id": "m2",
                        "model": "claude-sonnet-5",
                        "content": [{"type": "tool_use", "id": "t2", "name": "Read", "input": {"file_path": f"{self.home}/Projects/acme/api/b.ts"}}],
                        "usage": {"input_tokens": 200, "output_tokens": 20},
                    },
                }) + "\n")
            cfg = cm.build_config({"umbrella_paths": ["~/Projects/acme"], "org_dirs": ["~/Projects/acme"]})
            with patch.dict(os.environ, {"CLAUDE_CONFIG_DIR": td}):
                out = cm.collect_claude(cfg)
            self.assertEqual(list(out.keys()), ["parent-1"])
            self.assertIn("~/Projects/acme/web", out["parent-1"]["splits"])
            self.assertIn("~/Projects/acme/api", out["parent-1"]["splits"])
            self.assertIn("claude-opus-5", out["parent-1"]["splits_by_model"])
            self.assertIn("claude-sonnet-5", out["parent-1"]["splits_by_model"])

    def test_codex_umbrella_delta_compaction_and_model_splits(self):
        cfg = cm.build_config({"umbrella_paths": ["~/Projects/acme"], "org_dirs": ["~/Projects/acme"]})
        lines = [
            {"type": "turn_context", "payload": {"cwd": f"{self.home}/Projects/acme/widget-mobile", "model": "gpt-6-sol"}},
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
            splits, by_model = cm.scan_codex_umbrella(fp, f"{self.home}/Projects/acme", None, cfg)
            bucket = splits["~/Projects/acme/widget-mobile"]
            self.assertEqual(bucket["input"], 230)
            self.assertEqual(bucket["cache_read"], 310)
            self.assertEqual(bucket["output"], 55)
            self.assertIn("gpt-6-sol", by_model)
        finally:
            os.unlink(fp)

    def test_resolve_actual_rollout_honors_codex_home(self):
        with tempfile.TemporaryDirectory() as td:
            sess_dir = os.path.join(td, "sessions")
            os.makedirs(sess_dir)
            target = os.path.join(sess_dir, "rollout-abc.jsonl.zst")
            with open(target, "wb") as handle:
                handle.write(b"x")
            with patch.dict(os.environ, {"CODEX_HOME": td}):
                found = cm.resolve_actual_rollout("/nonexistent/path/rollout-abc.jsonl")
            self.assertEqual(found, target)

    def test_needs_git_uses_configured_ambiguous_repo_names(self):
        cfg = cm.build_config({"worktree_roots": ["~/.codex/worktrees"], "ambiguous_repo_names": ["website"]})
        self.assertTrue(cm._needs_git_lookup(f"{self.home}/Projects/acme/website", cfg))
        self.assertTrue(cm._needs_git_lookup(f"{self.home}/.codex/worktrees/ab/foo", cfg))
        self.assertFalse(cm._needs_git_lookup(f"{self.home}/Projects/acme/unique-repo", cfg))

    def test_collect_hours_bridging_chunk_boundary_and_future_year(self):
        self.assertEqual(ch.bridged_minutes({10, 12, 20, 100}, max_gap=15), 12)
        buf = io.BytesIO(b"x" * 50 + b'{"timestamp":"2029-05-01T12:34:56Z"}' + b"y" * 20)
        mins = set()
        ch._scan_stream(buf, mins, chunk_bytes=64)
        expected = ch.epoch_min(2029, 5, 1, 12, 34)
        self.assertIn(expected, mins)

    def test_collect_hours_honors_agent_env_vars_and_opencode_fallback(self):
        with tempfile.TemporaryDirectory() as td:
            cl = os.path.join(td, "claude")
            cx = os.path.join(td, "codex")
            cp = os.path.join(td, "copilot")
            gm = os.path.join(td, "gemini")
            oc = os.path.join(td, "opencode")
            os.makedirs(os.path.join(cl, "projects", "p"))
            os.makedirs(os.path.join(cx, "sessions"))
            os.makedirs(os.path.join(cp, "session-state", "cp1"))
            os.makedirs(os.path.join(gm, "p1", "chats"))
            os.makedirs(oc)
            for path, ts in (
                (os.path.join(cl, "projects", "p", "c1.jsonl"), "2028-01-01T00:00:00Z"),
                (os.path.join(cx, "sessions", "01234567-89ab-cdef-0123-456789abcdef.jsonl"), "2028-01-01T00:05:00Z"),
                (os.path.join(cp, "session-state", "cp1", "events.jsonl"), "2028-01-01T00:10:00Z"),
                (os.path.join(gm, "p1", "chats", "g1.jsonl"), "2028-01-01T00:15:00Z"),
            ):
                with open(path, "w") as handle:
                    handle.write(json.dumps({"timestamp": ts}) + "\n")
            import sqlite3
            con = sqlite3.connect(os.path.join(oc, "opencode.db"))
            con.execute("CREATE TABLE session (id TEXT, time_created INTEGER, time_updated INTEGER)")
            con.execute("INSERT INTO session VALUES ('oc1', 1830297600000, 1830297900000)")
            con.commit()
            con.close()
            env = {
                "CLAUDE_CONFIG_DIR": cl,
                "CODEX_HOME": cx,
                "COPILOT_HOME": cp,
                "GEMINI_DATA_DIR": gm,
                "OPENCODE_DATA_DIR": oc,
            }
            with patch.dict(os.environ, env):
                out = ch.collect_hours(zstd_bin=None, host="testhost")
            self.assertEqual(set(out["by_agent_mins"].keys()), {"claude", "codex", "copilot", "gemini", "opencode"})
            self.assertEqual(out["device"], "testhost")

    def test_zstd_stdlib_and_fallback_open_codex_lines(self):
        zstd_bin = cm.find_zstd()
        if cm._stdlib_zstd is None and not zstd_bin:
            self.skipTest("Neither compression.zstd nor zstd binary is available")
        with tempfile.TemporaryDirectory() as td:
            fp = os.path.join(td, "sample.jsonl.zst")
            line = '{"type":"session_meta","payload":{"cwd":"/tmp"}}\n'
            if cm._stdlib_zstd is not None:
                with cm._stdlib_zstd.open(fp, "wt", encoding="utf-8") as handle:
                    handle.write(line)
                self.assertEqual(list(cm.open_codex_lines(fp, None)), [line])
            else:
                import subprocess
                subprocess.run([zstd_bin, "-q", "-o", fp], input=line.encode("utf-8"), check=True)
            if zstd_bin:
                with patch.object(cm, "_stdlib_zstd", None):
                    self.assertEqual(list(cm.open_codex_lines(fp, zstd_bin)), [line])
