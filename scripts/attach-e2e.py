#!/usr/bin/env python3
"""End-to-end check of images: a device's uploads and the agent's images.

Runs a daemon with a fake `claude` (fake_agents.py). A paired device client (`denrei
dev-client`) starts a session, uploads a PNG and sends it with an instruction; the session
gets the instruction with the image's path, its Read of that path is allowed while another
session's is refused, an image the session reads from its project reaches the device as a
smaller JPEG, and the device fetches it and checks it; an image in a tool's result reaches it
too. A video comes with its path and stills of it, which `denrei-video` (built here from
mac/DenreiVideo) cuts out. An upload not sent is discarded. Last, the device asks for the project's words for
speech recognition.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    python3 scripts/attach-e2e.py daemon/target/debug/denrei

No real agent runs. Everything lives in a temporary directory; nothing touches your own denrei,
Claude or Codex setup.
"""

import argparse
import json
import os
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import zlib

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, pair_dev_client, read_until, spawn
from fake_agents import owned_gone, records, use_fakes, wait_for

DENREI = None  # the denrei binary, set by the command line
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# Writes three seconds of video, 640x360, that gets lighter.
VIDEO = """
import AVFoundation
let out = URL(fileURLWithPath: CommandLine.arguments[1])
let writer = try AVAssetWriter(outputURL: out, fileType: .mp4)
let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
    AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: 640, AVVideoHeightKey: 360])
let frames = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: nil)
writer.add(input)
guard writer.startWriting() else { exit(1) }
writer.startSession(atSourceTime: .zero)
for n in 0..<31 {
    var buffer: CVPixelBuffer?
    CVPixelBufferCreate(nil, 640, 360, kCVPixelFormatType_32BGRA, nil, &buffer)
    guard let buffer else { exit(1) }
    CVPixelBufferLockBaseAddress(buffer, [])
    memset(CVPixelBufferGetBaseAddress(buffer)!, Int32(n * 8), CVPixelBufferGetDataSize(buffer))
    CVPixelBufferUnlockBaseAddress(buffer, [])
    while !input.isReadyForMoreMediaData { usleep(1000) }
    frames.append(buffer, withPresentationTime: CMTime(value: CMTimeValue(n), timescale: 10))
}
input.markAsFinished()
await writer.finishWriting()
exit(writer.status == .completed ? 0 : 1)
"""


def with_video(work):
    """A copy of the denrei binary with `denrei-video` next to it, and a video."""
    bin = os.path.join(work, "app")
    os.makedirs(bin)
    shutil.copy2(DENREI, bin)
    source, maker, video = (os.path.join(work, n) for n in ("video.swift", "make-video", "clip.mp4"))
    with open(source, "w") as f:
        f.write(VIDEO)
    builds = [subprocess.Popen(["swiftc", "-swift-version", "6", *args]) for args in (
        ["-o", os.path.join(bin, "denrei-video"), os.path.join(ROOT, "mac/DenreiVideo/main.swift")],
        ["-o", maker, source])]
    assert [b.wait(timeout=120) for b in builds] == [0, 0]
    subprocess.run([maker, video], check=True, timeout=60)
    return os.path.join(bin, os.path.basename(DENREI)), video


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


def pre_tool(log, path, sid):
    """The daemon's latest answer to the PreToolUse of session `sid`'s Read of `path`."""
    read = lambda r: "pre_tool_use" in r and r["input"].get("file_path") == path and r["sid"] == sid
    wait_for(log, read, f"the Read of {path}")
    return [r for r in records(log) if read(r)][-1]["pre_tool_use"].get("hookSpecificOutput", {})


def attached(log, prompt):
    """The paths of the images that came with instruction `prompt`, as the session got it."""
    got = wait_for(log, lambda r: (r.get("delivered") or "").startswith(prompt + "\n"),
                   "the instruction with its images")["delivered"]
    head, block = got.split("\n\n", 1)
    assert head == prompt, got
    lines = block.splitlines()
    assert lines[0] == "[denrei] Attached images (view them before answering):", got
    return [l.removeprefix("- ") for l in lines[1:]]


