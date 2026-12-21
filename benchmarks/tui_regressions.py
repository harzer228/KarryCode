"""ConPTY/PTY regressions for background turns, queue and destructive commands.

Run: python benchmarks/tui_regressions.py --exe target/release/karrycode.exe
Uses the same isolated profiles and loopback provider as tui_scenarios.py.
"""
import argparse
import json
from pathlib import Path
import re
import tempfile
import threading
import time
import unittest

from tui_scenarios import READY_RE, ScenarioHandler, ScenarioServer, ScenarioTerminal, seed_profile


class DelayedHandler(ScenarioHandler):
    def _chunk(self, model, delta, finish=None):
        if finish and self.server.mode == "length":
            finish = "length"
        if delta.get("content") == "native_round":
            calls = [
                {"index": i, "id": f"tool_{i}", "type": "function",
                 "function": {"name": name, "arguments": json.dumps(args)}}
                for i, (name, args) in enumerate(self.server.native_round)
            ]
            self.native_sent = True
            delta = {"tool_calls": calls}
        if finish and getattr(self, "native_sent", False):
            finish = "tool_calls"
        super()._chunk(model, delta, finish)

    def do_POST(self):
        srv = self.server
        if srv.block:
            srv.block = False
            release = srv.release
            srv.received.set()
            if not release.wait(30):
                self.send_error(504)
                return
            if srv.client_exited:
                # The exit case deliberately disconnects before the first byte.
                self.close_connection = True
                return
        super().do_POST()


