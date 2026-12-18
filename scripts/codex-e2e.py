#!/usr/bin/env python3
"""End-to-end check of the Codex plugin against a real `codex exec`.

Installs the plugin from this repository into a temporary CODEX_HOME, trusts its hooks, runs
a daemon, and starts `codex exec '$denrei:on'` in a temporary project with the workspace-write
sandbox. A development client on the daemon's control socket then sends an instruction,
which reaches Codex through the waiting Stop hook, watches the apply_patch it causes, and
turns rc off, which ends the run.

This calls the model (a few requests, on your Codex account), so it runs only with
DENREI_CODEX_E2E=1:

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    DENREI_CODEX_E2E=1 python3 scripts/codex-e2e.py daemon/target/debug/denrei

Your own Codex setup is untouched: only the login (auth.json) is copied from CODEX_HOME, or
~/.codex, into the temporary one, and deleted again as soon as Codex exits. Codex runs with an
allowlisted environment whose Codex locations all point into the temporary directory.
"""

import argparse
import contextlib
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, read_until, require_dev_client, spawn

parser = argparse.ArgumentParser(description="End-to-end check of the Codex plugin.")
parser.add_argument("denrei", help="the denrei binary")
parser.add_argument("--codex", default="codex", help="the codex binary")
ARGS = parser.parse_args()
DENREI = os.path.abspath(ARGS.denrei)
require_dev_client(DENREI)
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
INSTRUCTION = ("Create a file named hello.txt containing the line hi, using apply_patch. "
               "Then reply with the single word done.")


