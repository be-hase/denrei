#!/usr/bin/env python3
"""End-to-end check of the local path with a development client.

Runs a daemon, checks that it announces the pairing tag with Bonjour, pairs a device client
over TCP, connects, breaks the connection while events stream and resumes the channel on a
new one (no handshake, no event lost or repeated), then revokes the device and checks that
its live connection ends and it can't reconnect but is told it was removed, and has the
second device unpair itself. With the Swift client, a third device forgets the Mac while the
daemon is stopped, and tells it once the daemon is back, on a channel opened only for that
(found with Bonjour unless --no-bonjour).

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    python3 scripts/local-e2e.py daemon/target/debug/denrei

The device side is `denrei dev-client` by default. With `--swift <path>`, it is the Swift
client of ios/DenreiKit instead (built with `swift build --package-path ios/DenreiKit`, at
ios/DenreiKit/.build/debug/denrei-swift-dev), which also sends a command and checks its result:

    python3 scripts/local-e2e.py daemon/target/debug/denrei --swift ios/DenreiKit/.build/debug/denrei-swift-dev

Everything lives in a temporary directory; nothing touches your own denrei setup.
"""

import argparse
import base64
import hashlib
import hmac
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.parse

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, hook, read_until, require_dev_client, spawn

parser = argparse.ArgumentParser(description="End-to-end check of the local path.")
parser.add_argument("denrei", help="the denrei binary")
parser.add_argument("--swift", metavar="PATH", help="use this denrei-swift-dev as the device client")
parser.add_argument("--no-bonjour", action="store_true", help="skip the Bonjour check")
ARGS = parser.parse_args()
DENREI = os.path.abspath(ARGS.denrei)
if not ARGS.swift:
    require_dev_client(DENREI)


def pairing_tag(link):
    """The Bonjour instance name announced for the link's ticket (docs/spec/04-transport.md)."""
    t = urllib.parse.parse_qs(urllib.parse.urlparse(link).query)["t"][0]
    ticket = base64.urlsafe_b64decode(t + "=" * (-len(t) % 4))
    mac = hmac.new(ticket, b"denrei-local-pair/1", hashlib.sha256).digest()[:10]
    return base64.b32encode(mac).decode().lower()


def bonjour_names(seconds=3):
    """Instance names of _denrei._tcp seen by dns-sd within `seconds`."""
    proc = subprocess.Popen(["dns-sd", "-B", "_denrei._tcp", "local."], stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, text=True)
    time.sleep(seconds)
    proc.kill()
    out = proc.communicate()[0]
    return {l.split()[-1] for l in out.splitlines() if " Add " in l}


class RustDevice:
    """`denrei dev-client`, with its own DENREI_HOME."""

    def __init__(self, work, addr, name):
        self.addr = addr
        self.name = name
        self.env = dict(os.environ, DENREI_HOME=os.path.join(work, f"dev-{name}"),
                        DENREI_CONTROL_SOCK=os.path.join(work, f"dev-{name}.sock"))

    def pair(self, link):
        return spawn([DENREI, "dev-client", "--pair", link, "--addr", self.addr,
                      "--name", self.name], self.env)

    @staticmethod
    def host_changed(line):
        return line.startswith("(the host's details changed)")

    @staticmethod
    def welcomed(line):
        return "/help for commands" in line

    @staticmethod
    def words(line):
        return line.strip() if line.startswith("    ") else None

    def connect_args(self):
        return [DENREI, "dev-client", "--device", "--addr", self.addr, "--history", "0"]

    @staticmethod
    def connected(line):
        return line.startswith("connected to")

    def check_connection(self, client):
        client.stdin.write("/ls\n/quit\n")
        client.stdin.flush()


class SwiftDevice:
    """denrei-swift-dev from ios/DenreiKit, keeping its identity in a directory."""

    SESSION = "claude:00000000-0000-7000-8000-000000000000"

    def __init__(self, work, path, addr, name):
        self.addr = addr
        self.name = name
        self.path = os.path.abspath(path)
        self.dir = os.path.join(work, f"swift-{name}")
        self.env = dict(os.environ)

    def pair(self, link):
        return spawn([self.path, "pair", link, "--addr", self.addr, "--dir", self.dir,
                      "--name", self.name], self.env)

    @staticmethod
    def host_changed(line):
        try:
            return json.loads(line).get("t") == "host"
        except ValueError:
            return False

    @staticmethod
    def welcomed(line):
        try:
            return json.loads(line).get("t") == "welcome"
        except ValueError:
            return False

    @staticmethod
    def words(line):
        return line.split(":", 1)[1].strip() if line.startswith("Words:") else None

    def connect_args(self):
        return [self.path, "connect", "--addr", self.addr, "--dir", self.dir,
                "--session", self.SESSION]

    @staticmethod
    def connected(line):
        try:
            return json.loads(line).get("t") == "welcome"
        except ValueError:
            return False

    def check_connection(self, client):
        # A prompt for a session the daemon doesn't know comes back as a failed result.
        mode = os.stat(os.path.join(self.dir, "device.json")).st_mode & 0o777
        assert mode == 0o600, oct(mode)
        client.stdin.write("hello from the e2e check\n")
        client.stdin.flush()
        while True:
            line = client.stdout.readline()
            assert line, "the client ended before the result"
            msg = json.loads(line)
            if msg.get("t") == "result":
                assert msg["ok"] is False and msg.get("code") == "no_session", msg
                break
        print("a command got its result")
        client.stdin.write("/quit\n")
        client.stdin.flush()


