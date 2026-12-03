#!/usr/bin/env python3
"""Run the dashboard's OpenCode 2 launcher against a local Chat fixture."""

import errno
import fcntl
import http.server
import json
import os
from pathlib import Path
import pty
import select
import shlex
import shutil
import signal
import struct
import subprocess
import tempfile
import termios
import threading
import time


ROOT = Path(__file__).resolve().parents[1]
TOKEN = "inferic-test-key"
ANSWER = "INFERIC_LOCAL_OK"

# Transpile the same command generator the dashboard imports. The Codex
# catalog is irrelevant to OpenCode, but its module supplies shellQuote.
RENDER_LAUNCHER = r"""
const fs = require("node:fs");
const ts = require("./web/node_modules/typescript");
function load(name, deps) {
    const source = fs.readFileSync("web/src/features/dashboard/" + name + ".ts", "utf8");
    const { outputText } = ts.transpileModule(source, {
        compilerOptions: { module: ts.ModuleKind.CommonJS },
    });
    const exports = {};
    new Function("require", "exports", outputText)(
        (specifier) => deps[specifier],
        exports,
    );
    return exports;
}
const codex = load("codexCommand", {
    "../../../../deploy/inferic.models.json": { models: [] },
});
const openCode = load("clientCommands", { "./codexCommand": codex })
    .clientCommands.find(({ id }) => id === "opencode");
process.stdout.write(openCode.command(process.argv[1], process.argv[2], {
    context_window: 131072,
}));
"""


class Fixture(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        if self.headers.get("authorization") != f"Bearer {TOKEN}":
            self.send_error(401)
            return
        request = json.loads(self.rfile.read(int(self.headers["content-length"])))
        if request.get("model") != "inferic" or request.get("stream") is not True:
            self.send_error(400)
            return
        chunk = {
            "id": "chatcmpl-fixture",
            "object": "chat.completion.chunk",
            "created": 42,
            "model": "inferic",
        }
        events = [
            dict(chunk, choices=[{
                "index": 0, "delta": {"role": "assistant", "content": ANSWER},
                "finish_reason": None,
            }]),
            dict(chunk, choices=[{"index": 0, "delta": {}, "finish_reason": "stop"}]),
            dict(chunk, choices=[], usage={
                "prompt_tokens": 8, "completion_tokens": 2, "total_tokens": 10,
            }),
        ]
        data = ("".join(f"data: {json.dumps(event)}\n\n" for event in events) + "data: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def check_terminal(command, work, env):
    master, slave = pty.openpty()
    process = None
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 115, 0, 0))
        process = subprocess.Popen(
            ["/bin/sh", "-c", command], cwd=work, env=env,
            stdin=slave, stdout=slave, stderr=slave, start_new_session=True,
        )
        os.close(slave)
        slave = None
        output = bytearray()
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if not select.select([master], [], [], 0.1)[0]:
                continue
            try:
                data = os.read(master, 65536)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
            if not data:
                break
            output.extend(data)
            if ANSWER.encode() in output:
                return
        raise SystemExit(f"OpenCode did not display the fixture reply: {output[-3000:]!r}")
    finally:
        if process is not None:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait(timeout=5)
        os.close(master)
        if slave is not None:
            os.close(slave)


def main():
    opencode = shutil.which("opencode")
    if not opencode:
        raise SystemExit("Install OpenCode 2 and add opencode to PATH.")
    with tempfile.TemporaryDirectory(prefix="inferic-opencode-") as directory:
        root = Path(directory)
        work = root / "project"
        work.mkdir()
        shim = root / "bin" / "opencode"
        shim.parent.mkdir()
        shim.write_text(f'#!/bin/sh\nexec {shlex.quote(opencode)} "$@" --prompt "Reply with OK."\n')
        shim.chmod(0o700)
        env = {
            "PATH": f"{shim.parent}{os.pathsep}{os.environ['PATH']}",
            "TERM": "xterm-256color",
            "TMPDIR": directory,
            "OPENCODE_DISABLE_MODELS_FETCH": "1",
            "OPENCODE_DISABLE_AUTOUPDATE": "1",
            "NO_PROXY": "127.0.0.1,localhost",
            "HTTP_PROXY": "http://127.0.0.1:1",
            "HTTPS_PROXY": "http://127.0.0.1:1",
            "ALL_PROXY": "http://127.0.0.1:1",
        }
        for folder in ("DATA", "CACHE", "CONFIG", "STATE"):
            env[f"XDG_{folder}_HOME"] = str(root / folder.lower())
        version = subprocess.check_output([opencode, "--version"], env=env, text=True, timeout=10).strip()
        if not version.removeprefix("opencode v").startswith("2."):
            raise SystemExit(f"Expected OpenCode 2, got {version}.")
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                launcher = subprocess.check_output(
                    ["node", "-e", RENDER_LAUNCHER, f"http://127.0.0.1:{server.server_port}/v1", TOKEN],
                    cwd=ROOT, text=True, timeout=10,
                )
                check_terminal(launcher, work, env)
            finally:
                server.shutdown()
                thread.join()
    print(f"{version} full-screen dashboard launch completed a streamed fixture prompt.")


if __name__ == "__main__":
    main()