# What Codex children get from this environment; everything else, CODEX_* locations included,
# is left out.
PASSED = ("PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "LANG", "TERM", "HTTP_PROXY",
          "HTTPS_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "no_proxy", "SSL_CERT_FILE")


def codex_env(home, **extra):
    env = {k: v for k, v in os.environ.items() if k in PASSED or k.startswith("LC_")}
    env.update(CODEX_HOME=home, CODEX_SQLITE_HOME=home, **extra)
    return env


def app_server(env, calls):
    """Runs JSON-RPC `calls` against `codex app-server` and returns their results."""
    proc = subprocess.Popen([ARGS.codex, "app-server"], env=env, stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)

    def send(msg):
        proc.stdin.write(json.dumps(msg) + "\n")
        proc.stdin.flush()

    def call(i, method, params):
        send({"jsonrpc": "2.0", "id": i, "method": method, "params": params})
        while True:
            line = proc.stdout.readline()
            if not line:
                raise SystemExit(f"codex app-server ended before answering {method}")
            m = json.loads(line)
            if m.get("id") == i:
                if "error" in m:
                    raise SystemExit(f"{method}: {m['error']}")
                return m["result"]

    try:
        with deadline(60, "codex app-server", proc):
            call(0, "initialize", {"clientInfo": {"name": "denrei-e2e", "version": "0"}, "capabilities": None})
            send({"jsonrpc": "2.0", "method": "initialized"})
            return [call(i, m, p) for i, (m, p) in enumerate(calls, 1)]
    finally:
        proc.kill()
        proc.wait()


def setup_codex(home, project):
    os.makedirs(home)
    source = os.environ.get("CODEX_HOME") or os.path.expanduser("~/.codex")
    auth = os.path.join(source, "auth.json")
    if not os.path.exists(auth):
        raise SystemExit(f"no Codex login at {auth}; log in with `codex login` first")
    shutil.copy(auth, os.path.join(home, "auth.json"))
    os.chmod(os.path.join(home, "auth.json"), 0o600)
    with open(os.path.join(home, "config.toml"), "w") as f:
        f.write('approval_policy = "on-request"\nsandbox_mode = "workspace-write"\n')
    env = codex_env(home)
    for args in (["plugin", "marketplace", "add", REPO], ["plugin", "add", "denrei@denrei"]):
        r = subprocess.run([ARGS.codex] + args, env=env, capture_output=True, text=True,
                           stdin=subprocess.DEVNULL, timeout=120)
        assert r.returncode == 0, (args, r.stdout, r.stderr)
    # What a person does with /hooks: trust the plugin's hooks as they are.
    listed = app_server(env, [("hooks/list", {"cwds": [project]})])[0]
    hooks = [h for h in listed["data"][0]["hooks"] if (h.get("pluginId") or "").startswith("denrei@")]
    assert hooks, listed
    state = {h["key"]: {"trusted_hash": h["currentHash"]} for h in hooks}
    edit = {"keyPath": "hooks.state", "value": state, "mergeStrategy": "upsert"}
    app_server(env, [("config/batchWrite", {"edits": [edit]})])
    print(f"installed the plugin and trusted its {len(hooks)} hooks")


def events(client, until, what, seconds=300):
    """Reads the client's raw events until `until(event)` holds, and returns that event."""
    with deadline(seconds, what, client):
        while True:
            line = client.stdout.readline()
            if not line:
                raise SystemExit(f"the client ended before {what}")
            try:
                ev = json.loads(line)
            except ValueError:
                continue
            if until(ev):
                return ev


def main(work):
    project = os.path.join(work, "project")
    os.makedirs(project)
    home = os.path.join(work, "codex-home")
    daemon = client = codex = None
    try:
        setup_codex(home, project)
        daemon = Daemon(DENREI, work)
        client = spawn([DENREI, "dev-client", "--raw", "--history", "0"], daemon.env)
        # Connected before Codex starts, so the session's events reach it live.
        read_until(client, lambda l: l.startswith("connected to"), "the client to connect", 30)
        env = codex_env(home, DENREI_BIN=DENREI, DENREI_HOME=daemon.env["DENREI_HOME"],
                        DENREI_CONTROL_SOCK=daemon.socket)
        log = open(os.path.join(work, "codex.log"), "w")
        codex = subprocess.Popen(
            [ARGS.codex, "exec", "--skip-git-repo-check", "-s", "workspace-write", "-C", project, "$denrei:on"],
            env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log)

        ev = events(client, lambda e: e.get("kind") == "session.connected", "rc on")
        sid = ev["s"]
        assert sid.startswith("codex:"), sid
        print(f"rc on for {sid}")
        # The client takes typed text for the session it has selected.
        read_until(client, lambda l: l.startswith("using "), "the client to select the session", 60)
        client.stdin.write(INSTRUCTION + "\n")
        client.stdin.flush()

        ours = lambda e: e.get("s") == sid
        state = lambda want: lambda e: ours(e) and e.get("kind") == "prompt.state" and e.get("state") == want
        events(client, state("sent"), "the instruction to be sent")
        events(client, state("delivered"), "Codex to go on with the instruction")
        print("the instruction was sent through the Stop hook, and Codex went on with it")
        ev = events(client, lambda e: ours(e) and e.get("kind") == "tool.started" and e.get("name") == "apply_patch",
                    "the apply_patch")
        assert "hello.txt" in (ev.get("diff") or ""), ev
        call = ev.get("tool_use_id")
        assert call, ev
        print("its patch came back as a diff")
        ev = events(client, lambda e: ours(e) and e.get("kind") == "tool.finished" and e.get("tool_use_id") == call,
                    "the patch's result")
        assert ev.get("ok") is True, ev
        ev = events(client, lambda e: ours(e) and e.get("kind") == "message.assistant" and e.get("final"),
                    "the reply")
        assert ev["markdown"].strip().strip(".").lower() == "done", ev
        with open(os.path.join(project, "hello.txt")) as f:
            assert f.read().strip() == "hi"
        print("the reply was mirrored, and hello.txt exists")

        client.stdin.write("/off\n")
        client.stdin.flush()
        events(client, lambda e: ours(e) and e.get("kind") == "session.disconnected", "rc off")
        assert codex.wait(timeout=120) == 0, open(os.path.join(work, "codex.log")).read()
        print("rc off released the wait, and codex exec ended")
        client.stdin.write("/quit\n")
        client.stdin.flush()
        client.wait(timeout=30)
    finally:
        for proc in (codex, client):
            if proc is not None and proc.poll() is None:
                proc.kill()
                proc.wait()
        # The login copy goes as soon as Codex is done with it.
        with contextlib.suppress(FileNotFoundError):
            os.remove(os.path.join(home, "auth.json"))
        if daemon is not None:
            daemon.stop()


if __name__ == "__main__":
    if os.environ.get("DENREI_CODEX_E2E") != "1":
        print("skipped: set DENREI_CODEX_E2E=1 to run it (it calls the model)")
        sys.exit(0)
    # A termination unwinds like an error, so the temporary directory (with the login copy)
    # is removed.
    def stop(signum, _frame):
        raise SystemExit(f"stopped by signal {signum}")
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, stop)
    with tempfile.TemporaryDirectory(prefix="denrei-codex-e2e-") as work:
        main(work)
    print("ok")
