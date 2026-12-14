#!/usr/bin/env python3
"""End-to-end check of the relay path with a development client.

Runs a daemon against a local relay, pairs a device client, connects through the relay,
then revokes the device and checks that its live connection ends and it can't reconnect.

    cd relay && npx wrangler dev --var RCA_HOSTS:'*'      # in another terminal
    cargo build --manifest-path daemon/Cargo.toml
    python3 scripts/relay-e2e.py daemon/target/debug/rca [relay URL]

The device side is `rca dev-client` by default. With `--swift <path>`, it is the Swift
client of ios/RCAKit instead (built with `swift build --package-path ios/RCAKit`, at
ios/RCAKit/.build/debug/rca-swift-dev), which also sends a command and checks its result:

    python3 scripts/relay-e2e.py daemon/target/debug/rca --swift ios/RCAKit/.build/debug/rca-swift-dev

Everything lives in a temporary directory; nothing touches your own rca setup.
"""

import argparse
import contextlib
import json
import os
import signal
import subprocess
import tempfile
import time

parser = argparse.ArgumentParser(description="End-to-end check of the relay path.")
parser.add_argument("rca", help="the rca binary")
parser.add_argument("relay", nargs="?", default="http://127.0.0.1:8787", help="the relay URL")
parser.add_argument("--swift", metavar="PATH", help="use this rca-swift-dev as the device client")
ARGS = parser.parse_args()
RCA = os.path.abspath(ARGS.rca)
RELAY = ARGS.relay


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

    def __init__(self, work):
        self.env = dict(os.environ, RCA_HOME=os.path.join(work, "dev"),
                        RCA_CONTROL_SOCK=os.path.join(work, "dev.sock"))

    def pair(self, link):
        return spawn([RCA, "dev-client", "--pair", link, "--name", "e2e-device"], self.env)

    @staticmethod
    def words(line):
        return line.strip() if line.startswith("    ") else None

    def connect_args(self):
        return [RCA, "dev-client", "--relay", "--history", "0"]

    @staticmethod
    def connected(line):
        return line.startswith("connected to")

    def check_connection(self, client):
        client.stdin.write("/ls\n/quit\n")
        client.stdin.flush()


class SwiftDevice:
    """rca-swift-dev from ios/RCAKit, keeping its identity in a directory."""

    SESSION = "claude:00000000-0000-7000-8000-000000000000"

    def __init__(self, work, path):
        self.path = os.path.abspath(path)
        self.dir = os.path.join(work, "swift-dev")
        self.env = dict(os.environ)

    def pair(self, link):
        return spawn([self.path, "pair", link, "--dir", self.dir, "--name", "e2e-device"], self.env)

    @staticmethod
    def words(line):
        return line.split(":", 1)[1].strip() if line.startswith("Words:") else None

    def connect_args(self):
        return [self.path, "connect", "--dir", self.dir, "--session", self.SESSION]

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
                    RCA_CONTROL_SOCK=os.path.join(work, "host.sock"), RCA_LOG="info")
    device = SwiftDevice(work, ARGS.swift) if ARGS.swift else RustDevice(work)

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

    r = rca(["init", "--relay", RELAY], host_env)
    assert r.returncode == 0, r.stderr
    log_path = os.path.join(work, "daemon.log")
    log = open(log_path, "w")
    daemon = subprocess.Popen([RCA, "daemon"], env=host_env, stdout=log, stderr=log)
    try:
        for _ in range(50):
            time.sleep(0.2)
            if "connected to the relay" in open(log_path).read():
                break
        else:
            raise SystemExit("the daemon did not connect to the relay:\n" + open(log_path).read())
        print("daemon connected to the relay")

        pair = spawn([RCA, "pair"], host_env)
        link = read_until(pair, lambda l: l.startswith("rca://pair"), "the link").strip()
        dev = device.pair(link)
        words_mac = read_until(pair, lambda l: l.startswith("Words:"), "the words").split(":", 1)[1].strip()
        words_dev = device.words(read_until(dev, lambda l: device.words(l) is not None, "the device words"))
        assert words_mac == words_dev, (words_mac, words_dev)
        print("fingerprint words match")
        pair.stdin.write("y\n")
        pair.stdin.flush()
        assert pair.wait(timeout=30) == 0, pair.stdout.read()
        assert dev.wait(timeout=30) == 0, dev.stdout.read()
        print("paired")

        # The relay already holds the new list: connect right away.
        client = spawn(device.connect_args(), device.env)
        with deadline(60, "the connection through the relay", client):
            first = client.stdout.readline()
            assert device.connected(first), first + client.stdout.read()
            device.check_connection(client)
            assert client.wait(timeout=10) == 0, client.stdout.read()
        print("connected through the relay")

        live = spawn(device.connect_args(), device.env)
        with deadline(30, "the live connection", live):
            first = live.stdout.readline()
        assert device.connected(first), first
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
        r = subprocess.run(device.connect_args(), env=device.env,
                           input="/quit\n", capture_output=True, text=True, timeout=30)
        assert r.returncode != 0, r.stdout
        print("a revoked device can't connect")
        print("relay e2e: ok")
    finally:
        daemon.send_signal(signal.SIGTERM)
        daemon.wait(timeout=10)


with tempfile.TemporaryDirectory(prefix="rca-e2e-") as work:
    main(work)