def resume_mid_stream(daemon, device):
    """Events stream to the device while its connection breaks; the channel is resumed on a
    new connection, and every event arrives once, in order."""
    handshakes = daemon.log_text().count("device connected")
    client = spawn(device.connect_args() + ["--raw"], device.env)
    read_until(client, device.welcomed, "the welcome")
    hook(daemon, "UserPromptExpansion", {"command_name": "denrei:on", "prompt": "/denrei:on", "prompt_id": "p0"})
    hook(daemon, "UserPromptSubmit", {"prompt": "/denrei:on", "prompt_id": "p0"})
    seqs, tools, seen = [], [], {"resumed": False, "last": False}

    def session_event(line):
        if line.startswith("{"):
            msg = json.loads(line)
            if msg.get("s") == "claude:e2e-session" and "seq" in msg:
                seqs.append(msg["seq"])
                return True
        return False

    # The device follows the session from here (it asked for no history).
    read_until(client, session_event, "the session's first event")

    def command(text):
        client.stdin.write(text + "\n")
        client.stdin.flush()

    for n in range(30):
        hook(daemon, "PostToolUse", {"tool_name": "Read", "tool_input": {"file_path": f"/tmp/e2e-{n}"},
                                     "tool_use_id": f"t{n}"})
        if n == 10:
            command("/drop")
            time.sleep(0.5)  # the daemon sees the connection end, and keeps what it seals
        if n == 20:
            command("/resume")
    hook(daemon, "PostToolUse", {"tool_name": "Read", "tool_input": {"file_path": "/tmp/e2e-last"},
                                 "tool_use_id": "t-last"})

    def until_last(line):
        if not line.startswith("{"):
            return False
        msg = json.loads(line)
        if msg.get("resumed"):
            assert msg["resumed"] == "local", msg
            seen["resumed"] = True
        if msg.get("s") == "claude:e2e-session" and "seq" in msg:
            seqs.append(msg["seq"])
            if msg.get("kind") == "tool.finished":
                tools.append(msg.get("tool_use_id"))
            seen["last"] = seen["last"] or msg.get("tool_use_id") == "t-last"
        # A client may print what it reads and what it did in either order.
        return seen["resumed"] and seen["last"]

    read_until(client, until_last, "the events after the resumption")
    assert seqs == list(range(seqs[0], seqs[0] + len(seqs))), seqs
    assert tools == [f"t{n}" for n in range(30)] + ["t-last"], tools
    log = daemon.log_text()
    assert "device channel resumed" in log, log[-2000:]
    assert log.count("device connected") == handshakes + 1, "a handshake besides the first"
    command("/quit")
    client.wait(timeout=10)
    print(f"the channel moved to a new connection mid-stream: {len(seqs)} events, each once, in order")


def forget_while_away(daemon, device, pair_device):
    """A device forgets the Mac while the daemon is stopped: the unpairing stays pending until
    the daemon is back, and then goes on a channel opened only for it."""
    pair_device(device, False)
    state = os.path.join(device.dir, "device.json")
    away = daemon.addr
    daemon.stop()
    r = subprocess.run([device.path, "forget", "--dir", device.dir], capture_output=True, text=True, timeout=30)
    assert r.returncode == 0 and '"forgotten"' in r.stdout, r.stdout + r.stderr
    with open(state) as f:
        kept = json.load(f)
    assert "host" not in kept and kept["forgotten"]["discovery_key"], kept
    # The Mac can't be reached: nothing is settled, and the unpairing stays.
    r = subprocess.run([device.path, "unpair", "--dir", device.dir, "--addr", away],
                       capture_output=True, text=True, timeout=60)
    assert r.returncode != 0, r.stdout
    with open(state) as f:
        assert "forgotten" in json.load(f)
    print("a Mac forgotten while it is away keeps its pending unpairing")
    daemon.restart()
    where = [] if not ARGS.no_bonjour else ["--addr", daemon.addr]
    r = subprocess.run([device.path, "unpair", "--dir", device.dir] + where,
                       capture_output=True, text=True, timeout=60)
    assert r.returncode == 0 and json.loads(r.stdout.splitlines()[-1]) == {"t": "unpaired.ack"}, r.stdout + r.stderr
    with open(state) as f:
        assert "forgotten" not in json.load(f)
    r = daemon.run(["devices"])
    assert r.returncode == 0, r.stderr
    assert device.name not in r.stdout, r.stdout
    assert daemon.log_text().count("a device unpaired itself") == 2, daemon.log_text()
    print("once back, the Mac is told" + (" (found with Bonjour)" if not ARGS.no_bonjour else "")
          + ", and drops the device")


