"""Release CLI and PTY smoke tests for the unified plugin manager.

Set KARRY_TEST_CONTEXT_MODE to an unmodified local 2.2.22 folder.
All CLI state is temporary. Model requests go to a loopback fixture.
"""
import argparse
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import threading
import time
from contextlib import contextmanager

from tui_scenarios import READY_RE, ScenarioHandler, ScenarioServer, ScenarioTerminal, seed_profile


class Inspector(ScenarioHandler):
    def do_POST(self):
        data = self.rfile.read(int(self.headers["Content-Length"]))
        self.server.plugin_payload = json.loads(data)
        self.rfile = io.BytesIO(data)
        super().do_POST()
        self.close_connection = True


def check_npm(cli, server, env, tmp):
    name = "karrycode-synthetic-tools"
    manifest = {
        "name": name, "version": "1.2.3", "type": "module",
        "exports": {"./server": "./server.js"},
        "scripts": {"postinstall": 'node -e "process.exit(42)"'},
    }
    files = {
        "package.json": json.dumps(manifest),
        "server.js": 'export default async()=>({tool:{ping:{args:{},execute:async()=> "pong"}}})',
    }
    archive = io.BytesIO()
    with tarfile.open(fileobj=archive, mode="w:gz") as package:
        for path, content in files.items():
            entry = tarfile.TarInfo("package/" + path)
            data = content.encode()
            entry.size = len(data)
            package.addfile(entry, io.BytesIO(data))

    tarball = archive.getvalue()
    registry = f"http://127.0.0.1:{server.server_port}"
    integrity = base64.b64encode(hashlib.sha512(tarball).digest()).decode()
    manifest["dist"] = {"tarball": registry + "/pkg.tgz", "integrity": "sha512-" + integrity}
    requested = set()

    class Registry(ScenarioHandler):
        def do_GET(self):
            requested.add(self.path)
            self.close_connection = True
            if self.path == "/" + name:
                self._json(200, {
                    "name": name, "versions": {"1.2.3": manifest}, "dist-tags": {"latest": "1.2.3"},
                })
            elif self.path == "/pkg.tgz":
                self.send_response(200)
                self.send_header("Content-Length", str(len(tarball)))
                self.end_headers()
                self.wfile.write(tarball)
            else:
                self.send_error(404)

    server.RequestHandlerClass = Registry
    home = Path(env.get("USERPROFILE") or env["HOME"]).resolve()
    assert home.is_relative_to(tmp.resolve())
    env["HOME"] = str(home)
    (home / ".npmrc").write_text(
        f"registry={registry}/\nfetch-retries=0\nupdate-notifier=false\n", encoding="utf-8"
    )
    cli("add", name + "@1.2.3")
    assert {"/" + name, "/pkg.tgz"} <= requested
    assert "ping" in cli("check", name) and "1.2.3" in cli("list")
    cli("remove", name)
    print("Pinned npm install from a loopback registry with postinstall disabled passed")


