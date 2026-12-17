#!/usr/bin/env python3
"""End-to-end check of images from the Swift client.

The same setup as attach-e2e.py (a daemon, and a Claude session played through `denrei hook`),
driven by `denrei-swift-dev`, the Swift client of ios/DenreiKit, instead of `denrei dev-client`. The
device prepares a photo as the app does (its location and other metadata dropped) and
uploads it; the same photo again resumes the same upload. An upload cut off mid-chunk (the
connection dropped) goes on from what the Mac has, on the next connection; one discarded
starts anew. It sends the photo with an
instruction, which the session's Stop hook gets with the image's path, and the device sees
it in message.user with a preview, and fetches it back whole; a sent upload can't be
discarded. A file that isn't the image
it claims to be, the same id twice in one instruction and an unknown id are refused. An
image the session reads reaches the device in tool.finished, and the device fetches it.
Last, the device asks for the session's words for speech recognition.

    cargo build --manifest-path daemon/Cargo.toml
    swift build --package-path ios/DenreiKit
    python3 scripts/attach-e2e-swift.py daemon/target/debug/denrei ios/DenreiKit/.build/debug/denrei-swift-dev

No agent runs. Everything lives in a temporary directory; nothing touches your own denrei,
Claude or Codex setup.
"""

import argparse
import base64
import importlib.util
import json
import os
import random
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


CHUNK = 131072


def noisy_png(path, width, height):
    """Writes an RGB PNG of noise, stored uncompressed: width * height * 3 bytes and more."""
    rng = random.Random(7)
    rows = b"".join(b"\0" + bytes(rng.getrandbits(8) for _ in range(width * 3)) for _ in range(height))
    def chunk(kind, data):
        return (struct.pack(">I", len(data)) + kind + data
                + struct.pack(">I", zlib.crc32(kind + data) & 0xffffffff))
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n"
                + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
                + chunk(b"IDAT", zlib.compress(rows, 0))
                + chunk(b"IEND", b""))


def pair(denrei, daemon, swift, home, env):
    p = spawn([denrei, "pair"], daemon.env)
    link = read_until(p, lambda l: l.startswith("denrei://pair"), "the link").strip()
    dev = spawn([swift, "pair", link, "--addr", daemon.addr, "--dir", home, "--name", "swift"], env)
    read_until(p, lambda l: l.startswith("Words:"), "the words")
    read_until(dev, lambda l: l.startswith("Words:"), "the device words")
    p.stdin.write("y\n")
    p.stdin.flush()
    assert p.wait(timeout=30) == 0 and dev.wait(timeout=30) == 0


def main(work, swift):
    denrei = attach.DENREI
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
    big = os.path.join(work, "big.png")
    noisy_png(big, 500, 400)
    assert os.path.getsize(big) > 4 * CHUNK
    fake = os.path.join(work, "fake.png")
    with open(fake, "wb") as f:
        f.write(b"not an image at all")

    daemon = Daemon(denrei, work)
    client = None
    stop = None
    cut = None
    try:
        print(f"daemon listening on {daemon.addr}")
        home = os.path.join(work, "swift")
        env = dict(os.environ, NO_PROXY="127.0.0.1,localhost")
        pair(denrei, daemon, swift, home, env)
        print("paired")

        s = attach.Session(daemon, SESSION, project)
        out = s.hook("UserPromptExpansion", command_name="denrei:on", prompt="/denrei:on", prompt_id="p0")
        assert "remote control is now ON" in json.dumps(out), out
        s.hook("UserPromptSubmit", prompt="/denrei:on", prompt_id="p0")
        stop = s.waiting("Stop", stop_hook_active=False, last_assistant_message="Remote control is on.")

        # The session's id, from a first look.
        look = spawn([swift, "connect", "--dir", home, "--addr", daemon.addr], env)
        welcome = json.loads(read_until(look, lambda l: l.startswith("{") and json.loads(l).get("t") == "welcome",
                                        "the welcome"))
        sid = next(x["id"] for x in welcome["sessions"] if x.get("cwd") == project)
        look.stdin.write("/quit\n")
        look.stdin.flush()
        assert look.wait(timeout=10) == 0

        # An upload cut off mid-chunk: the connection drops after two chunks, with a third on
        # its way.
        cut = spawn([swift, "connect", "--dir", home, "--addr", daemon.addr], env)
        cut.stdin.write(f"/attach --drop-after 2 {big} image/png\n")
        cut.stdin.flush()
        read_until(cut, lambda l: l.strip() == "dropped", "the drop")
        assert cut.wait(timeout=10) == 0
        cut = None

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

        # The cut upload goes on from what the Mac kept: the two chunks, or the third too.
        send(f"/attach --raw {big} image/png")
        line = until(lambda l: l.startswith("resuming at ") or l.startswith("attach"), "the resumed upload")
        assert line.startswith("resuming at "), line
        assert int(line.split()[2]) in (2 * CHUNK, 3 * CHUNK), line
        line = until(lambda l: l.startswith("attached ") or l.startswith("attach failed"), "the upload's end")
        assert line.startswith("attached "), line
        big_id = line.split()[1].strip()
        send(f"/get {big_id} {os.path.join(work, 'big.got')}")
        line = until(lambda l: l.startswith("got ") or l.startswith("get failed"), "the resumed upload fetched")
        assert line.strip() == f"got {big_id} {os.path.getsize(big)}", line
        with open(os.path.join(work, "big.got"), "rb") as f, open(big, "rb") as g:
            assert f.read() == g.read()
        # Discarded (twice: still ok): the same file again is a new upload from the start.
        for _ in range(2):
            send(f"/discard {big_id}")
            r = result("the discard")
            assert r["ok"], r
        send(f"/attach --raw {big} image/png")
        line = until(lambda l: l.startswith("resuming at ") or l.startswith("attach"), "the upload anew")
        assert line.startswith("attached "), line
        send(f"/discard {line.split()[1].strip()}")
        assert result("the discard")["ok"]
        print("an upload cut off mid-chunk went on from what the Mac had; one discarded started anew")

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
        assert head == "[denrei] what is in this photo?", out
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
        send(f"/discard {upload_id}")
        r = result("discarding a sent upload")
        assert not r["ok"] and r["code"] == "bad_attachment", r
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
        for p in (client, stop, cut):
            if p is not None:
                p.kill()
        daemon.stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of images from the Swift client.")
    parser.add_argument("denrei", help="the denrei binary")
    parser.add_argument("swift", help="the denrei-swift-dev binary")
    args = parser.parse_args()
    attach.DENREI = os.path.abspath(args.denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-e2e-") as work:
        main(work, os.path.abspath(args.swift))
