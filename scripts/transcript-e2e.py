#!/usr/bin/env python3
"""End-to-end check of the transcript read while a turn runs.

Runs a daemon and plays a Claude session through `denrei hook`, as the plugin does, with a
transcript it writes itself. A paired device client (`denrei dev-client`) sends an
instruction; the device gets it as delivered under its command id. While the turn runs, the
session appends assistant text to its transcript and calls no hook: the text reaches the
device anyway. The text the transcript ends with is the final reply, which comes once, from
`Stop`. Last, no turn runs and nothing more is read.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    python3 scripts/transcript-e2e.py daemon/target/debug/denrei

No agent runs. Everything lives in a temporary directory; nothing touches your own denrei,
Claude or Codex setup.
"""

import argparse
import json
import os
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, pair_dev_client, read_until, spawn

DENREI = None  # the denrei binary, set by the command line
SESSION = "3d2e6b1a-5c4f-4e8d-9a7b-1f0e2d3c4b5a"


class Session:
    """A Claude session in `cwd`, played through `denrei hook`, with its transcript."""

    def __init__(self, daemon, sid, cwd):
        self.daemon, self.sid, self.cwd = daemon, sid, cwd
        self.transcript = os.path.join(cwd, "transcript.jsonl")
        with open(self.transcript, "w") as f:
            f.write(json.dumps({"type": "user", "message": {"content": "earlier"}}) + "\n")

    def input(self, fields):
        return {"session_id": self.sid, "cwd": self.cwd, "permission_mode": "default",
                "transcript_path": self.transcript, **fields}

    def hook(self, event, **fields):
        r = subprocess.run([DENREI, "hook", "--agent", "claude", event], env=self.daemon.env,
                           input=json.dumps(self.input(fields)), capture_output=True, text=True,
                           timeout=30)
        assert r.returncode == 0, r.stderr
        return json.loads(r.stdout) if r.stdout.strip() else None

    def waiting(self, event, **fields):
        p = subprocess.Popen([DENREI, "hook", "--agent", "claude", event], env=self.daemon.env,
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        p.stdin.write(json.dumps(self.input(fields)))
        p.stdin.close()
        return p

    def write(self, *records, end=True):
        """Appends records to the transcript, as Claude Code does while it works."""
        with open(self.transcript, "a") as f:
            text = "\n".join(json.dumps(r) for r in records)
            f.write(text + ("\n" if end else ""))


def said(text):
    return {"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}


def thought(text):
    return {"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": text, "signature": "x"}]}}