def run(exe: Path, context_mode: Path, tmp: Path, server: ScenarioServer):
    workspace, env = seed_profile(exe, tmp, f"http://127.0.0.1:{server.server_port}")

    def cli(*args):
        process = subprocess.run(
            [exe, "plugin", *args, "--yes"], env=env, cwd=workspace, capture_output=True,
            encoding="utf-8", timeout=60, check=False,
        )
        assert process.returncode == 0, (args[0], process.returncode, process.stderr)
        return process.stdout

    @contextmanager
    def terminal(*flags):
        term = ScenarioTerminal([str(exe), *flags], workspace, env, (120, 32))

        def keys(sequence, pattern=None):
            term.write(sequence)
            time.sleep(0.18)
            if pattern:
                term.wait(pattern, seconds=25)

        try:
            term.wait(READY_RE)
            yield keys
            assert term.exit_cleanly()
        finally:
            term.close()

    native = workspace / "words"
    (native / "skills/count").mkdir(parents=True)
    (native / "skills/count/SKILL.md").write_text("---\nname: count\n---\nCount words.", encoding="utf-8")

    def version(v):
        (native / "extension.toml").write_text(f"format=1\nid='words'\nversion='{v}'\n", encoding="utf-8")

    version("1.0.0")
    cli("add", "words")
    assert "1.0.0" in cli("list")
    version("2.0.0")
    with terminal() as keys:
        keys("/plugins\r", r"words.*1\.0\.0")
        keys("\r", "Roll back")
        keys("\x1b[B" * 3 + "\r", r"2\.0\.0")
        keys("\r", "update words")
        keys("\x1b")
        keys("/plugins\r", r"words.*2\.0\.0")
        keys("\x1b")
    assert "2.0.0" in cli("list")
    cli("rollback", "words")
    assert "1.0.0" in cli("list")
    cli("remove", "words")
    print("Native update via /plugins, reload and rollback passed")

    (workspace / "opencode.jsonc").write_text(
        '{"plugin": ["./local.js", "./never-selected.js",],}', encoding="utf-8"
    )
    (workspace / "local.js").write_text(
        'export default async()=>({tool:{ping:{args:{},execute:async()=> "pong"}}})', encoding="utf-8"
    )
    with terminal() as keys:
        keys("/plugins\r", "Import from OpenCode")
        keys("\x1b[B\r", "never-selected.js")
        keys("\r", "Scope")
        keys("\r", "SHA-256")
        keys("\r")
        # Host startup and approval persistence precede the next command.
        time.sleep(2)
        keys("/tools\r", "ext_oc_local_ping")
        keys("\x1b")
    listing = cli("list")
    assert "local" in listing and "never-selected" not in listing, listing
    assert "ext_oc_local_ping" in cli("check", "local")
    cli("remove", "local")
    print("Selected JS import via /plugins and /tools listing passed")

    echo = workspace / "echo.ts"
    for name in ("first", "second"):
        echo.write_text(
            "export default async()=>({tool:{" + name + ":{args:{},execute:async()=> 'ok'}}})",
            encoding="utf-8",
        )
        if name == "first":
            cli("add", "echo.ts")
        else:
            cli("update", "echo", "echo.ts")
        assert name in cli("check", "echo")
    cli("rollback", "echo")
    assert "first" in cli("check", "echo")
    cli("remove", "echo")
    print("Local TypeScript update and rollback passed")

    cli("add", str(context_mode))
    assert "context-mode" in cli("list")
    assert "ctx_index" in cli("check", "context-mode")
    cli("disable", "context-mode")
    cli("enable", "context-mode")
    server.RequestHandlerClass = Inspector
    for safe in (False, True):
        server.requests.clear()
        server.plugin_payload = {}
        server.scripted_replies = ["FixtureDone"]
        flags = ["--safe"] if safe else []
        with terminal(*flags) as keys:
            if not safe:
                keys("/plugins\r", "context-mode")
                keys("\x1b", READY_RE)
            keys("What tools are available?\r", "FixtureDone")
            assert server.requests
            assert bool(server.requests[-1].get("tools")) == (not safe)
            assert ("ctx_index" in json.dumps(server.plugin_payload.get("tools"))) == (not safe)
            assert ("ctx_execute" in json.dumps(server.plugin_payload["messages"])) == (not safe)
    cli("remove", "context-mode")
    assert "context-mode" not in cli("list")
    print("Original package tools, context injection, recovery and removal passed")
    check_npm(cli, server, env, tmp)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", required=True, type=Path)
    args = parser.parse_args()
    package = os.environ.get("KARRY_TEST_CONTEXT_MODE")
    if not package or not Path(package).is_dir():
        parser.error("Set KARRY_TEST_CONTEXT_MODE to the context-mode 2.2.22 directory")
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp, ScenarioServer() as fixture:
        threading.Thread(target=fixture.serve_forever, daemon=True).start()
        try:
            run(args.exe.resolve(), Path(package).resolve(), Path(temp), fixture)
        finally:
            fixture.shutdown()