class Regressions(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(ignore_cleanup_errors=True)
        self.addCleanup(tmp.cleanup)
        self.srv = srv = ScenarioServer()
        srv.RequestHandlerClass = DelayedHandler
        srv.received = threading.Event()
        srv.release = threading.Event()
        srv.block = False
        srv.client_exited = False
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        self.addCleanup(srv.server_close)
        self.addCleanup(srv.shutdown)
        self.workspace, self.env = seed_profile(exe, Path(tmp.name), f"http://127.0.0.1:{srv.server_port}")
        srv.requests.clear()
        srv.scripted_usage = [{"prompt_tokens": 500, "completion_tokens": 20} for _ in range(12)]
        self.open_cli()
        self.addCleanup(lambda: self.term.close())
        self.addCleanup(srv.release.set)

    def open_cli(self):
        self.term = ScenarioTerminal([str(exe)], self.workspace, self.env, (120, 30))
        self.wait(READY_RE)

    def restart(self):
        self.assertTrue(self.term.exit_cleanly(timeout=10))
        self.term.close()
        self.open_cli()

    def wait(self, pattern):
        return self.term.wait(pattern, seconds=7)

    def send(self, keys, pattern=None):
        self.term.write(keys)
        time.sleep(0.16)
        if pattern:
            return self.wait(pattern)

    def click(self, label, top=False):
        for row, line in enumerate(self.term.display().splitlines(), 1):
            if label in line:
                pos = f"0;{line.index(label)+1};{row}"
                self.send(f"\x1b[<{pos}M\x1b[<{pos}m")
                return
            if top:
                break
        self.fail(f"Missing target {label}\n{self.term.display()}")

    def new(self):
        before = self.term.display().splitlines()[0].count("×")
        self.click("+", top=True)
        self.wait(r"^(?:[^\n×]*×){" + str(before + 1) + r"}")
        self.assertEqual(self.term.display().splitlines()[0].count("×"), before + 1)

    def hold(self, prompt, answer="Finished"):
        self.srv.block = True
        self.srv.received.clear()
        self.srv.release.clear()
        self.srv.scripted_replies = [answer]
        self.send(prompt + "\r")
        self.assertTrue(self.srv.received.wait(7))
        self.wait("Thinking")

    def queue(self, prompt):
        self.send(prompt + "\r", "Queue next message")
        self.send("\r", "Queued:.*" + prompt)

    def test_new_background(self):
        for name in ["PlusMarker", "SlashMarker"]:
            if name == "PlusMarker":
                self.new()
            else:
                self.send("/new\r", "New session")
            self.hold(name, "Reply to " + name)
            self.send("\x1b1")
            self.srv.release.set()
            self.wait(name + r" +✓ ×")
        self.restart()
        screen = self.send("/sessions\r", "Conversations")
        for marker in ["PlusMarker", "SlashMarker"]:
            self.assertEqual(len(re.findall(marker + r"\s+·", screen)), 1, screen)

    def test_server_length_stop_keeps_partial_text_and_does_not_repeat(self):
        self.srv.mode = "length"
        self.srv.scripted_replies = ["kept partial answer"]
        frame = self.send("limited completion\r", r"4096 tokens")
        self.assertIn("kept partial answer", frame)
        self.assertEqual(len(self.srv.requests), 1)

    def test_error_background(self):
        self.srv.scripted_replies = ["KeptResult"]
        self.send("ExistingChat\r", "KeptResult")
        self.new()
        self.send("\x1b1", "KeptResult")
        self.srv.mode = "http_429"
        self.hold("GonePrompt")
        self.send("\x1b2")
        self.srv.release.set()
        time.sleep(1)
        self.send("\x1b1", "429")
        self.restart()
        screen = self.wait("KeptResult")
        self.assertIn("GonePrompt", screen)
        self.assertIn("429", screen)

    def test_exit_during_background(self):
        self.new()
        self.hold("StillPending")
        self.send("\x1b1")
        self.restart()
        self.srv.client_exited = True
        self.srv.release.set()
        self.send("/sessions\r", "Conversations")
        self.wait("StillPending")

    def test_two_tabs_finish_in_reverse(self):
        self.new()
        self.hold("SlowSession", "SlowDone")
        slow = self.srv.release
        self.new()
        self.srv.release = threading.Event()
        self.addCleanup(self.srv.release.set)
        self.hold("FastSession", "FastDone")
        self.srv.scripted_replies = ["FastDone", "SlowDone"]
        frames = set()
        positions = set()
        for _ in range(12):
            line = self.term.display().splitlines()[0]
            marks = re.findall(r"([⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]) ×", line)
            self.assertEqual(len(marks), 2, line)
            positions.add(tuple(i for i, char in enumerate(line) if char == "×"))
            frames.add(tuple(marks))
            time.sleep(0.08)
        self.assertEqual(len(positions), 1)
        for column in zip(*frames):
            self.assertGreaterEqual(len(set(column)), 3)
        self.srv.release.set()
        self.wait("FastDone")
        self.send("\x1b1")
        slow.set()
        self.wait(r"SlowSession +✓ ×")
        self.restart()
        self.send("/sessions\r", "Conversations")
        for marker in ["SlowSession", "FastSession"]:
            self.wait(marker + r"\s+·")
        self.assertEqual(len(self.srv.requests), 2)

    def test_error_returns_queued_draft(self):
        self.new()
        self.srv.mode = "http_429"
        self.hold("RateLimit")
        self.queue("QueuedDraft")
        self.send("NewText")
        self.send("\x1b1")
        self.srv.release.set()
        time.sleep(1)
        self.send("\x1b2", "429")
        screen = self.wait("NewText")
        self.assertIn("QueuedDraft", screen)
        self.assertNotIn("retract", screen)
        self.assertEqual(len(self.srv.requests), 1)

    def test_queue_and_retract(self):
        self.hold("Original")
        self.queue("FirstQueued")
        self.send("NewerText\r", "Replace queued message")
        self.send("\r", "Queued:.*FirstQueued")
        self.assertIn("NewerText", self.term.display())
        self.click("retract")
        self.srv.release.set()
        self.wait("Finished")
        self.send("\x1b[A")
        self.send("\x1b[B")
        screen = self.wait("NewerText")
        self.assertIn("FirstQueued", screen)
        self.assertNotIn("retract", screen)
        self.assertEqual(len(self.srv.requests), 1)

    def test_replace(self):
        self.hold("Original")
        self.queue("FirstQueued")
        self.send("SecondQueued\r", "Replace queued message")
        self.send("\x1b[B\r", "Queued:.*SecondQueued")
        self.srv.release.set()
        self.wait("Fixture OK response")
        self.assertEqual([chat[-1]["content"] for chat in self.srv.observed_chats],
                         ["Original", "SecondQueued"])

    def test_queue_in_background(self):
        self.new()
        self.hold("Original")
        self.queue("QueueLater")
        self.send("\x1b1")
        self.srv.release.set()
        self.wait("↳ Queued")
        self.assertEqual(len(self.srv.requests), 1)
        self.send("\x1b2", "Fixture OK response")
        self.assertEqual(len(self.srv.requests), 2)
        self.assertEqual(self.srv.observed_chats[-1][-1]["content"], "QueueLater")

    def test_clear(self):
        self.send("KeepMePrompt\r", "Fixture OK response")
        self.send("/clear\r", "Clear conversation")
        self.send("\r")
        self.restart()
        self.wait("KeepMePrompt")
        self.send("/clear\r", "Clear conversation")
        self.send("\x1b[B\r")
        self.restart()
        self.assertNotIn("KeepMePrompt", self.term.display())

    def test_questions(self):
        self.send("Anchor\r", "Fixture OK response")
        self.new()
        self.srv.scripted_replies = [json.dumps({"action": "ask_user", "questions": [
            {"id": "test", "title": "Format", "text": "Which format?",
             "options": [{"label": "JSON"}, {"label": "Markdown"}]}]}), "DoneChoosing"]
        self.send("RunQuestion\r", "Which format")
        self.send("\x1b[B")
        self.send("\x1b1", "Fixture OK response")
        self.click("RunQuestion", top=True)
        self.wait("Which format")
        self.send("\x1b", "Questions 0/1")
        self.send("HoldDraft")
        self.click("Anchor", top=True)
        self.wait("Fixture OK response")
        self.send("\x1b2", "HoldDraft")
        self.send("\x1b[20~", "Which format")
        self.send("\r")
        self.send("\r", "DoneChoosing")
        self.assertIn("Markdown", self.srv.observed_chats[-1][-1]["content"])
        self.assertIn("HoldDraft", self.term.display())
        self.assertEqual(len(self.srv.requests), 3)

    def test_plain_greeting_has_no_tools_and_next_task_has_them(self):
        self.srv.scripted_replies = ["GreetingDone", "TaskDone"]
        self.send("Дарова!\r", "GreetingDone")
        self.assertFalse(self.srv.requests[-1]["tools"])
        self.send("Inspect the project\r", "TaskDone")
        self.assertTrue(self.srv.requests[-1]["tools"])

    def test_bad_path_and_directory_return_model_hints(self):
        self.srv.native_round = [
            ("read", {"path": "../outside.txt"}),
            ("read", {"path": "."}),
            ("read", {"path": ".", "offset": 0}),
        ]
        self.srv.scripted_replies = ["native_round", "ReadRecovered"]
        screen = self.send("Check paths\r", "ReadRecovered")
        results = [m["content"] for m in self.srv.observed_chats[-1] if m.get("role") == "tool"]
        self.assertIn("relative project path", results[0])
        self.assertIn("list", results[1])
        self.assertIn("change approach", results[2])
        self.assertNotIn("change approach", screen)
        self.assertNotIn("change approach", self.send("\x1b[12~", "ReadRecovered"))

    def test_read(self):
        self.check_read(json.dumps({"action": "read", "path": "sample.txt"}))

    def test_native_read(self):
        self.srv.native_round = [("read", {"path": "sample.txt"})]
        self.check_read("native_round")
        self.assertEqual(self.srv.observed_chats[-1][-1]["tool_call_id"], "tool_0")

    def test_mixed_round_questions(self):
        self.srv.native_round = [
            ("read", {"path": "sample.txt"}),
            ("ask_user", {"questions": [
                {"id": "test", "title": "Format", "text": "Which format?",
                 "options": [{"label": "JSON"}, {"label": "Markdown"}]}]}),
        ]
        self.new()
        self.hold("Mixed", "native_round")
        self.srv.scripted_replies.append("MixedDone")
        self.send("\x1b1")
        self.srv.release.set()
        self.wait(r"Mixed +\? ×")
        self.assertEqual(len(self.srv.requests), 1)
        self.send("\x1b2", "Which format")
        self.send("\x1b1", r"Mixed +\? ×")
        self.send("\x1b2", "Which format")
        self.send("\r")
        self.send("\r", "MixedDone")
        tools = [m for m in self.srv.observed_chats[-1] if m.get("role") == "tool"]
        self.assertEqual([m["tool_call_id"] for m in tools], ["tool_0", "tool_1"])
        self.assertIn("alpha", tools[0]["content"])
        self.assertEqual(len(self.srv.requests), 2)

    def check_read(self, response):
        self.new()
        self.hold("ReadFile", response)
        self.srv.scripted_replies.append("ReadDone")
        self.send("\x1b1")
        self.send("DraftToKeep", "DraftToKeep")
        self.srv.release.set()
        self.wait(r"ReadFile +✓ ×")
        self.assertIn("DraftToKeep", self.wait("DraftToKeep"))
        self.assertEqual(len(self.srv.requests), 2)
        self.assertIn("alpha", self.srv.observed_chats[-1][-1]["content"])
        self.send("\x1b2", "ReadDone")
        self.assertEqual(len(self.srv.requests), 2)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, required=True)
    args, rest = parser.parse_known_args()
    exe = args.exe.resolve(strict=True)
    unittest.main(argv=[__file__, *rest], verbosity=2)
