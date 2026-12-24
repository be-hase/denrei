#!/usr/bin/env python3
"""End-to-end check of the transcript read while a conversation is open at the Mac.

Runs a daemon with a fake `claude` (fake_agents.py). A paired device client (`denrei
dev-client`) starts a session; then a terminal at the Mac, played by this script, opens its
conversation and writes the transcript. What is said there reaches the device as it is
written: the prompt typed at the Mac, text while the turn runs, a line still being written
only once it ends, and the final reply once. Thinking isn't mirrored. An instruction from the
device meanwhile waits until the conversation is closed at the Mac, after what was written
right before that. Last, nothing more is read once it is closed there.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    python3 scripts/transcript-e2e.py daemon/target/debug/denrei

No real agent runs. Everything lives in a temporary directory; nothing touches your own denrei,
Claude or Codex setup.
"""

import argparse
import json
import os
import sys
import tempfile
import time

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, pair_dev_client, read_until, spawn
from fake_agents import (open_at_mac, owned_gone, records, said, said_by_user, use_fakes, wait_for,
                         write_transcript)

DENREI = None  # the denrei binary, set by the command line


def thought(text):
    return {"type": "assistant", "message": {"role": "assistant", "content": [
        {"type": "thinking", "thinking": text, "signature": "x"}]}}


def tool_use():
    return {"type": "assistant", "message": {"role": "assistant", "stop_reason": "tool_use", "content": [
        {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "npm test"}}]}}