def tool_use():
    return {"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "npm test"}}]}}


def main(work):
    work = os.path.realpath(work)
    project = os.path.join(work, "project")
    os.makedirs(project)
    daemon = Daemon(DENREI, work)
    client = None
    stop = None
    try:
        print(f"daemon listening on {daemon.addr}")
        env = pair_dev_client(DENREI, daemon, work, "e2e-device")
        print("paired")

        s = Session(daemon, SESSION, project)
        out = s.hook("UserPromptExpansion", command_name="denrei:on", prompt="/denrei:on", prompt_id="p0")
        assert "remote control is now ON" in json.dumps(out), out
        s.hook("UserPromptSubmit", prompt="/denrei:on", prompt_id="p0")
        stop = s.waiting("Stop", stop_hook_active=False, last_assistant_message="Remote control is on.")

        client = spawn([DENREI, "dev-client", "--device", "--addr", daemon.addr, "--history", "0", "--raw"], env)
        read_until(client, lambda l: l.startswith("using "), "the session to be selected")
        seen = []

        def event(line):
            if not line.startswith("{"):
                return None
            msg = json.loads(line)
            if msg.get("s") != f"claude:{SESSION}" or "kind" not in msg:
                return None
            seen.append(msg)
            return msg

        def until(pred, what, seconds=30):
            return json.loads(read_until(client, lambda l: (m := event(l)) is not None and pred(m), what, seconds))

        # The instruction is delivered; the device's message names its command.
        client.stdin.write("fix the failing test\n")
        client.stdin.flush()
        with deadline(30, "the instruction at the Stop hook", stop):
            out = json.loads(stop.stdout.read())
        stop.wait()
        stop = None
        assert out == {"decision": "block", "reason": "[denrei] fix the failing test"}, out
        user = until(lambda m: m["kind"] == "message.user", "the delivered instruction")
        delivered = [m for m in seen if m["kind"] == "prompt.state" and m["state"] == "delivered"]
        assert user["origin"] == "device" and user["text"] == "fix the failing test", user
        assert delivered and user.get("command_id") == delivered[-1]["command_id"], (user, delivered)
        until(lambda m: m["kind"] == "turn.updated" and m["state"] == "running", "the running turn")
        print("the device got its instruction as delivered, under its command id")

        # The agent writes; no hook comes. Thinking isn't mirrored, the text is.
        s.write(thought("the snapshot is stale"), said("The snapshot is stale; updating it."), tool_use())
        started = time.monotonic()
        m = until(lambda m: m["kind"] == "message.assistant", "the text written between hooks", 10)
        assert m == {**m, "final": False, "markdown": "The snapshot is stale; updating it."}, m
        print(f"text written between hooks reached the device in {time.monotonic() - started:.1f} s")

        # A line still being written waits for its newline, and isn't lost.
        s.write(said("Half a line, then the rest."), end=False)
        time.sleep(3.5)
        s.hook("PostToolUse", tool_name="Bash", tool_input={"command": "npm test"}, tool_use_id="toolu_1",
               tool_response={"stdout": "1 failing", "stderr": "", "interrupted": False})
        mark = len(seen)
        until(lambda m: m["kind"] == "tool.finished", "the tool's end")
        assert not [m for m in seen[mark:] if m["kind"] == "message.assistant"], seen[mark:]
        with open(s.transcript, "a") as f:
            f.write("\n")
        s.write(tool_use())
        m = until(lambda m: m["kind"] == "message.assistant", "the text once its line ended", 10)
        assert (m["final"], m["markdown"]) == (False, "Half a line, then the rest."), m
        print("a line still being written was read once it ended")

        # The final reply: written last, then Stop. It comes once, as the final reply.
        s.write(said("All tests pass now."))
        time.sleep(1.6)
        stop = s.waiting("Stop", stop_hook_active=True, last_assistant_message="All tests pass now.")
        until(lambda m: m["kind"] == "message.assistant" and m["final"], "the final reply")
        until(lambda m: m["kind"] == "turn.updated" and m["state"] == "idle", "the idle turn")
        finals = [(x["final"], x["markdown"]) for x in seen
                  if x["kind"] == "message.assistant" and x["markdown"] == "All tests pass now."]
        assert finals == [(True, "All tests pass now.")], finals
        print("the final reply came once, from Stop")

        # No turn runs: what the transcript gets now isn't read until the next hook.
        s.write(said("written while idle"), tool_use())
        time.sleep(4)
        client.stdin.write("/quit\n")
        client.stdin.flush()
        with deadline(20, "the device client to quit", client):
            rest = client.stdout.read()
            assert client.wait() == 0
        client = None
        for line in rest.splitlines():
            m = event(line)
            assert not (m and m["kind"] == "message.assistant"), m
        print("nothing is read while no turn runs")
        stop.kill()
        stop = None
        print("transcript e2e: ok")
    except BaseException:
        print("daemon log (end):\n" + daemon.log_text()[-4000:], file=sys.stderr)
        raise
    finally:
        for p in (client, stop):
            if p is not None:
                p.kill()
        daemon.stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of the transcript read while a turn runs.")
    parser.add_argument("denrei", help="the denrei binary")
    DENREI = os.path.abspath(parser.parse_args().denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-e2e-") as work:
        main(work)
