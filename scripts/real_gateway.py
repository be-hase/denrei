"""The gateway Worker itself, run locally for the end-to-end scripts.

`LocalWorker` runs gateway/scripts/local-worker.mjs, which builds the Worker and runs it in
workerd through Miniflare, with a LIMIT_KEY made for the run. `url` is the Worker's
address.

Needs Node.js and the gateway's packages (`npm ci` in gateway/).
"""

import json
import os
import queue
import signal
import subprocess
import threading

GATEWAY_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "gateway")
STARTUP = 180  # seconds for the build and the Worker to come up


class LocalWorker:
    """The gateway Worker on this machine."""

    def __init__(self):
        self.proc = None
        self._stderr = []
        try:
            self._start()
        except BaseException:
            self.close()
            raise

    def _start(self):
        if not os.path.isdir(os.path.join(GATEWAY_DIR, "node_modules")):
            raise SystemExit("the gateway's packages are missing: run `npm ci` in gateway/")
        self.proc = subprocess.Popen(
            ["node", os.path.join("scripts", "local-worker.mjs")],
            cwd=GATEWAY_DIR, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            start_new_session=True)
        threading.Thread(target=self._drain_stderr, daemon=True).start()
        lines = queue.Queue()
        threading.Thread(target=lambda: lines.put(self.proc.stdout.readline()), daemon=True).start()
        try:
            line = lines.get(timeout=STARTUP)
        except queue.Empty:
            line = ""
        if not line:
            raise SystemExit("the local Worker didn't start:\n" + "".join(self._stderr[-40:]))
        self.url = json.loads(line)["url"]

    def _drain_stderr(self):
        for line in self.proc.stderr:
            self._stderr.append(line)

    def close(self):
        if self.proc is not None and self.proc.poll() is None:
            self.proc.stdin.close()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                os.killpg(self.proc.pid, signal.SIGKILL)
                self.proc.wait(timeout=10)