def main(work):
    work = os.path.realpath(work)
    project = os.path.join(work, "project")
    os.makedirs(project)
    config, log = use_fakes(work, project, work)
    daemon = Daemon(DENREI, work, config)
    client = None
    close = None
    try:
        print(f"daemon listening on {daemon.addr}")
        env = pair_dev_client(DENREI, daemon, work, "e2e-device")
        print("paired")
        client = spawn([DENREI, "dev-client", "--device", "--addr", daemon.addr, "--history", "0", "--raw"], env)
        read_until(client, lambda l: "/help for commands" in l, "the welcome")
        seen = []

        def send(line):
            client.stdin.write(line + "\n")
            client.stdin.flush()

        def event(line):
            if not line.startswith("{"):
                return None
            msg = json.loads(line)
            if "kind" not in msg:
                return None
            seen.append(msg)
            return msg

        def until(pred, what, seconds=30):
            return json.loads(read_until(client, lambda l: (m := event(l)) is not None and pred(m), what, seconds))

        def text(m):
            return m["kind"] == "message.assistant"

        send(f"/launch claude {project} fix the failing test")
        session = until(lambda m: m["kind"] == "launch.updated" and m["state"] == "bound", "the session")["session"]
        until(lambda m: text(m) and m["markdown"] == "done: fix the failing test", "the first reply")
        until(lambda m: m["kind"] == "turn.updated" and m["state"] == "idle", "the end of the first turn")
        send(f"/use {session}")
        uuid = session.split(":", 1)[1]

        # Opened at the Mac: the daemon lets go of the conversation.
        close = open_at_mac(uuid, project)
        until(lambda m: m["kind"] == "session.updated" and (m.get("launch") or {}).get("held") == "mac",
              "the conversation open at the Mac")
        print("the conversation is open at the Mac")

        # A turn there. Thinking isn't mirrored, the text is.
        write_transcript(uuid, said_by_user("why does it fail?"))
        m = until(lambda m: m["kind"] == "message.user", "the prompt typed at the Mac", 10)
        assert (m["origin"], m["text"]) == ("pc", "why does it fail?"), m
        started = time.monotonic()
        write_transcript(uuid, thought("the snapshot is stale"), said("The snapshot is stale; updating it."), tool_use())
        m = until(text, "the text written during the turn", 10)
        assert (m["final"], m["markdown"]) == (False, "The snapshot is stale; updating it."), m
        print(f"text written at the Mac reached the device in {time.monotonic() - started:.1f} s")

        # A line still being written waits for its line end, and isn't lost.
        half = len(seen)
        write_transcript(uuid, said("Half a line, then the rest."), end=False)
        time.sleep(3.5)
        send("and update the docs")
        until(lambda m: m["kind"] == "prompt.state" and m["state"] == "queued", "the instruction that waits")
        assert not [m for m in seen[half:] if text(m)], seen[half:]
        write_transcript(uuid)
        m = until(text, "the text once its line ended", 10)
        assert (m["final"], m["markdown"]) == (False, "Half a line, then the rest."), m
        print("a line still being written was read once it ended")

        # The final reply, written right before the conversation is closed there: it comes
        # once, and before the reply to the instruction that waited.
        assert not [r for r in records(log) if r.get("delivered") == "and update the docs"]
        write_transcript(uuid, said("All tests pass now.", end=True))
        close()
        until(lambda m: text(m) and m["markdown"] == "done: and update the docs", "the reply to what waited")
        finals = [(m["final"], m["markdown"]) for m in seen[half:] if text(m)]
        assert finals == [(False, "Half a line, then the rest."), (True, "All tests pass now."),
                          (True, "done: and update the docs")], finals
        wait_for(log, lambda r: r.get("delivered") == "and update the docs", "the instruction that waited")
        print("the final reply came once, and the instruction that waited was delivered after it")

        until(lambda m: m["kind"] == "turn.updated" and m["state"] == "idle", "the end of the turn")
        # Another conversation, which only the Mac has, opened to be read: it stays open there, what
        # was said in it shows, and what is said next.
        other = "5e1f7a2c-9d0b-4c3e-8f6a-1b2c3d4e5f60"
        projects = os.path.join(os.environ["CLAUDE_CONFIG_DIR"], "projects")
        [home] = [d for d in os.listdir(projects) if os.path.exists(os.path.join(projects, d, f"{uuid}.jsonl"))]
        open(os.path.join(projects, home, f"{other}.jsonl"), "w").close()
        write_transcript(other, {**said_by_user("tidy the docs"), "cwd": project}, said("Reading them."))
        close_other = open_at_mac(other, project, status="busy")
        send(f"/resume claude {project} {other} read=yes")
        until(lambda m: m["kind"] == "message.user" and m["text"] == "tidy the docs", "what was said before", 20)
        m = until(text, "the words so far", 10)
        assert (m["final"], m["markdown"]) == (False, "Reading them."), m
        write_transcript(other, said("The docs are tidy.", end=True))
        m = until(text, "the reply that came after", 10)
        assert (m["final"], m["markdown"]) == (True, "The docs are tidy."), m
        assert close_other.holder.poll() is None, "it was closed at the Mac"
        close_other()
        print("a conversation open at the Mac was opened to be read, and stayed open there")

        # Closed at the Mac: what the transcript gets now isn't read.
        write_transcript(uuid, said("written while it isn't open there"), tool_use())
        time.sleep(4)
        send("/quit")
        with deadline(20, "the device client to quit", client):
            rest = client.stdout.read()
            assert client.wait() == 0
        client = None
        for line in rest.splitlines():
            m = event(line)
            assert not (m and text(m)), m
        print("nothing is read once it is closed at the Mac")
        print("transcript e2e: ok")
    except BaseException:
        print("fake agents:\n" + "".join(json.dumps(r) + "\n" for r in records(log)), file=sys.stderr)
        print("daemon log (end):\n" + daemon.log_text()[-4000:], file=sys.stderr)
        raise
    finally:
        if client is not None:
            client.kill()
        if close is not None:
            close()
        daemon.stop()
        owned_gone()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of the transcript read while a conversation is open at the Mac.")
    parser.add_argument("denrei", help="the denrei binary")
    DENREI = os.path.abspath(parser.parse_args().denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-e2e-") as work:
        main(work)