def main(work: str) -> None:
    daemon = Daemon(DENREI, work)
    host_env = daemon.env
    try:
        addr = daemon.addr
        print(f"daemon listening on {addr}")
        def make(name):
            if ARGS.swift:
                return SwiftDevice(work, ARGS.swift, addr, name)
            return RustDevice(work, addr, name)

        def pair_device(device, check_bonjour):
            pair = spawn([DENREI, "pair"], host_env)
            link = read_until(pair, lambda l: l.startswith("denrei://pair"), "the link").strip()
            if check_bonjour and not ARGS.no_bonjour:
                tag = pairing_tag(link)
                names = bonjour_names()
                assert tag in names, (tag, names)
                print("the pairing tag is announced with Bonjour")
            dev = device.pair(link)
            words_mac = read_until(pair, lambda l: l.startswith("Words:"), "the words").split(":", 1)[1].strip()
            words_dev = device.words(read_until(dev, lambda l: device.words(l) is not None, "the device words"))
            assert words_mac == words_dev, (words_mac, words_dev)
            pair.stdin.write("y\n")
            pair.stdin.flush()
            assert pair.wait(timeout=30) == 0, pair.stdout.read()
            assert dev.wait(timeout=30) == 0, dev.stdout.read()

        device = make("e2e-device")
        pair_device(device, True)
        print("fingerprint words match")
        print("paired")
        other = make("e2e-other")
        pair_device(other, False)
        print("a second device paired")

        client = spawn(device.connect_args(), device.env)
        with deadline(60, "the connection over the local path", client):
            first = client.stdout.readline()
            assert device.connected(first), first + client.stdout.read()
            device.check_connection(client)
            assert client.wait(timeout=10) == 0, client.stdout.read()
        print("connected over the local path")
        resume_mid_stream(daemon, device)

        live = spawn(device.connect_args(), device.env)
        with deadline(30, "the live connection", live):
            first = live.stdout.readline()
        assert device.connected(first), first
        # Revoked only once the other device has its welcome, so the new key reaches it as
        # an update rather than in the welcome.
        watcher = spawn(other.connect_args(), other.env)
        read_until(watcher, other.welcomed, "the other device's welcome")
        r = daemon.run(["devices", "revoke", "e2e-device"])
        assert r.returncode == 0, r.stderr
        if not ARGS.swift:
            # The dev client keeps its channel for a resumption, which is refused.
            read_until(live, lambda l: l.startswith("the connection closed"), "the end of the connection", 10)
            live.stdin.write("/resume\n")
            live.stdin.flush()
            read_until(live, lambda l: l.startswith("resuming failed"), "the refused resumption", 10)
            live.stdin.write("/quit\n")
            live.stdin.flush()
        try:
            code = live.wait(timeout=10)
        except subprocess.TimeoutExpired:
            live.kill()
            raise SystemExit("the live connection survived the revocation")
        if ARGS.swift:
            assert code != 0, live.stdout.read()
        print("revocation ended the live connection" + ("" if ARGS.swift else ", and its channel"))
        read_until(watcher, other.host_changed, "the new discovery key on the other device")
        watcher.stdin.write("/quit\n")
        watcher.stdin.flush()
        watcher.wait(timeout=10)
        print("the other device got the new discovery key")
        r = subprocess.run(device.connect_args(), env=device.env,
                           input="/quit\n", capture_output=True, text=True, timeout=30)
        assert r.returncode != 0, r.stdout
        told = [json.loads(l) for l in r.stdout.splitlines() if l.startswith("{") and '"unpaired"' in l]
        assert told and told[0]["t"] == "unpaired" and told[0]["enrollment"] > 0, r.stdout
        print("a revoked device can't connect, and is told on an authenticated channel that it was removed")

        # The other device unpairs itself: the daemon revokes it and acknowledges.
        client = spawn(other.connect_args(), other.env)
        with deadline(30, "the other device's unpairing", client):
            first = client.stdout.readline()
            assert other.connected(first), first + client.stdout.read()
            client.stdin.write("/unpaired\n")
            client.stdin.flush()
            ack = json.loads(read_until(client, lambda l: '"unpaired.ack"' in l, "the unpairing's acknowledgement"))
            assert ack["t"] == "unpaired.ack" and ack["enrollment"] > 0, ack
            # The daemon ends the channel itself.
            if ARGS.swift:
                assert client.wait(timeout=10) != 0, client.stdout.read()
            else:
                read_until(client, lambda l: l.startswith("the connection closed"), "the end of the connection", 10)
                client.stdin.write("/quit\n")
                client.stdin.flush()
                client.wait(timeout=10)
        r = daemon.run(["devices"])
        assert r.returncode == 0, r.stderr
        assert "e2e-other" not in r.stdout, r.stdout
        assert "a device unpaired itself" in daemon.log_text(), daemon.log_text()
        print("a device unpaired itself: revoked and acknowledged")
        if ARGS.swift:
            forget_while_away(daemon, make("e2e-forgetful"), pair_device)
        else:
            print("(forgetting a Mac while it is away needs --swift)")
        print("local e2e: ok")
    finally:
        daemon.stop()


with tempfile.TemporaryDirectory(prefix="denrei-e2e-") as work:
    main(work)
