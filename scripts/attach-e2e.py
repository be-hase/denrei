#!/usr/bin/env python3
"""End-to-end check of images: a device's uploads and the agent's images.

Runs a daemon and plays a Claude session through `denrei hook`, as the plugin does. A paired
device client (`denrei dev-client`) uploads a PNG and sends it with an instruction; the
session's Stop hook gets the instruction with the image's path, the session's Read of that
path is allowed while another session's is refused, an image the session reads from its
project reaches the device as a smaller JPEG, and the device fetches it and checks it; an
image in a tool's result reaches it too. An upload not sent is discarded. Last, the device
asks for the project's words for speech recognition.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    python3 scripts/attach-e2e.py daemon/target/debug/denrei

No agent runs. Everything lives in a temporary directory; nothing touches your own denrei,
Claude or Codex setup.
"""

import argparse
import base64
import json
import os
import re
import stat
import struct
import subprocess
import sys
import tempfile
import zlib

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, pair_dev_client, read_until, spawn

DENREI = None  # the denrei binary, set by the command line
SESSION = "6f0c2c4e-1f4a-4d65-9a43-7c1d1e0e2b11"
OTHER = "0b9f5d1a-7d55-4c3e-8a1e-3f6f8f0e4c22"


def png(path, width, height):
    """Writes an RGB PNG of a gradient."""
    rows = b"".join(b"\0" + bytes(v for x in range(width)
                                   for v in (x * 255 // width, y * 255 // height, 128))
                    for y in range(height))
    def chunk(kind, data):
        return (struct.pack(">I", len(data)) + kind + data
                + struct.pack(">I", zlib.crc32(kind + data) & 0xffffffff))
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n"
                + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
                + chunk(b"IDAT", zlib.compress(rows))
                + chunk(b"IEND", b""))


def git(repo, *args):
    subprocess.run(["git", "-C", repo, "-c", "user.name=e2e", "-c", "user.email=e2e@example.com",
                    *args], check=True, capture_output=True)


class Session:
    """A Claude session in `cwd`, played through `denrei hook`."""

    def __init__(self, daemon, sid, cwd):
        self.daemon, self.sid, self.cwd = daemon, sid, cwd

    def input(self, fields):
        return {"session_id": self.sid, "cwd": self.cwd, "permission_mode": "default",
                "transcript_path": os.path.join(self.cwd, ".transcript.jsonl"), **fields}

    def hook(self, event, **fields):
        """A hook answered at once: its output, if any."""
        r = subprocess.run([DENREI, "hook", "--agent", "claude", event], env=self.daemon.env,
                           input=json.dumps(self.input(fields)), capture_output=True, text=True,
                           timeout=30)
        assert r.returncode == 0, r.stderr
        return json.loads(r.stdout) if r.stdout.strip() else None

    def waiting(self, event, **fields):
        """A hook that waits (Stop): the process, its input written."""
        p = subprocess.Popen([DENREI, "hook", "--agent", "claude", event], env=self.daemon.env,
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        p.stdin.write(json.dumps(self.input(fields)))
        p.stdin.close()
        return p

    def decision(self, out):
        assert out is not None, "no decision"
        return out["hookSpecificOutput"]["permissionDecision"]


def main(work):
    work = os.path.realpath(work)
    project = os.path.join(work, "project")
    os.makedirs(project)
    with open(os.path.join(project, "render_chart.py"), "w") as f:
        f.write("def render_chart():\n    pass\n")
    git(project, "init", "-q")
    git(project, "checkout", "-q", "-b", "chart-colors")
    git(project, "add", ".")
    git(project, "commit", "-q", "-m", "start")
    png(os.path.join(project, "screen.png"), 2000, 1000)
    upload = os.path.join(work, "photo.png")
    png(upload, 64, 48)

    daemon = Daemon(DENREI, work)
    client = None
    stop = None
    try:
        print(f"daemon listening on {daemon.addr}")
        env = pair_dev_client(DENREI, daemon, work, "e2e-device")
        print("paired")

        # A session at the PC turns rc on; its Stop waits for the device.
        s = Session(daemon, SESSION, project)
        out = s.hook("UserPromptExpansion", command_name="denrei:on", prompt="/denrei:on", prompt_id="p0")
        assert "remote control is now ON" in json.dumps(out), out
        s.hook("UserPromptSubmit", prompt="/denrei:on", prompt_id="p0")
        stop = s.waiting("Stop", stop_hook_active=False, last_assistant_message="Remote control is on.")

        client = spawn([DENREI, "dev-client", "--device", "--addr", daemon.addr, "--history", "0"], env)
        read_until(client, lambda l: l.startswith("using "), "the session to be selected")

        def send(line):
            client.stdin.write(line + "\n")
            client.stdin.flush()

        def until(pred, what, seconds=30):
            return read_until(client, pred, what, seconds)

        # Upload, then an instruction with the image.
        send(f"/attach {upload}")
        line = until(lambda l: l.startswith("  attached image ") or "failed" in l, "the upload")
        m = re.match(r"  attached image ([a-z2-7]{16}) \(image/png, 64x48, (\d+) bytes\)", line)
        assert m and int(m.group(2)) == os.path.getsize(upload), line
        upload_id = m.group(1)
        print("the device uploaded a PNG")
        send("what is in this photo?")
        with deadline(30, "the instruction at the Stop hook", stop):
            out = json.loads(stop.stdout.read())
        stop.wait()
        stop = None
        assert out["decision"] == "block", out
        reason = out["reason"]
        head, block = reason.split("\n\n", 1)
        assert head == "[denrei] what is in this photo?", reason
        lines = block.splitlines()
        assert lines[0] == "[denrei] Attached images (view them before answering):", reason
        path = lines[1].removeprefix("- ")
        assert len(lines) == 2 and os.path.basename(path) == f"{upload_id}.png", reason
        with open(path, "rb") as f, open(upload, "rb") as g:
            assert f.read() == g.read()
        until(lambda l: l.startswith(f"  image {upload_id} "), "the instruction's image on the device")
        attachments = os.path.dirname(path)
        assert stat.S_IMODE(os.stat(attachments).st_mode) == 0o700
        assert stat.S_IMODE(os.stat(path).st_mode) == 0o600
        print("the session got the instruction with the image's path")

        # The session's Read of it is allowed; another session's isn't, nor a stray file.
        read = {"tool_name": "Read", "tool_input": {"file_path": path}}
        out = s.hook("PreToolUse", tool_use_id="t1", **read)
        assert s.decision(out) == "allow", out
        assert out["hookSpecificOutput"]["updatedInput"] == {"file_path": path}, out
        s.hook("PostToolUse", tool_use_id="t1", tool_response={"type": "image"}, **read)
        until(lambda l: f"]   image {upload_id} " in l, "its own image on the tool's result")
        other = Session(daemon, OTHER, project)
        assert other.decision(other.hook("PreToolUse", tool_use_id="o1", **read)) == "deny"
        # Through another spelling of the directory, of a file denrei didn't store.
        with open(os.path.join(attachments, "stray.png"), "wb") as f:
            f.write(b"not an image")
        stray = os.path.join(attachments, "..", "attachments", "stray.png")
        assert s.decision(s.hook("PreToolUse", tool_use_id="t9",
                                 tool_name="Read", tool_input={"file_path": stray})) == "deny"
        print("the session's Read of its image is allowed, another session's is refused")

        # An image the session reads from its project reaches the device, smaller.
        shot = {"tool_name": "Read", "tool_input": {"file_path": "screen.png"}}
        assert s.hook("PreToolUse", tool_use_id="t2", **shot) is None
        s.hook("PostToolUse", tool_use_id="t2", tool_response={"type": "image"}, **shot)
        line = until(lambda l: "]   image " in l and "image/jpeg" in l, "the agent's image")
        m = re.search(r"]   image ([a-z2-7]{16}) \(image/jpeg, 1024x512, (\d+) bytes\)", line)
        assert m, line
        agent_id = m.group(1)
        saved = os.path.join(work, "fetched.jpg")
        send(f"/image {agent_id} {saved}")
        line = until(lambda l: l.startswith("  saved ") or "failed" in l, "the fetch")
        assert line.startswith(f"  saved {saved} (image/jpeg, {m.group(2)} bytes"), line
        with open(saved, "rb") as f:
            assert f.read(3) == b"\xff\xd8\xff"
        print("the agent's image reached the device as a 1024-pixel JPEG")
        # The same image again is the same one.
        s.hook("PreToolUse", tool_use_id="t3", **shot)
        s.hook("PostToolUse", tool_use_id="t3", tool_response={"type": "image"}, **shot)
        until(lambda l: f"]   image {agent_id} " in l, "the same image again")
        # An image in a tool's result (as MCP tools give it) too.
        small = os.path.join(work, "small.png")
        png(small, 300, 200)
        with open(small, "rb") as f:
            block = {"type": "image", "mimeType": "image/png", "data": base64.b64encode(f.read()).decode()}
        mcp = {"tool_name": "mcp__browser__screenshot", "tool_input": {}}
        s.hook("PreToolUse", tool_use_id="t4", **mcp)
        s.hook("PostToolUse", tool_use_id="t4", tool_response=[{"type": "text", "text": "taken"}, block], **mcp)
        until(lambda l: "]   image " in l and "image/jpeg, 300x200" in l, "the tool result's image")
        print("an image in a tool's result reached the device")
        send(f"/image zzzzzzzzzzzzzzzz {saved}")
        until(lambda l: "fetching zzzzzzzzzzzzzzzz failed" in l and "not_found" in l, "an unknown image refused")

        # An upload not sent is discarded: its file goes; one already sent stays.
        again = os.path.join(work, "again.png")
        png(again, 32, 32)
        send(f"/attach {again}")
        line = until(lambda l: l.startswith("  attached image ") or "failed" in l, "the second upload")
        m = re.match(r"  attached image ([a-z2-7]{16}) ", line)
        assert m, line
        dropped = m.group(1)
        assert os.path.exists(os.path.join(attachments, f"{dropped}.png"))
        send(f"/discard {dropped}")
        until(lambda l: l.rstrip() == "  ok: discarded", "the discard")
        assert not os.path.exists(os.path.join(attachments, f"{dropped}.png"))
        send(f"/discard {dropped}")
        until(lambda l: l.rstrip() == "  ok: discarded", "the discard again")
        send(f"/discard {upload_id}")
        until(lambda l: l.startswith("  error (bad_attachment)"), "a sent image kept")
        assert os.path.exists(path)
        print("an upload not sent was discarded")

        # Words of the project.
        send("/vocab")
        line = until(lambda l: re.match(r"  \d+ terms", l), "the words")
        words = line.split(": ", 1)[1].strip().split(", ")
        for w in ("chart-colors", "render_chart.py", "render_chart"):
            assert w in words, (w, line)
        print("the device got the project's words")

        stop = s.waiting("Stop", stop_hook_active=True, last_assistant_message="A gradient.")
        until(lambda l: "◆ A gradient." in l, "the reply")
        stop.kill()
        stop = None
        send("/quit")
        assert client.wait(timeout=10) == 0
        client = None
        print("attach e2e: ok")
    except BaseException:
        print("daemon log (end):\n" + daemon.log_text()[-4000:], file=sys.stderr)
        raise
    finally:
        for p in (client, stop):
            if p is not None:
                p.kill()
        daemon.stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of images.")
    parser.add_argument("denrei", help="the denrei binary")
    DENREI = os.path.abspath(parser.parse_args().denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-e2e-") as work:
        main(work)