def main(work):
    global DENREI
    work = os.path.realpath(work)
    DENREI, clip = with_video(work)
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

    config, log = use_fakes(work, project, work)
    daemon = Daemon(DENREI, work, config)
    client = None
    try:
        print(f"daemon listening on {daemon.addr}")
        env = pair_dev_client(DENREI, daemon, work, "e2e-device")
        print("paired")

        client = spawn([DENREI, "dev-client", "--device", "--addr", daemon.addr, "--history", "0"], env)
        read_until(client, lambda l: "/help for commands" in l, "the welcome")

        def send(line):
            client.stdin.write(line + "\n")
            client.stdin.flush()

        def until(pred, what, seconds=30):
            return read_until(client, pred, what, seconds)

        def launch(prompt):
            """Starts a session with `prompt`: its id."""
            send(f"/launch claude {project} {prompt}")
            line = until(lambda l: "] launch " in l and " bound:" in l, "the session")
            return line.split("→ ", 1)[1].split(";")[0].strip()

        session = launch("hello")
        sid = session.split(":", 1)[1]
        send(f"/use {session}")
        until(lambda l: "done: hello" in l, "the first reply")
        print("the device started a session")

        # Upload, then an instruction with the image.
        send(f"/attach {upload}")
        line = until(lambda l: l.startswith("  attached image ") or "failed" in l, "the upload")
        m = re.match(r"  attached image ([a-z2-7]{16}) \(image/png, 64x48, (\d+) bytes\)", line)
        assert m and int(m.group(2)) == os.path.getsize(upload), line
        upload_id = m.group(1)
        print("the device uploaded a PNG")
        send("what is in this photo?")
        [path] = attached(log, "what is in this photo?")
        assert os.path.basename(path) == f"{upload_id}.png", path
        with open(path, "rb") as f, open(upload, "rb") as g:
            assert f.read() == g.read()
        until(lambda l: l.startswith(f"  image {upload_id} "), "the instruction's image on the device")
        attachments = os.path.dirname(path)
        assert stat.S_IMODE(os.stat(attachments).st_mode) == 0o700
        assert stat.S_IMODE(os.stat(path).st_mode) == 0o600
        print("the session got the instruction with the image's path")

        # The session's Read of it is allowed; another session's isn't, nor a stray file.
        until(lambda l: f"]   image {upload_id} " in l, "its own image on the tool's result")
        out = pre_tool(log, path, sid)
        assert out["permissionDecision"] == "allow" and out["updatedInput"] == {"file_path": path}, out
        until(lambda l: f"◆ read {upload_id}.png" in l, "the reply")
        other = launch(f"read: {path}").split(":", 1)[1]
        assert other != sid
        assert pre_tool(log, path, other)["permissionDecision"] == "deny"
        # Through another spelling of the directory, of a file denrei didn't store.
        with open(os.path.join(attachments, "stray.png"), "wb") as f:
            f.write(b"not an image")
        stray = os.path.join(attachments, "..", "attachments", "stray.png")
        send(f"/use {session}")
        send(f"read: {stray}")
        assert pre_tool(log, stray, sid)["permissionDecision"] == "deny"
        print("the session's Read of its image is allowed, another session's is refused")

        # An image the session reads from its project reaches the device, smaller.
        send("read: screen.png")
        line = until(lambda l: "]   image " in l and "image/jpeg" in l, "the agent's image")
        assert "permissionDecision" not in pre_tool(log, "screen.png", sid)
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
        send("read: screen.png")
        until(lambda l: f"]   image {agent_id} " in l, "the same image again")
        # An image in a tool's result (as MCP tools give it) too.
        small = os.path.join(work, "small.png")
        png(small, 300, 200)
        send(f"shot: {small}")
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

        # A video: its file and stills of it, which the session may read.
        send(f"/attach {clip}")
        line = until(lambda l: l.startswith("  attached image ") or "failed" in l, "the video's upload")
        m = re.match(r"  attached image ([a-z2-7]{16}) \(video/mp4, 640x360, ", line)
        assert m, line
        send("what happens here?")
        got = wait_for(log, lambda r: (r.get("delivered") or "").startswith("what happens here?\n"),
                       "the instruction with its video")["delivered"]
        lines = got.split("\n\n", 1)[1].splitlines()
        file = os.path.join(attachments, f"{m.group(1)}.mp4")
        assert lines[0] == f"[denrei] Attached video, 0:03 long, 640x360: {file}", got
        assert lines[1] == "Stills of it in order, each with its time (view them before answering):", got
        with open(file, "rb") as f, open(clip, "rb") as g:
            assert f.read() == g.read()
        sheets = [l.removeprefix("- ") for l in lines[2:]]
        assert sheets, got
        for sheet in sheets:
            with open(sheet, "rb") as f:
                assert f.read(3) == b"\xff\xd8\xff", sheet
            assert pre_tool(log, sheet, sid)["permissionDecision"] == "allow"
        until(lambda l: f"◆ read {os.path.basename(sheets[0])}" in l, "the reply about the video")
        print("the session got a video's path and its stills")

        # A page that a reply names, and an image beside it that it shows.
        report = os.path.join(project, "report.html")
        with open(report, "w") as f:
            f.write('<img src="chart.png">' + "x" * 300_000)
        png(os.path.join(project, "chart.png"), 40, 30)
        out = os.path.join(work, "fetched")
        send("made report.html, not gone.html")
        until(lambda l: "done: made report.html" in l, "the reply that names a page")
        line = until(lambda l: l.startswith("  file "), "its file")
        n, file = line.strip().removeprefix("file ").split(": ", 1)
        assert file == f"{report} (text/html, {os.path.getsize(report)} bytes)", line
        for asset, name in (("", report), (" chart.png", os.path.join(project, "chart.png"))):
            send(f"/file {n} {out}{asset}")
            until(lambda l: l.startswith("  saved "), "the file")
            with open(out, "rb") as a, open(name, "rb") as b:
                assert a.read() == b.read(), name
        send(f"/file {n} {out} render_chart.py")
        until(lambda l: "fetching the file failed" in l, "a file a page doesn't need refused")
        print("the device opened a page, with its image")

        # Words of the project.
        send("/vocab")
        line = until(lambda l: re.match(r"  \d+ terms", l), "the words")
        words = line.split(": ", 1)[1].strip().split(", ")
        for w in ("chart-colors", "render_chart.py", "render_chart"):
            assert w in words, (w, line)
        print("the device got the project's words")

        send("/quit")
        assert client.wait(timeout=10) == 0
        client = None
        print("attach e2e: ok")
    except BaseException:
        print("fake agents:\n" + "".join(json.dumps(r) + "\n" for r in records(log)), file=sys.stderr)
        print("daemon log (end):\n" + daemon.log_text()[-4000:], file=sys.stderr)
        raise
    finally:
        if client is not None:
            client.kill()
        daemon.stop()
        owned_gone()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of images.")
    parser.add_argument("denrei", help="the denrei binary")
    DENREI = os.path.abspath(parser.parse_args().denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-e2e-") as work:
        main(work)
