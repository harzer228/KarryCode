"""ConPTY/PTY regressions for background turns, queue and destructive commands.

Run: python benchmarks/tui_regressions.py --exe target/release/karrycode.exe
Uses the same isolated profiles and loopback provider as tui_scenarios.py.
"""
import argparse
import json
from pathlib import Path
import re
import os
import sys
import tempfile
import threading
import time
import unittest

from tui_scenarios import READY_RE, ScenarioHandler, ScenarioServer, ScenarioTerminal, seed_profile


class DelayedHandler(ScenarioHandler):
    def do_GET(self):
        srv = self.server
        if getattr(srv, "catalog_models", None) is not None and self.path.startswith("/v1/models"):
            self._json(200, {"data": srv.catalog_models})
            return
        super().do_GET()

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

    def assert_activity(self, label):
        frames = set()
        stop = time.monotonic() + 0.95
        while time.monotonic() < stop:
            for row in self.term.lines():
                if label in row:
                    frames.update(re.findall("[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]", row))
            time.sleep(0.06)
        self.assertGreaterEqual(len(frames), 3, self.term.display())

    def test_cloud_and_search_setup_requires_no_network(self):
        self.send("/provider\r", "Add provider")
        self.send("\r", "Built-in providers")
        self.send("azure\r", "Azure resource name")
        self.send("demo-resource\r", "New provider")
        self.assertIn("demo-resource.openai.azure.com/openai/v1", self.term.display())
        self.send("\x1b", READY_RE)
        for index, name in [(5, "Exa"), (6, "Tavily"), (7, "Keenable")]:
            self.send("/search\r", "Keenable")
            self.send("\x1b[B" * index + "\r", name + " API key")
            self.send("fixture-search-secret")
            self.assertNotIn("fixture-search-secret", self.term.display())
            self.send("\r", READY_RE)
        self.assertFalse(self.srv.requests)

    def test_provider_picker_saves_offline_and_keeps_old_model(self):
        self.send("/provider\r", "Add provider")
        self.send("\r", "Built-in providers")
        self.send("command code\r", "New provider")
        self.assertIn("https://api.commandcode.ai/provider/v1", self.term.display())
        self.send("fixture-only-key")
        self.assertNotIn("fixture-only-key", self.term.display())
        self.send("\r", "Save connection only")
        self.send("\x1b[B\x1b[B\r", "Provider saved")
        self.restart()
        self.send("/provider\r", "CommandCode")
        self.assertNotIn("fixture-only-key", self.term.display())
        self.send("\x1b", READY_RE)
        self.assertFalse(self.srv.requests)
        self.hold("OriginalModel")

    def test_provider_picker_switches_protocol_and_clears_input(self):
        self.send("/provider\r", "Add provider")
        self.send("\r", "Built-in providers")
        self.send("kimi\r", "New provider")
        self.assertIn("api.moonshot.ai/v1", self.term.display())
        self.send("fixture-only-key\x1bOQ\x1b[A\x1b[A\x1b[C", "api.moonshot.ai/anthropic/v1")
        self.send("\r", "Enter a key for this endpoint")
        self.send("\x1b", READY_RE)
        self.send("/provider\r", "Add provider")
        self.send("\r", "Built-in providers")
        self.send("ollama\r", "New provider")
        self.assertIn("127.0.0.1:11434/v1", self.term.display())
        self.send("\r", "Save connection only")
        self.send("\x1b[B\x1b[B\r", "Provider saved")
        self.assertFalse(self.srv.requests)

    def test_local_command_does_not_queue_or_reach_provider(self):
        self.hold("WaitingFixture")
        self.assert_activity("Thinking")
        self.send("/theme\r", "Agent theme")
        self.send("\x1b", "Thinking")
        self.send("/settings\r", "Agent settings")
        self.send("\x1b", "Thinking")
        self.assertNotIn("Queued:", self.term.display())
        self.srv.release.set()
        self.wait("Finished")
        self.assertEqual(len(self.srv.requests), 1)
        self.assertNotIn("/theme", str(self.srv.observed_chats[-1]))

    def test_completed_task_scrolls_while_idle(self):
        title = "FIRST Проверка длинной задачи LAST"
        self.srv.native_round = [("plan", {
            "operation": "define",
            "goal": "Marquee fixture",
            "steps": [{"title": title, "status": "completed", "evidence": "Verified"}],
        })]
        self.srv.scripted_replies = ["native_round", "PlanDone"]
        self.send("Run plan fixture\r", "PlanDone")
        seen = set()
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            rail = "\n".join(line[-26:] for line in self.term.lines())
            seen.update(mark for mark in ("FIRST", "LAST") if mark in rail)
            if len(seen) == 2:
                break
            time.sleep(0.10)
        self.assertEqual(seen, {"FIRST", "LAST"}, self.term.display())
        self.assertEqual(len(self.srv.requests), 2)

    def test_theme_click_during_reply_after_resize(self):
        for width, height in ((86, 26), (138, 36)):
            self.term.resize(width, height)
            self.hold(f"WaitingFixture{width}", f"DoneFixture{width}")
            self.send("/the")
            # The first partial results for "/t" can also contain "/theme".
            # Wait for the final query and its selected row before clicking.
            self.wait(r"/the(?:▏| )[\s\S]*› /theme")
            self.click("› /theme")
            self.wait("Agent theme")
            self.send("\x1b", "Thinking")
            self.assertNotIn("Queued:", self.term.display())
            self.srv.release.set()
            self.wait(f"DoneFixture{width}")
            self.assertNotIn("/theme", str(self.srv.observed_chats[-1]))
        self.assertEqual(len(self.srv.requests), 2)

    @unittest.skipUnless(os.name == "nt", "Windows PowerShell sandbox")
    def test_silent_command_and_rollback(self):
        self.srv.native_round = [
            ("shell", {"command": "Start-Sleep -Seconds 3; Set-Content result.txt good"}),
            ("shell", {"command": "Set-Content result.txt bad; exit 5"}),
            ("read", {"path": "result.txt"}),
        ]
        self.srv.scripted_replies = ["native_round", "ShellDone"]
        self.send("Run shell fixture\r", "Running PowerShell")
        self.assert_activity("Running PowerShell")
        self.send("/theme\r", "Agent theme")
        self.send("\x1b")
        self.term.wait("ShellDone", seconds=25)
        results = [m["content"] for m in self.srv.observed_chats[-1] if m.get("role") == "tool"]
        self.assertIn("not applied", results[1])
        self.assertIn("good", results[2])
        self.assertEqual((self.workspace / "result.txt").read_text().strip(), "good")
        self.assertNotIn("Running PowerShell", self.term.display())

    def test_mcp_approval_and_idle_animation(self):
        home = Path(self.env["USERPROFILE" if os.name == "nt" else "HOME"])
        self.assertIn(self.workspace.parent, home.parents)
        folder = home / ".karrycode"
        folder.mkdir(exist_ok=True)
        server = folder / "fixture.py"
        server.write_text(
            "import json,sys,time\n"
            "from pathlib import Path\n"
            "flag=Path(__file__).with_suffix('.waiting')\n"
            "for line in sys.stdin:\n"
            "    r=json.loads(line)\n"
            "    if r.get('method')=='notifications/cancelled':\n"
            "        flag.with_suffix('.cancelled').write_text(str(r['params']['requestId']))\n"
            "    if 'id' not in r: continue\n"
            "    if r['method']=='initialize':\n"
            "        value={'protocolVersion':'2024-11-05','capabilities':{},'serverInfo':{'name':'qa','version':'1'}}\n"
            "    elif r['method']=='tools/list':\n"
            "        value={'tools':[{'name':'pause','inputSchema':{'type':'object'}}]}\n"
            "    else:\n"
            "        if flag.with_suffix('.hold').exists():\n"
            "            flag.write_text(str(r['id']))\n"
            "            continue\n"
            "        time.sleep(1.7)\n"
            "        value={'content':[{'type':'text','text':'fixture_value'}]}\n"
            "    print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':value}),flush=True)\n",
            encoding="utf-8")
        (folder / "mcp.json").write_text(json.dumps({"servers": {
            "fixture": {"command": sys.executable, "args": ["-B", str(server)]}
        }}), encoding="utf-8")
        self.restart()
        self.wait("MCP: 1/1")
        # Hide Overview, then click the bottom-left MCP status button to open Overview with connected MCP list
        self.click("Overview", top=True)
        self.wait(r"Overview ▸|Обзор ▸")
        self.click("MCP: 1/1")
        frame = self.wait(r"● fixture")
        self.assertRegex(frame, r"MCP ▾\s+1/1")
        self.click("MCP ▾")
        self.srv.native_round = [("mcp", {"server": "fixture", "tool": "pause", "arguments": {}})] * 2
        self.srv.scripted_replies = ["native_round", "McpDone"]
        self.send("Run MCP fixture\r", "MCP: fixture.pause")
        self.send("\r")
        self.assert_activity("fixture.pause")
        self.wait("McpDone")
        results = [m["content"] for m in self.srv.observed_chats[-1] if m.get("role") == "tool"]
        self.assertEqual(sum("fixture_value" in m for m in results), 2)

        # A third call stays silent until the client cancels its request ID.
        server.with_suffix(".hold").touch()
        self.srv.native_round = self.srv.native_round[:1]
        self.srv.scripted_replies = ["native_round"]
        self.send("Cancel fixture\r")
        for suffix, action in [(".waiting", "\x1b"), (".cancelled", None)]:
            flag = server.with_suffix(suffix)
            deadline = time.monotonic() + 6
            while time.monotonic() < deadline and not (flag.exists() and flag.stat().st_size):
                time.sleep(0.05)
            self.assertTrue(flag.exists(), self.term.display())
            if action:
                self.send(action)
        self.assertEqual(server.with_suffix(".waiting").read_text(),
                         server.with_suffix(".cancelled").read_text())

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

    def test_after_step_sends_immediately(self):
        self.srv.native_round = [("read", {"path": "sample.txt"})]
        self.srv.block = True
        self.srv.received.clear()
        self.srv.release.clear()
        self.srv.scripted_replies = ["native_round", "SteeredReply"]
        self.send("StartWork\r")
        self.assertTrue(self.srv.received.wait(7))
        self.wait("Thinking")
        self.send("StopAndPivot\r", "Send right after current step")
        self.send("\x1b[B\r", "After step:.*StopAndPivot")
        self.srv.block = False
        self.srv.release.set()
        self.wait("SteeredReply")
        self.assertEqual(len(self.srv.requests), 2)
        self.assertEqual(self.srv.observed_chats[-1][-1]["content"], "StopAndPivot")
        self.assertTrue(
            any("Skipped because the user sent a new message" in str(m.get("content", ""))
                for m in self.srv.observed_chats[-1]),
            self.srv.observed_chats[-1],
        )

    def test_start_screen_and_transition(self):
        # 1. Empty chat opens with Focus Studio start screen: KarryCode hero + centered composer + chips
        screen = self.term.display()
        lines = screen.splitlines()
        self.assertIn("KarryCode", screen)
        self.assertIn("/plan", screen)
        self.assertIn("/provider", screen)
        composer_top = next(i for i, ln in enumerate(lines) if "╭" in ln and "╮" in ln)
        self.assertLess(composer_top, 20, screen)

        # 2. Opening slash picker hides chips and keeps composer Y completely stable
        self.send("/", "/model")
        picker_lines = self.term.display().splitlines()
        picker_top = next(i for i, ln in enumerate(picker_lines) if "╭" in ln and "╮" in ln)
        self.assertEqual(composer_top, picker_top, self.term.display())
        self.send("\x1b", "/provider")

        # 3. Clicking /plan chip toggles Plan mode and swaps /plan chip -> /plan cancel chip
        self.click("/plan")
        self.wait("/plan cancel")
        self.assertNotIn("/plugins", self.term.display())
        self.click("/plan cancel")
        self.wait("/plugins")

        # 4. Clicking /provider opens the provider menu cleanly and Esc returns to start screen
        self.click("/provider")
        self.wait("Add provider")
        self.send("\x1b", "/provider")

        # 5. Sending first message transitions smoothly to bottom-anchored active chat
        self.send("StartCheck\r", "Fixture OK response")
        active_lines = self.term.display().splitlines()
        active_top = next(i for i, ln in enumerate(active_lines) if "╭" in ln and "╮" in ln)
        self.assertGreaterEqual(active_top, 20, self.term.display())
        self.assertNotIn("/provider", self.term.display())

        # 6. Opening a new tab shows the Focus Studio start screen again
        self.new()
        self.wait("/provider")
        self.assertIn("KarryCode", self.term.display())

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

    def test_sessions_timestamps_and_archive(self):
        self.send("ArchiveMePrompt\r", "Fixture OK response")
        # /session alias opens Conversations with local DD.MM HH:MM timestamp
        screen = self.send("/session\r", r"ArchiveMePrompt.*\d{2}\.\d{2} \d{2}:\d{2}")
        self.assertRegex(screen, r"ArchiveMePrompt.*\d{2}\.\d{2} \d{2}:\d{2}")
        self.send("\x1b", "ArchiveMePrompt")

        # Archive current chat via /archive
        self.send("/archive\r", r"Archive current chat|Архивировать текущий чат")
        self.send("\r", r"archived|перенесён в архив")

        # Archived chat must not appear in /sessions and must not auto-open after restart
        self.restart()
        self.assertNotIn("ArchiveMePrompt", self.term.display())
        screen = self.send("/sessions\r", r"Archive \(1\)|Архив \(1\)")
        self.assertNotIn("ArchiveMePrompt", screen)
        self.send("\x1b", READY_RE)

        # Unarchive and reopen from /archive
        self.send("/archive\r", r"ArchiveMePrompt.*\d{2}\.\d{2} \d{2}:\d{2}")
        self.send("\x1b[B\r", r"Unarchive and open|Разархивировать и открыть")
        self.send("\r", "ArchiveMePrompt")

    def test_new_themes_picker(self):
        self.send("/theme\r", r"Agent theme|Тема агента")
        # Scroll to Cappuccino (index 6 in Theme::ALL) and apply
        self.send("\x1b[B" * 6, r"Cappuccino|Капучино")
        self.send("\r", READY_RE)
        screen = self.send("/theme\r", r"●\s*(Cappuccino|Капучино)")
        self.assertRegex(screen, r"●\s*(Cappuccino|Капучино)")
        self.send("\x1b", READY_RE)

    def test_plugins_import_lists_opencode_mcp(self):
        opencode_dir = self.workspace / ".opencode"
        opencode_dir.mkdir(exist_ok=True)
        (opencode_dir / "opencode.jsonc").write_text(
            """{
  // Nested OpenCode MCP servers block with trailing commas
  "mcp": {
    "servers": {
      "colab-mcp": {
        "command": ["node", "server.mjs"],
        "timeout": { "startup": 60000 },
      },
    },
  },
}
""",
            encoding="utf-8",
        )
        self.send("/plugins\r", r"Import from OpenCode|Импорт из OpenCode")
        self.send("\x1b[B\r", r"colab-mcp · (OpenCode MCP|MCP OpenCode)")
        self.send("\r", r"Import MCP server|Импортировать MCP-сервер")
        self.assertIn("server.mjs", self.term.display())
        self.send("\x1b", READY_RE)

    def test_update_banner_and_command(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        asset = (
            "karrycode-9.9-pre.251201-windows-x64.exe"
            if sys.platform == "win32"
            else "karrycode-9.9-pre.251201-linux-x64.tar.gz"
        )
        sums = "SHA256SUMS-9.9-pre.251201"

        class UpdateHandler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_):
                pass

            def do_GET(self):
                port = self.server.server_port
                payload = json.dumps(
                    [
                        {
                            "tag_name": "v9.9-pre.251201",
                            "prerelease": True,
                            "draft": False,
                            "published_at": "2026-12-25T10:00:00Z",
                            "body": "Loopback test update release notes.",
                            "assets": [
                                {
                                    "name": asset,
                                    "browser_download_url": f"http://127.0.0.1:{port}/dl/{asset}",
                                },
                                {
                                    "name": sums,
                                    "browser_download_url": f"http://127.0.0.1:{port}/dl/{sums}",
                                },
                            ],
                        }
                    ]
                ).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        upd_srv = ThreadingHTTPServer(("127.0.0.1", 0), UpdateHandler)
        threading.Thread(target=upd_srv.serve_forever, daemon=True).start()
        self.addCleanup(upd_srv.server_close)
        self.addCleanup(upd_srv.shutdown)

        self.assertTrue(self.term.exit_cleanly(timeout=10))
        self.term.close()
        env = dict(self.env)
        env.pop("KARRYCODE_NO_UPDATE_CHECK", None)
        env["KARRYCODE_UPDATE_API"] = f"http://127.0.0.1:{upd_srv.server_port}"
        self.term = ScenarioTerminal([str(exe)], self.workspace, env, (120, 30))
        # Start screen shows distinct colored update notice mentioning /update
        frame = self.wait(r"9\.9-pre\.251201.*\/update")
        self.assertIn("/update", frame)
        # Verify the update notice cells use a non-default accent color
        found_colored = False
        for row_idx, row in self.term.screen.buffer.items():
            line_text = "".join(row[c].data for c in range(self.term.cols))
            pos = line_text.find("9.9-pre.251201")
            if pos >= 0:
                fg = row[pos].fg
                if fg not in ("default", "white", "e1e5eb"):
                    found_colored = True
                    break
        self.assertTrue(found_colored, f"Expected distinct color for start screen update notice\n{frame}")

        # Transition into active chat and verify update notice stays visible in chat footer
        chat_frame = self.send("HelloUpdateBanner\r", "Fixture OK response")
        self.assertRegex(chat_frame, r"9\.9-pre\.251201.*\/update|↑\s*/update")

        # Invoke /update and verify release review card + explicit second confirmation
        review = self.send("/update\r", r"Install KarryCode 9\.9-pre\.251201|Установить KarryCode 9\.9-pre\.251201")
        self.assertIn("Loopback test update release notes.", review)
        confirm = self.send(
            "\r",
            r"Confirm updating KarryCode to 9\.9-pre\.251201|Точно обновить KarryCode до 9\.9-pre\.251201",
        )
        self.assertRegex(confirm, r"Yes, download and install 9\.9-pre\.251201|Да, скачать и установить 9\.9-pre\.251201")
        # Default selection on step 2 is Cancel -> pressing Enter safely aborts without downloading
        self.send("\r", r"Update canceled|Обновление отменено")

    def test_long_tab_title_marquee_scrolls(self):
        prompt = "VeryLongTabTitleEndTail"
        self.send(prompt + "\r", "Fixture OK response")
        # Record fixed close-button position on row 0 and wait for the marquee to glide to EndTail
        first_row = self.term.lines()[0]
        close_col = first_row.index("×")
        seen_tail = False
        seen_positions = {close_col}
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            row0 = self.term.lines()[0]
            if "×" in row0:
                seen_positions.add(row0.index("×"))
            if "EndTail" in row0:
                seen_tail = True
                break
            time.sleep(0.08)
        self.assertTrue(seen_tail, f"Expected tab title marquee to reveal EndTail on row 0:\n{self.term.lines()[0]!r}")
        self.assertEqual(len(seen_positions), 1, f"Tab close button shifted during marquee: {seen_positions}")

    def test_markdown_table_callout_and_checklist_render(self):
        self.srv.scripted_replies = [
            "| ColA | ColB |\n|---|---:|\n| alpha | 42 |\n\n> [!TIP] Quick check\n> Use *italic* and ~~old~~\n\n- [x] DoneItem\n- [ ] TodoItem"
        ]
        frame = self.send("Show rich markdown\r", "TodoItem")
        self.assertIn("┌", frame)
        self.assertIn("└", frame)
        self.assertIn("alpha", frame)
        self.assertIn("42", frame)
        self.assertIn("✦", frame)
        self.assertIn("☑ DoneItem", frame)
        self.assertIn("☐ TodoItem", frame)

    def test_ai_tab_title_updates_tab_and_persists(self):
        self.assertTrue(self.term.exit_cleanly(timeout=10))
        self.term.close()
        env = dict(self.env)
        env["KARRYCODE_NO_AUTO_TITLE"] = "0"
        self.srv.scripted_title = "HTML Landing"
        self.srv.scripted_replies = ["Page built."]
        self.term = ScenarioTerminal([str(exe)], self.workspace, env, (120, 30))
        self.wait(READY_RE)
        self.send("Please create a single page HTML website with clean styling\r", "Page built.")
        deadline = time.monotonic() + 6.0
        while time.monotonic() < deadline and "HTML Landing" not in self.term.lines()[0]:
            time.sleep(0.08)
        self.assertIn("HTML Landing", self.term.lines()[0])
        # Persists across restart
        self.assertTrue(self.term.exit_cleanly(timeout=10))
        self.term.close()
        self.term = ScenarioTerminal([str(exe)], self.workspace, env, (120, 30))
        self.wait(READY_RE)
        self.assertIn("HTML Landing", self.term.lines()[0])

    def test_reasoning_renders_when_present_and_omits_for_plain_models(self):
        # 1. Reasoning model (e.g. DeepSeek reasoning_content) -> Details + Alt+R reveals reasoning
        self.srv.scripted_reasoning = ["Checked grid columns carefully.\nVerified layout width."]
        self.srv.scripted_replies = ["Reasoning reply done."]
        frame = self.send("Explain layout\r", "Reasoning reply done.")
        self.assertRegex(frame, r"Details|Подробности")
        self.assertNotIn("Checked grid columns carefully.", frame)
        # Toggle reasoning via Alt+R (or click Details then Reasoning)
        self.click("Details" if "Details" in frame else "Подробности")
        expanded = self.wait(r"Reasoning|Рассуждения")
        self.click("Reasoning" if "Reasoning" in expanded else "Рассуждения")
        shown = self.wait("Checked grid columns carefully.")
        self.assertIn("Verified layout width.", shown)

        # 2. Non-reasoning model (ChatGPT / plain Gemini) -> no new Details/Reasoning block
        self.new()
        self.srv.scripted_replies = ["Plain non-reasoning reply."]
        plain = self.send("Simple question\r", "Plain non-reasoning reply.")
        self.assertNotRegex(plain, r"Reasoning|Рассуждения")

    def test_multiline_paste_burst_does_not_auto_submit(self):
        before = len(self.srv.requests)
        self.term.write("first pasted line\rsecond pasted line")
        time.sleep(0.35)
        frame = self.term.display()
        self.assertEqual(len(self.srv.requests), before, f"Multiline paste auto-submitted!\n{frame}")
        self.assertIn("first pasted line", frame)
        self.assertIn("second pasted line", frame)

    def test_multiselect_questions_wrapped_and_plan_search_status(self):
        # 1. Multi-select ask_user with long question & option description wraps cleanly and supports Space toggle
        self.srv.scripted_replies = [
            json.dumps({
                "action": "ask_user",
                "questions": [{
                    "title": "Project Modules",
                    "text": "The workspace is currently empty and needs several sections configured before drafting the full specification TAIL_Q_MARKER.",
                    "multi_select": True,
                    "options": [
                        {
                            "label": "Hero Terminal",
                            "description": "Animated terminal preview showing live two-column layout and status badges TAIL_DESC_MARKER."
                        },
                        {"label": "Pricing Matrix"},
                        {"label": "FAQ Block"},
                    ],
                }],
            }),
            "MultiSelectDone",
        ]
        q_frame = self.send("RunMultiQ\r", "TAIL_Q_MARKER")
        self.assertIn("TAIL_DESC_MARKER", q_frame)
        self.assertIn("[ ]", q_frame)
        # Toggle option 1 with Space, move down, toggle option 2 with Space, Enter to Summary, Enter to Confirm
        self.send(" ", r"\[×\]")
        self.send("\x1b[B")
        self.send(" ", r"2\)")
        self.send("\r", r"Review answers|Проверь ответы")
        self.send("\r", "MultiSelectDone")
        tool_reply = self.srv.observed_chats[-1][-1]["content"]
        self.assertIn("Hero Terminal", tool_reply)
        self.assertIn("Pricing Matrix", tool_reply)

        # 2. In /plan mode, /search is available and shows active/disabled provider status
        self.new()
        self.send("/plan\r", "/plan cancel")
        menu = self.send("/search\r", r"●.*Mwmbl")
        self.assertRegex(menu, r"active|активен")
        # Disable web search (digit 9 -> index 8), reopen /search and verify disabled status
        self.send("9", "/plan cancel")
        menu_off = self.send("/search\r", r"○.*(disabled|выключен)")
        self.assertRegex(menu_off, r"off|выключен")
        # Re-enable built-in Mwmbl (digit 2 -> index 1) and verify active status returns
        self.send("2", r"Mwmbl")
        menu_on = self.send("/search\r", r"●.*Mwmbl")
        self.assertRegex(menu_on, r"active|активен")
        self.send("\x1b", "/plan cancel")

        # 3. Wide terminal Focus Studio scales composer width beyond 88 cols and shows /search chip
        self.assertTrue(self.term.exit_cleanly(timeout=10))
        self.term.close()
        self.term = ScenarioTerminal([str(exe)], self.workspace, self.env, (180, 48))
        self.wait(READY_RE)
        self.new()
        wide_frame = self.wait("/search")
        top_border = next(ln for ln in wide_frame.splitlines() if "╭" in ln and "╮" in ln)
        box_w = top_border.index("╮") - top_border.index("╭") + 1
        self.assertGreater(box_w, 100, wide_frame)

    def test_message_actions_fork_and_left_sessions_drawer(self):
        # 1. Two turns in chat -> Up on empty composer opens Message menu for last prompt
        self.srv.scripted_replies = ["FirstReply", "SecondReply", "EditedReply"]
        self.send("FirstPrompt\r", "FirstReply")
        self.send("SecondPrompt\r", "SecondReply")

        menu = self.send("\x1b[A", r"Edit message|Изменить сообщение")
        self.assertRegex(menu, r"Delete message|Удалить сообщение")
        self.assertRegex(menu, r"Fork \(/fork\)|Ответвить \(/fork\)")
        # Open Edit modal (row 0) then Esc -> chat remains completely untouched
        self.send("\r", r"Edit message|Изменить сообщение")
        self.send("\x1b", "SecondReply")
        self.assertEqual(len(self.srv.requests), 2)

        # Open Edit modal via Up -> Enter, modify text, Enter -> truncates & resends
        self.send("\x1b[A", r"Edit message|Изменить сообщение")
        self.send("\r", r"Edit message|Изменить сообщение")
        self.send(" Updated\r", "EditedReply")
        self.assertIn("SecondPrompt Updated", self.term.display())
        self.assertNotIn("SecondReply", self.term.display())
        self.assertEqual(len(self.srv.requests), 3)

        # 2. Right-click on FirstPrompt message in chat -> Fork (/fork) creates new tab with FirstPrompt + FirstReply only
        lines = self.term.display().splitlines()
        rc_row = next(i for i, ln in enumerate(lines, 1) if "▎ FirstPrompt" in ln)
        rc_col = lines[rc_row - 1].index("FirstPrompt") + 1
        self.send(f"\x1b[<2;{rc_col};{rc_row}M\x1b[<2;{rc_col};{rc_row}m", r"Fork \(/fork\)|Ответвить \(/fork\)")
        # Digit 3 selects Fork (/fork)
        forked = self.send("3", r"Forked into a new tab|Создана ветка в новой вкладке")
        self.assertIn("FirstPrompt", forked)
        self.assertIn("FirstReply", forked)
        self.assertNotIn("SecondPrompt Updated", forked)
        self.assertGreaterEqual(forked.splitlines()[0].count("×"), 2, forked)

        # 3. Delete mid-generation stops active turn and truncates prompt + AI reply
        self.hold("CancelMePrompt", "ShouldNeverAppear")
        self.send("\x1b[A", r"Delete message|Удалить сообщение")
        # Digit 2 selects Delete message -> cancels stream and removes CancelMePrompt
        after_del = self.send("2", r"deleted|удалены")
        self.srv.release.set()
        time.sleep(0.25)
        self.assertNotIn("CancelMePrompt", self.term.display())
        self.assertNotIn("ShouldNeverAppear", self.term.display())

        # 4. Left arrow at start (and Ctrl+Left with text) opens left Sessions drawer,
        #    closes right Overview rail, preserves draft, and deletes a session cleanly.
        self.send("KeepMyDraft", "KeepMyDraft")
        # Ctrl+Left (\x1b[1;5D) opens left Sessions drawer even with non-empty text
        drawer = self.send("\x1b[1;5D", "Conversations")
        self.assertNotIn("Workspace", drawer)
        self.assertIn("KeepMyDraft", drawer)
        # Close with Right arrow -> Overview rail returns & draft is preserved
        closed = self.send("\x1b[C", "Workspace")
        self.assertIn("KeepMyDraft", closed)

        # Clear draft and open via plain Left arrow at empty composer, then delete a session
        self.send("\x15")  # Ctrl+U clear draft
        drawer2 = self.send("\x1b[D", "Conversations")
        self.assertNotIn("Workspace", drawer2)
        # Press 'd' to trigger inline delete confirmation, then Enter to confirm
        self.send("d", r"Delete|Удалить")
        self.send("\r", "Conversations")
        # Close drawer with Esc -> Overview rail comes back
        self.send("\x1b", "Workspace")

    def test_live_sessions_reasoning_sent_paste_and_time_context(self):
        # 1. AI receives local time & current session event context in system prompt
        self.srv.scripted_replies = ["TimeAck", "PasteAck"]
        self.send("CheckTimePrompt\r", "TimeAck")
        sys_msg = self.srv.requests[-1]["system"]
        self.assertIn("Current local time:", sys_msg)
        self.assertIn("Current session event: mode=code, turn=1", sys_msg)

        # 2. Sent large paste (`[Pasted ~12 lines]`) expands & collapses inline on click
        big_paste = "\r".join([f"paste_line_{i}_body" for i in range(1, 13)])
        self.term.write(big_paste)
        self.wait(r"Pasted ~12|Вставка · ~12")
        sent = self.send("\r", "PasteAck")
        self.assertRegex(sent, r"Pasted ~12|Вставка · ~12")
        self.assertNotIn("paste_line_6_body", sent)
        self.click("Expand" if "Expand" in sent else "Раскрыть")
        expanded = self.wait("paste_line_6_body")
        self.assertIn("paste_line_1_body", expanded)
        self.assertIn("paste_line_12_body", expanded)
        self.click("Collapse paste" if "Collapse paste" in expanded else "Свернуть вставку")
        collapsed = self.wait(r"Expand|Раскрыть")
        self.assertNotIn("paste_line_6_body", collapsed)

        # 3. Live /sessions drawer opens immediately during active AI generation (no defer)
        self.hold("HoldSessionsPrompt", "HoldSessionsReply")
        drawer = self.send("/sessions\r", "Conversations")
        self.assertNotIn("will open after the reply", drawer)
        self.assertNotIn("После ответа откроется", drawer)
        # Drawer displays animated busy braille mark for the active streaming session
        self.assertRegex(drawer, r"[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]")
        # Close drawer with Esc -> active turn finishes cleanly
        self.send("\x1b", "Workspace")
        self.srv.release.set()
        self.wait("HoldSessionsReply")

        # 4. Opening /reasoning during active turn updates composer label & does not freeze reply
        # Use a fresh tab so the live reply renders at the top of the viewport above the Reasoning modal.
        self.new()
        self.hold("HoldReasonPrompt", "HoldReasonReply")
        rmenu = self.send("/reasoning\r", "Reasoning")
        self.assertIn("high", rmenu)
        # Release server WHILE Reasoning menu is open to confirm non-blocking LiveModalStream
        self.srv.release.set()
        live_behind = self.wait("HoldReasonReply")
        self.assertIn("Reasoning", live_behind)
        self.assertIn("high", live_behind)
        # Click 'high' -> composer bar updates to 'high ▾' and persists across tab switches
        self.click("high")
        after_reason = self.wait("high ▾")
        self.assertIn("HoldReasonReply", after_reason)
        self.new()
        back = self.send("\x1b2", "HoldReasonReply")
        self.assertIn("high ▾", back)

    def test_wait_tool_session_dirs_compact_context_and_ctrl_r_double_click(self):
        # 1. Built-in `wait` tool with live countdown and early Esc interrupt -> AI continues immediately
        self.srv.native_round = [("wait", {"seconds": 30, "reason": "server warmup"})]
        self.srv.scripted_replies = ["native_round", "WaitContinuedDone"]
        self.send("Run wait tool\r", "server warmup")
        # Interrupt wait early with a single Esc (never kills the whole turn)
        done = self.send("\x1b", "WaitContinuedDone")
        self.assertIn("WaitContinuedDone", done)
        tool_result_msg = self.srv.observed_chats[-1][-1]["content"]
        self.assertIn("Wait interrupted by user", tool_result_msg)

        # 2. Ctrl+R expands reasoning (Alt+R does not) and double-click on reasoning body collapses it
        self.new()
        self.srv.scripted_reasoning = ["DoubleClickReasonLine1\nDoubleClickReasonLine2"]
        self.srv.scripted_replies = ["ReasonBlockReply"]
        frame = self.send("Explain reasoning\r", "ReasonBlockReply")
        self.assertNotIn("DoubleClickReasonLine1", frame)
        # Alt+R is unbound (avoids NVIDIA overlay conflict)
        self.send("\x1br")
        time.sleep(0.2)
        self.assertNotIn("DoubleClickReasonLine1", self.term.display())
        # Ctrl+R (\x12) expands reasoning
        expanded = self.send("\x12", "DoubleClickReasonLine1")
        self.assertIn("DoubleClickReasonLine2", expanded)
        # Double-click on reasoning body line collapses it
        lines = expanded.splitlines()
        r_row = next(i for i, ln in enumerate(lines, 1) if "DoubleClickReasonLine1" in ln)
        r_col = lines[r_row - 1].index("DoubleClickReasonLine1") + 2
        click_seq = f"\x1b[<0;{r_col};{r_row}M\x1b[<0;{r_col};{r_row}m"
        self.term.write(click_seq)
        time.sleep(0.06)
        self.term.write(click_seq)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if "DoubleClickReasonLine1" not in self.term.display():
                break
            time.sleep(0.08)
        self.assertNotIn("DoubleClickReasonLine1", self.term.display())

        # 3. Per-session project directory restoration & /sessions "All projects" toggle
        proj_beta = self.workspace.parent / "ProjectBeta"
        proj_beta.mkdir(exist_ok=True)
        orig_name = self.workspace.name
        self.new()
        self.srv.scripted_replies = ["AlphaDone", "BetaDone"]
        self.send("AlphaFolderPrompt\r", "AlphaDone")
        self.assertIn(orig_name, self.term.display())

        self.click("+", top=True)
        self.wait(r"New session|Новая сессия")
        self.send(f"/cd {proj_beta}\r", "ProjectBeta")
        self.send("BetaFolderPrompt\r", "BetaDone")
        self.assertIn("ProjectBeta", self.term.display())
        # Switching back to the Alpha tab restores orig_name in Overview
        alpha_tab = self.send("\x1b[1;3D", "AlphaDone")
        self.assertIn(orig_name, alpha_tab)
        # Switching forward to Beta tab restores ProjectBeta
        beta_tab = self.send("\x1b[1;3C", "BetaDone")
        self.assertIn("ProjectBeta", beta_tab)

        # Open /sessions while in ProjectBeta -> toggle All projects via Tab -> see Alpha session with folder badge
        drawer = self.send("/sessions\r", r"All projects|Все проекты")
        all_drawer = self.send("\t", "AlphaFolde")
        self.assertIn("AlphaFolde", all_drawer)
        self.assertIn("[", all_drawer)
        self.send("\x1b", "ProjectBeta")

        # 4. Context meter drops after /compact and never bounces back to pre-compact measurement
        self.click("+", top=True)
        self.wait(r"New session|Новая сессия")
        self.srv.scripted_usage = [
            {"prompt_tokens": 20_000, "completion_tokens": 400},
            {"prompt_tokens": 22_000, "completion_tokens": 400},
            {"prompt_tokens": 24_000, "completion_tokens": 500},
            {"prompt_tokens": 6_000, "completion_tokens": 200},
        ]
        self.srv.scripted_replies = ["TurnOneOk " + ("a" * 300), "TurnTwoOk " + ("b" * 300), "TurnThreeOk"]
        self.send("BigPromptOne " + ("x" * 200) + "\r", "TurnOneOk")
        self.send("BigPromptTwo " + ("y" * 200) + "\r", "TurnTwoOk")
        before_compact = self.send("BigPromptThree\r", "TurnThreeOk")
        self.assertRegex(before_compact, r"24\.5k|24k|7[0-9]%|8[0-9]%")
        # Compact and verify the Context meter line drops and stays low (no bounce back to 24.5k!)
        self.send("/compact\r", r"Compacted|Context compacted|сжат")
        time.sleep(0.5)
        after_compact = self.term.display()
        ctx_line = next(
            ln
            for ln in reversed(after_compact.splitlines())
            if re.search(r"(?:Context|Контекст)\s+\S+\s*·\s*\d+%", ln)
        )
        self.assertNotIn("24.5k", ctx_line, after_compact)
        self.assertRegex(ctx_line, r"4\.[0-9]k|5\.[0-9]k|1[0-9]%", after_compact)

    def test_identity_live_menus_always_allow_auto_import_and_collapsible_models(self):
        # 1. Identity & plain greeting prompt: own model ID, no "You are KarryCode",
        #    no "You have no tools or live project access", and tools omitted on greeting.
        self.srv.scripted_replies = ["Привет!"]
        self.send("Привет\r", "Привет!")
        greet_req = self.srv.requests[-1]
        self.assertFalse(greet_req["tools"])
        self.assertIn("model: fixture", greet_req["system"])
        self.assertNotIn("You are KarryCode", greet_req["system"])
        self.assertNotIn("You have no tools or live project access", greet_req["system"])

        # 2. Opening MessageMenu mid-generation keeps live reply streaming behind the modal.
        self.new()
        self.hold("HoldMsgMenuPrompt", "HoldMsgMenuReply")
        menu = self.send("\x1b[A", "Edit message")
        self.assertIn("Delete message", menu)
        self.srv.release.set()
        live_behind = self.wait("HoldMsgMenuReply")
        self.assertIn("Edit message", live_behind)
        self.send("\x1b", "HoldMsgMenuReply")

        # 3. Auto-importing all provider models + collapsible provider groups + live RU/EN search.
        self.srv.catalog_models = [
            {"id": "deepseek/deepseek-v4.1-flash-fast", "context_length": 1_000_000},
            {"id": "custom/auto-max-output", "context_length": 128_000},
        ]
        self.send("/provider\r", "Add provider")
        self.send("n", "New provider")
        self.send(
            f"http://127.0.0.1:{self.srv.server_port}/v1\tdemo-key\t\t\x15DemoTwo\r",
            "Load all models from catalog",
        )
        self.send("\r", "imported 2 models")

        models_screen = self.send("/model\r", r"DemoTwo \(2\)")
        self.assertIn("deepseek/deepseek-v4.1-flash-fast", models_screen)
        self.assertIn("custom/auto-max-output", models_screen)
        # Click DemoTwo header -> collapses its models cleanly
        self.click("DemoTwo")
        collapsed = self.wait(r"› DemoTwo \(2\)")
        self.assertNotIn("custom/auto-max-output", collapsed)
        # Live search with flipped Russian layout (`вуузыуул` -> `deepseek`) temporarily expands it
        self.send("/")
        filtered = self.send("вуузыуул", "deepseek-v4.1-flash-fast")
        self.assertNotIn("custom/auto-max-output", filtered)
        # Esc clears search and restores collapsed state; second Esc closes /model
        restored = self.send("\x1b", r"› DemoTwo \(2\)")
        self.assertNotIn("custom/auto-max-output", restored)
        self.send("\x1b", READY_RE)
        # Collapsed state persists across restart
        self.restart()
        persisted = self.send("/model\r", r"› DemoTwo \(2\)")
        self.assertNotIn("custom/auto-max-output", persisted)
        self.send("\x1b", READY_RE)

        # 4. Persistent "Always allow (rm)" for dangerous commands survives restart & shows in /setting.
        self.srv.native_round = [("shell", {"command": "rm -rf tmp_always_demo_1"})]
        self.srv.scripted_replies = ["native_round", "AlwaysFirstDone"]
        prompt_card = self.send("Clean tmp_always_demo_1\r", r"Always allow \(rm\)")
        self.assertIn("Potentially dangerous command", prompt_card)
        first_done = self.send("2", "AlwaysFirstDone")
        self.assertIn("AlwaysFirstDone", first_done)

        self.restart()
        self.srv.native_round = [("shell", {"command": "rm -rf tmp_always_demo_2"})]
        self.srv.scripted_replies = ["native_round", "AlwaysSecondDone"]
        second_done = self.send("Clean tmp_always_demo_2\r", "AlwaysSecondDone")
        self.assertNotIn("Potentially dangerous command", second_done)

        settings_view = self.send("/setting\r", "Always-allowed commands · 1")
        self.assertIn("Always-allowed commands · 1", settings_view)
        self.send("\x1b", READY_RE)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, required=True)
    args, rest = parser.parse_known_args()
    exe = args.exe.resolve(strict=True)
    unittest.main(argv=[__file__, *rest], verbosity=2)
