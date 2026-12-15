#!/usr/bin/env python3
"""End-to-end check of images from the Swift client.

The same setup as attach-e2e.py (a daemon, and a Claude session played through `rca hook`),
driven by `rca-swift-dev`, the Swift client of ios/RCAKit, instead of `rca dev-client`. The
device prepares a photo as the app does (its location and other metadata dropped) and
uploads it; the same photo again resumes the same upload. It sends the photo with an
instruction, which the session's Stop hook gets with the image's path, and the device sees
it in message.user with a preview, and fetches it back whole. A file that isn't the image
it claims to be, the same id twice in one instruction and an unknown id are refused. An
image the session reads reaches the device in tool.finished, and the device fetches it.
Last, the device asks for the session's words for speech recognition.

    cargo build --manifest-path daemon/Cargo.toml
    swift build --package-path ios/RCAKit
    python3 scripts/attach-e2e-swift.py daemon/target/debug/rca ios/RCAKit/.build/debug/rca-swift-dev

No agent runs. Everything lives in a temporary directory; nothing touches your own rca,
Claude or Codex setup.
"""

import argparse
import base64
import importlib.util
import json
import os
import struct
import sys
import tempfile
import zlib

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, read_until, spawn

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("attach_e2e", os.path.join(HERE, "attach-e2e.py"))
attach = importlib.util.module_from_spec(spec)
spec.loader.exec_module(attach)
SESSION = attach.SESSION


# A GPS position, as a phone's photo has: seconds over 4242, which nothing else writes.
LATITUDE = struct.pack(">IIIIII", 35, 1, 39, 1, 31 * 4242, 4242)


def with_location(src, dst):
    """Copies a PNG with an eXIf chunk (a TIFF: IFD0 pointing to a GPS IFD) naming a position."""
    with open(src, "rb") as f:
        data = f.read()
    # Header, IFD0 at 8 with one entry (GPSInfo -> 26), the GPS IFD at 26 with
    # GPSLatitudeRef "N" and GPSLatitude (three rationals at 56).
    tiff = (b"MM\0*" + struct.pack(">I", 8)
            + struct.pack(">H", 1) + struct.pack(">HHII", 0x8825, 4, 1, 26) + struct.pack(">I", 0)
            + struct.pack(">H", 2)
            + struct.pack(">HHI", 1, 2, 2) + b"N\0\0\0"
            + struct.pack(">HHII", 2, 5, 3, 56) + struct.pack(">I", 0)
            + LATITUDE)
    chunk = (struct.pack(">I", len(tiff)) + b"eXIf" + tiff
             + struct.pack(">I", zlib.crc32(b"eXIf" + tiff) & 0xffffffff))
    # After IHDR (the 8-byte signature, then a 25-byte IHDR chunk).
    with open(dst, "wb") as f:
        f.write(data[:33] + chunk + data[33:])


def pair(rca, daemon, swift, home, env):
    p = spawn([rca, "pair"], daemon.env)
    link = read_until(p, lambda l: l.startswith("rca://pair"), "the link").strip()
    dev = spawn([swift, "pair", link, "--addr", daemon.addr, "--dir", home, "--name", "swift"], env)
    read_until(p, lambda l: l.startswith("Words:"), "the words")
    read_until(dev, lambda l: l.startswith("Words:"), "the device words")
    p.stdin.write("y\n")
    p.stdin.flush()
    assert p.wait(timeout=30) == 0 and dev.wait(timeout=30) == 0


