#!/usr/bin/env python3
"""End-to-end check of the local path with a development client.

Runs a daemon, checks that it announces the pairing tag with Bonjour, pairs a device client
over TCP, connects, then revokes the device and checks that its live connection ends and it
can't reconnect.

    cargo build --manifest-path daemon/Cargo.toml
    python3 scripts/local-e2e.py daemon/target/debug/rca

The device side is `rca dev-client` by default. With `--swift <path>`, it is the Swift
client of ios/RCAKit instead (built with `swift build --package-path ios/RCAKit`, at
ios/RCAKit/.build/debug/rca-swift-dev), which also sends a command and checks its result:

    python3 scripts/local-e2e.py daemon/target/debug/rca --swift ios/RCAKit/.build/debug/rca-swift-dev

Everything lives in a temporary directory; nothing touches your own rca setup.
"""

import argparse
import base64
import contextlib
import hashlib
import hmac
import json
import os
import re
import signal
import subprocess
import tempfile
import time
import urllib.parse

parser = argparse.ArgumentParser(description="End-to-end check of the local path.")
parser.add_argument("rca", help="the rca binary")
parser.add_argument("--swift", metavar="PATH", help="use this rca-swift-dev as the device client")
parser.add_argument("--no-bonjour", action="store_true", help="skip the Bonjour check")
ARGS = parser.parse_args()
RCA = os.path.abspath(ARGS.rca)


def pairing_tag(link):
    """The Bonjour instance name announced for the link's ticket (docs/spec/04-transport.md)."""
    t = urllib.parse.parse_qs(urllib.parse.urlparse(link).query)["t"][0]
    ticket = base64.urlsafe_b64decode(t + "=" * (-len(t) % 4))
    mac = hmac.new(ticket, b"rca-local-pair/1", hashlib.sha256).digest()[:10]
    return base64.b32encode(mac).decode().lower()


def bonjour_names(seconds=3):
    """Instance names of _rca._tcp seen by dns-sd within `seconds`."""
    proc = subprocess.Popen(["dns-sd", "-B", "_rca._tcp", "local."], stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, text=True)
    time.sleep(seconds)
    proc.kill()
    out = proc.communicate()[0]
    return {l.split()[-1] for l in out.splitlines() if " Add " in l}


@contextlib.contextmanager
def deadline(seconds, what, proc):
    """Fails (and kills `proc`) if the block takes longer than `seconds`. Not nestable."""
    def expire(*_):
        proc.kill()
        raise SystemExit(f"timed out waiting for {what}")
    previous = signal.signal(signal.SIGALRM, expire)
    signal.alarm(seconds)
    try:
        yield
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, previous)


def spawn(args, env):
    return subprocess.Popen(args, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True, bufsize=1)


class RustDevice:
    """`rca dev-client`, with its own RCA_HOME."""

    def __init__(self, work, addr, name):
        self.addr = addr
        self.name = name
        self.env = dict(os.environ, RCA_HOME=os.path.join(work, f"dev-{name}"),
                        RCA_CONTROL_SOCK=os.path.join(work, f"dev-{name}.sock"))

    def pair(self, link):
        return spawn([RCA, "dev-client", "--pair", link, "--addr", self.addr,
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
        return [RCA, "dev-client", "--device", "--addr", self.addr, "--history", "0"]

    @staticmethod
    def connected(line):
        return line.startswith("connected to")

    def check_connection(self, client):
        client.stdin.write("/ls\n/quit\n")
        client.stdin.flush()


class SwiftDevice:
    """rca-swift-dev from ios/RCAKit, keeping its identity in a directory."""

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


def main(work: str) -> None:
    host_env = dict(os.environ, RCA_HOME=os.path.join(work, "host"),
                    RCA_CONTROL_SOCK=os.path.join(work, "host.sock"), RCA_LOG="info",
                    NO_COLOR="1")

    def rca(args, env, **kw):
        kw.setdefault("timeout", 60)
        return subprocess.run([RCA] + args, env=env, capture_output=True, text=True, **kw)

    def read_until(proc, pred, what):
        seen = []
        with deadline(30, what, proc):
            while True:
                line = proc.stdout.readline()
                if not line:
                    raise SystemExit(f"ended before {what}:\n" + "".join(seen))
                seen.append(line)
                if pred(line):
                    return line

    r = rca(["init"], host_env)
    assert r.returncode == 0, r.stderr
    log_path = os.path.join(work, "daemon.log")
    log = open(log_path, "w")
    daemon = subprocess.Popen([RCA, "daemon"], env=host_env, stdout=log, stderr=log)
    try:
        for _ in range(50):
            time.sleep(0.2)
            m = re.search(r"local path listening.*port=(\d+)",
                          re.sub(r"\x1b\[[0-9;]*m", "", open(log_path).read()))
            if m:
                break
        else:
            raise SystemExit("the local path did not start:\n" + open(log_path).read())
        addr = f"127.0.0.1:{m.group(1)}"
        print(f"daemon listening on {addr}")
        def make(name):
            if ARGS.swift:
                return SwiftDevice(work, ARGS.swift, addr, name)
            return RustDevice(work, addr, name)

        def pair_device(device, check_bonjour):
            pair = spawn([RCA, "pair"], host_env)
            link = read_until(pair, lambda l: l.startswith("rca://pair"), "the link").strip()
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

        live = spawn(device.connect_args(), device.env)
        with deadline(30, "the live connection", live):
            first = live.stdout.readline()
        assert device.connected(first), first
        # Revoked only once the other device has its welcome, so the new key reaches it as
        # an update rather than in the welcome.
        watcher = spawn(other.connect_args(), other.env)
        read_until(watcher, other.welcomed, "the other device's welcome")
        r = rca(["devices", "revoke", "e2e-device"], host_env)
        assert r.returncode == 0, r.stderr
        try:
            code = live.wait(timeout=10)
        except subprocess.TimeoutExpired:
            live.kill()
            raise SystemExit("the live connection survived the revocation")
        if ARGS.swift:
            assert code != 0, live.stdout.read()
        print("revocation ended the live connection")
        read_until(watcher, other.host_changed, "the new discovery key on the other device")
        watcher.stdin.write("/quit\n")
        watcher.stdin.flush()
        watcher.wait(timeout=10)
        print("the other device got the new discovery key")
        r = subprocess.run(device.connect_args(), env=device.env,
                           input="/quit\n", capture_output=True, text=True, timeout=30)
        assert r.returncode != 0, r.stdout
        print("a revoked device can't connect")
        print("local e2e: ok")
    finally:
        daemon.send_signal(signal.SIGTERM)
        daemon.wait(timeout=10)


with tempfile.TemporaryDirectory(prefix="rca-e2e-") as work:
    main(work)