def main(work, swift):
    rca = attach.RCA
    work = os.path.realpath(work)
    project = os.path.join(work, "project")
    os.makedirs(project)
    with open(os.path.join(project, "render_chart.py"), "w") as f:
        f.write("def render_chart():\n    pass\n")
    attach.git(project, "init", "-q")
    attach.git(project, "checkout", "-q", "-b", "chart-colors")
    attach.git(project, "add", ".")
    attach.git(project, "commit", "-q", "-m", "start")
    attach.png(os.path.join(project, "screen.png"), 2000, 1000)
    plain = os.path.join(work, "plain.png")
    attach.png(plain, 64, 48)
    photo = os.path.join(work, "photo.png")
    with_location(plain, photo)
    fake = os.path.join(work, "fake.png")
    with open(fake, "wb") as f:
        f.write(b"not an image at all")

    daemon = Daemon(rca, work)
    client = None
    stop = None
    try:
        print(f"daemon listening on {daemon.addr}")
        home = os.path.join(work, "swift")
        env = dict(os.environ, NO_PROXY="127.0.0.1,localhost")
        pair(rca, daemon, swift, home, env)
        print("paired")

        s = attach.Session(daemon, SESSION, project)
        out = s.hook("UserPromptExpansion", command_name="rca:on", prompt="/rca:on", prompt_id="p0")
        assert "remote control is now ON" in json.dumps(out), out
        s.hook("UserPromptSubmit", prompt="/rca:on", prompt_id="p0")
        stop = s.waiting("Stop", stop_hook_active=False, last_assistant_message="Remote control is on.")

        # The session's id, from a first look.
        look = spawn([swift, "connect", "--dir", home, "--addr", daemon.addr], env)
        welcome = json.loads(read_until(look, lambda l: l.startswith("{") and json.loads(l).get("t") == "welcome",
                                        "the welcome"))
        sid = next(x["id"] for x in welcome["sessions"] if x.get("cwd") == project)
        look.stdin.write("/quit\n")
        look.stdin.flush()
        assert look.wait(timeout=10) == 0

        client = spawn([swift, "connect", "--dir", home, "--addr", daemon.addr, "--session", sid], env)

        def send(line):
            client.stdin.write(line + "\n")
            client.stdin.flush()

        def until(pred, what, seconds=30):
            return read_until(client, pred, what, seconds)

        def message(pred, what):
            return json.loads(until(lambda l: l.startswith("{") and pred(json.loads(l)), what))

        def result(what):
            return message(lambda m: m.get("t") == "result", what)

        def event(kind, pred, what):
            return message(lambda m: m.get("t") == "event" and m.get("kind") == kind and pred(m), what)

        message(lambda m: m.get("t") == "caught_up", "caught_up")

        # Prepared and uploaded; the same photo again resumes the ended upload.
        send(f"/attach {photo}")
        line = until(lambda l: l.startswith("attached ") or l.startswith("attach failed"), "the upload")
        assert line.startswith("attached "), line
        upload_id = line.split()[1].strip()
        send(f"/attach {photo}")
        line = until(lambda l: l.startswith("attached ") or l.startswith("attach failed"), "the upload again")
        assert line.strip() == f"attached {upload_id}", line
        print("the device prepared and uploaded a photo, and the same photo resumed the same upload")

        # Refusals: not the image it claims, the same id twice, an unknown id.
        send(f"/attach --raw {fake} image/png")
        line = until(lambda l: l.startswith("attached ") or l.startswith("attach failed"), "a fake image")
        assert line.startswith("attach failed") and "bad_image" in line, line
        send(f"/send --attach {upload_id},{upload_id} twice")
        r = result("the same id twice")
        assert not r["ok"] and r["code"] == "bad_request", r
        send("/send --attach zzzzzzzzzzzzzzzz unknown")
        r = result("an unknown id")
        assert not r["ok"] and r["code"] == "bad_attachment", r
        print("a fake image, the same id twice and an unknown id are refused")

        # Sent with an instruction: the Stop hook gets its path; the device sees it.
        send(f"/send --attach {upload_id} what is in this photo?")
        with deadline(30, "the instruction at the Stop hook", stop):
            out = json.loads(stop.stdout.read())
        stop.wait()
        stop = None
        assert out["decision"] == "block", out
        head, block = out["reason"].split("\n\n", 1)
        assert head == "[rca] what is in this photo?", out
        path = block.splitlines()[1].removeprefix("- ")
        assert os.path.basename(path).split(".")[0] == upload_id, out
        with open(path, "rb") as f:
            stored = f.read()
        assert LATITUDE not in stored and b"\x88\x25" not in stored, "the location went to the Mac"
        ev = event("message.user", lambda m: m.get("attachments"), "the instruction's images")
        a = ev["attachments"][0]
        assert a["id"] == upload_id and (a["width"], a["height"]) == (64, 48), ev
        assert base64.b64decode(a["thumb"])[:3] == b"\xff\xd8\xff", ev
        fetched = os.path.join(work, "fetched")
        send(f"/get {upload_id} {fetched}")
        line = until(lambda l: l.startswith("got ") or l.startswith("get failed"), "the fetch")
        assert line.strip() == f"got {upload_id} {len(stored)}", line
        with open(fetched, "rb") as f:
            assert f.read() == stored
        print("the session got the photo without its location, and the device saw it and fetched it whole")

        # An image the session reads reaches the device, smaller.
        shot = {"tool_name": "Read", "tool_input": {"file_path": "screen.png"}}
        s.hook("PreToolUse", tool_use_id="t2", **shot)
        s.hook("PostToolUse", tool_use_id="t2", tool_response={"type": "image"}, **shot)
        ev = event("tool.finished", lambda m: m.get("image"), "the agent's image")
        image = ev["image"]
        assert image["mime"] == "image/jpeg" and (image["width"], image["height"]) == (1024, 512), ev
        send(f"/get {image['id']} {fetched}")
        line = until(lambda l: l.startswith("got ") or l.startswith("get failed"), "the agent's image fetched")
        assert line.strip() == f"got {image['id']} {image['bytes']}", line
        with open(fetched, "rb") as f:
            assert f.read(3) == b"\xff\xd8\xff"
        send(f"/get zzzzzzzzzzzzzzzz {fetched}")
        line = until(lambda l: l.startswith("got ") or l.startswith("get failed"), "an unknown image")
        assert line.startswith("get failed") and "not_found" in line, line
        print("the agent's image reached the device as a 1024-pixel JPEG; an unknown one is refused")

        # Words of the session's project.
        send(f"/vocab session {sid}")
        r = result("the words")
        assert r["ok"], r
        for w in ("chart-colors", "render_chart.py", "render_chart"):
            assert w in r["data"]["terms"], (w, r)
        print("the device got the session's words")

        send("/quit")
        assert client.wait(timeout=10) == 0
        client = None
        print("attach e2e (Swift): ok")
    except BaseException:
        print("daemon log (end):\n" + daemon.log_text()[-4000:], file=sys.stderr)
        raise
    finally:
        for p in (client, stop):
            if p is not None:
                p.kill()
        daemon.stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of images from the Swift client.")
    parser.add_argument("rca", help="the rca binary")
    parser.add_argument("swift", help="the rca-swift-dev binary")
    args = parser.parse_args()
    attach.RCA = os.path.abspath(args.rca)
    with tempfile.TemporaryDirectory(prefix="rca-e2e-") as work:
        main(work, os.path.abspath(args.swift))
