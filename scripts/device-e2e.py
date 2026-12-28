#!/usr/bin/env python3
"""End-to-end check of the device core the apps run on (daemon/crates/denrei-device).

A daemon and `device`, a terminal client on that crate, on one machine. Pairs over the local
path and the words match; connects; breaks the connection while events of a session (a fake
`claude`, fake_agents.py) stream, and the channel goes on with no event lost or repeated;
forgets the Mac while the daemon is stopped, and tells it once it is back; is told of a
revocation; and gives pairings up before, after and as the Mac confirms. With `--internet`, the
gateway Worker runs locally too (as in internet-e2e.py), and the device pairs and connects over
the internet path, and moves to the local network and back.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    cargo build --manifest-path daemon/Cargo.toml -p denrei-device --example device
    python3 scripts/device-e2e.py daemon/target/debug

    cargo build --manifest-path daemon/Cargo.toml --features e2e-unsignaled-classes --target-dir daemon/target/e2e
    cargo build --manifest-path daemon/Cargo.toml -p denrei-device --example device --features e2e-unsignaled-classes --target-dir daemon/target/e2e
    python3 scripts/device-e2e.py daemon/target/e2e/debug --internet

Everything lives in a temporary directory; nothing touches your own denrei setup.
"""

import argparse
import base64
import hashlib
import hmac
import json
import os
import socket
import sys
import tempfile
import threading
import time
import urllib.parse

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, read_until, spawn, unb64
from fake_agents import Feed, owned_gone, use_fakes

parser = argparse.ArgumentParser(description="End-to-end check of the device core.")
parser.add_argument("target", help="the directory with the denrei binary and examples/device")
parser.add_argument("--internet", action="store_true", help="also over the internet path")
ARGS = parser.parse_args()
DENREI = os.path.abspath(os.path.join(ARGS.target, "denrei"))
DEVICE = os.path.abspath(os.path.join(ARGS.target, "examples", "device"))
# denrei-rtc on loopback, which only a test build allows.
RTC_CONFIG = json.dumps({"stun": [], "interfaces": ["lo0"], "e2e_allow_unsignaled_classes": True})


def tag(key, *parts):
    mac = hmac.new(key, b"".join(parts), hashlib.sha256).digest()[:10]
    return base64.b32encode(mac).decode().lower()


class Proxy:
    """A TCP proxy to the daemon whose connections can be broken, and what the daemon says held back."""

    def __init__(self, addr):
        self.target = addr
        self.open = []
        self.passing = threading.Event()  # cleared: what the daemon says waits
        self.passing.set()
        self.listener = socket.create_server(("127.0.0.1", 0))
        self.addr = "127.0.0.1:%d" % self.listener.getsockname()[1]
        threading.Thread(target=self._run, daemon=True).start()

    def _run(self):
        while True:
            near, _ = self.listener.accept()
            host, port = self.target.split(":")
            try:
                far = socket.create_connection((host, int(port)))
            except OSError:
                near.close()
                continue
            self.open.append((near, far))
            for a, b in ((near, far), (far, near)):
                threading.Thread(target=self._copy, args=(a, b, a is far), daemon=True).start()

    def _copy(self, a, b, held):
        try:
            while data := a.recv(65536):
                if held:
                    self.passing.wait()
                b.sendall(data)
        except OSError:
            pass
        for s in (a, b):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def cut(self):
        for near, far in self.open:
            for s in (near, far):
                try:
                    s.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
        self.open.clear()


class Device:
    def __init__(self, directory, *options):
        self.proc = spawn([DEVICE, directory, *options], os.environ)

    def do(self, what, **args):
        self.proc.stdin.write(json.dumps({"do": what, **args}) + "\n")
        self.proc.stdin.flush()

    def until(self, kind, pred=lambda d: True, seconds=30):
        found = []

        def check(line):
            m = json.loads(line) if line.startswith("{") else {}
            if m.get("kind") == kind and pred(m.get("data")):
                found.append(m.get("data"))
                return True
            return False
        read_until(self.proc, check, kind, seconds)
        return found[0]

    def state(self, state, **also):
        return self.until("state", lambda d: d["state"] == state and all(d.get(k) == v for k, v in also.items()), 60)

    def quit(self):
        self.proc.stdin.close()
        assert self.proc.wait(timeout=10) == 0, self.proc.stdout.read()


def pair(daemon, device, name, proxy=None):
    """Pairs, over the local network when `proxy` says where the Mac is."""
    mac = spawn([DENREI, "pair"], daemon.env)
    link = read_until(mac, lambda l: l.startswith("denrei://pair"), "the link").strip()
    if proxy:
        ticket = unb64(urllib.parse.parse_qs(urllib.parse.urlparse(link).query)["t"][0])
        device.do("services", services=[{"name": tag(ticket, b"denrei-local-pair/1"), "addrs": [proxy.addr]}])
    device.do("pair", link=link, name=name, model="e2e")
    there = read_until(mac, lambda l: l.startswith("Words:"), "the words", 60).split(":", 1)[1].split()
    here = device.until("pair.words")
    assert here["words"] == there and here["name"], (here, there)
    device.do("answer_pairing", pairing=here["pairing"], matches=True)
    mac.stdin.write("y\n")
    mac.stdin.flush()
    host = device.until("pair.done")["host"]
    assert mac.wait(timeout=30) == 0, mac.stdout.read()
    device.do("add", record=host)
    assert device.until("answer", lambda a: a and "id" in a if isinstance(a, dict) else False)
    return host


def link_query(host):
    return urllib.parse.urlencode({"v": 2, "host": host["id"], "hk": host["key"], "bk": host["box_key"],
                                   "t": base64.urlsafe_b64encode(os.urandom(32)).decode().rstrip("=")})


def discovery(host, addr):
    day = str(int(time.time()) // 86400).encode()
    return [{"name": tag(unb64(host["discovery_key"]), b"denrei-local/1", day), "addrs": [addr]}]


class Events:
    """Gathers a session's events until each tool call it waits for has finished."""

    def __init__(self, device, feed):
        self.device, self.feed, self.seqs, self.finished = device, feed, [], []

    def until(self, name):
        def pred(m):
            if m.get("t") == "event" and m.get("s") == self.feed.session:
                self.seqs.append(m["seq"])
                if m.get("kind") == "tool.finished":
                    self.finished.append(m.get("tool_use_id"))
                    return m["tool_use_id"] == name
            return False
        self.device.until("msg", pred, 60)

    def whole(self, names):
        assert self.seqs == list(range(self.seqs[0], self.seqs[0] + len(self.seqs))), self.seqs
        assert self.finished == names, self.finished


def local(work, daemon, feed):
    proxy = Proxy(daemon.addr)
    device = Device(os.path.join(work, "device"))
    host = pair(daemon, device, "e2e-core", proxy)
    print("paired over the local path; the words match")

    device.do("services", services=discovery(host, proxy.addr))
    device.do("connect", host=host["id"])
    device.state("online", path="local")
    assert device.until("welcome")["host"]["name"] == host["name"]
    print("connected over the local path")

    connected = daemon.log_text().count("device connected")
    feed = feed()
    events = Events(device, feed)
    feed.read("a0", "a1")
    events.until("a1")
    for n in range(3):
        feed.read(*(f"b{n}{i}" for i in range(4)))
        proxy.cut()
        feed.read(*(f"c{n}{i}" for i in range(4)))
        events.until(f"c{n}3")
    events.whole(["a0", "a1"] + [f"{k}{n}{i}" for n in range(3) for k in "bc" for i in range(4)])
    assert daemon.log_text().count("device connected") == connected, "a handshake besides the first"
    print("the connection broke 3 times mid-stream: every event came once, in order, on the same channel")

    device.do("disconnect", host=host["id"], keep=True)
    device.state("offline", kept=True)
    feed.read("d0")
    device.do("connect", host=host["id"])
    device.until("resumed")
    events.until("d0")
    device.do("send", host=host["id"], id="1",
              json=json.dumps({"t": "cmd", "id": "1", "command_id": "e2e-1", "sent_at": int(time.time() * 1000),
                               "op": "nonsense"}))
    result = device.until("msg", lambda m: m["t"] == "result")
    assert result["id"] == "1" and not result["ok"], result
    print("the kept channel went on after a pause, and a command got its result")

    # What was sent right before the app leaves arrives, though nothing waits for its result.
    device.do("send", host=host["id"], id="2",
              json=json.dumps({"t": "cmd", "id": "2", "command_id": "e2e-left", "sent_at": int(time.time() * 1000),
                               "op": "nonsense"}))
    device.do("disconnect", host=host["id"], keep=True)
    device.until("sent", lambda d: d["id"] == "2")
    device.state("offline", kept=True)
    device.do("connect", host=host["id"])
    result = device.until("msg", lambda m: m["t"] == "result")
    assert result["id"] == "2", result
    print("what was sent right before a pause went out, and its result came after it")

    # Forgotten while the Mac is away.
    device.do("disconnect", host=host["id"], keep=False)
    device.state("offline", kept=False)
    daemon.stop()
    device.do("remove", host=host["id"], tell=True)
    time.sleep(1)
    daemon.restart()
    proxy.target = daemon.addr
    device.do("network", interfaces=None, no_local=False)
    assert device.until("untold", seconds=60) == {"how": "told", "enrollment": host["enrollment"]}
    assert "e2e-core" not in daemon.run(["devices"]).stdout
    print("a Mac forgotten while it was away was told once it was back")

    host = pair(daemon, device, "e2e-core", proxy)
    device.do("services", services=discovery(host, proxy.addr))
    device.do("connect", host=host["id"])
    device.until("welcome")
    assert daemon.run(["devices", "revoke", "e2e-core"]).returncode == 0
    device.until("removed", seconds=60)
    print("a revoked device was told on the next connection")

    # Given up before it went out, the link is good for another try.
    device.do("services", services=[])
    device.do("pair", link="denrei://pair?" + link_query(host), name="e2e-core", model="e2e")
    number = device.until("answer", lambda a: isinstance(a, int))
    device.do("answer_pairing", pairing=number, matches=False)
    assert device.until("pair.given_up") == {"pairing": number, "spent": False}
    print("a pairing given up before it went out left its link good")

    # A cancel after the request ends it at the Mac.
    mac = spawn([DENREI, "pair"], daemon.env)
    link = read_until(mac, lambda l: l.startswith("denrei://pair"), "the link").strip()
    ticket = unb64(urllib.parse.parse_qs(urllib.parse.urlparse(link).query)["t"][0])
    device.do("services", services=[{"name": tag(ticket, b"denrei-local-pair/1"), "addrs": [proxy.addr]}])
    device.do("pair", link=link, name="e2e-core", model="e2e")
    words = device.until("pair.words")
    device.do("answer_pairing", pairing=words["pairing"] - 1, matches=False)  # an earlier one's: no effect
    device.do("answer_pairing", pairing=words["pairing"], matches=False)
    with deadline(20, "the Mac to see the cancel", mac):
        out = mac.stdout.read()
        assert mac.wait() != 0 and "ancel" in out, out
    print("a cancel on the device ended the pairing at the Mac")

    # A cancel that crosses the Mac's confirmation: the Mac paired, and is told that it isn't.
    mac = spawn([DENREI, "pair"], daemon.env)
    link = read_until(mac, lambda l: l.startswith("denrei://pair"), "the link").strip()
    ticket = unb64(urllib.parse.parse_qs(urllib.parse.urlparse(link).query)["t"][0])
    device.do("services", services=[{"name": tag(ticket, b"denrei-local-pair/1"), "addrs": [proxy.addr]}])
    device.do("pair", link=link, name="e2e-core", model="e2e")
    words = device.until("pair.words")
    proxy.passing.clear()
    device.do("answer_pairing", pairing=words["pairing"], matches=True)
    mac.stdin.write("y\n")
    mac.stdin.flush()
    with deadline(20, "the Mac to pair", mac):
        assert mac.wait() == 0, mac.stdout.read()
    assert "e2e-core" in daemon.run(["devices"]).stdout
    device.do("answer_pairing", pairing=words["pairing"], matches=False)
    time.sleep(0.5)
    proxy.passing.set()
    given = device.until("pair.given_up")
    assert given["spent"] and given["host"]["id"] == host["id"] and given["host"]["enrollment"], given
    device.do("services", services=discovery(given["host"], proxy.addr))
    assert device.until("untold", seconds=60) == {"how": "told", "enrollment": given["host"]["enrollment"]}
    assert "e2e-core" not in daemon.run(["devices"]).stdout
    print("a cancel that crossed the Mac's confirmation unpaired it again")
    device.quit()


def internet(work, daemon, gateway, feed):
    device = Device(os.path.join(work, "device"), "--gateway", gateway, "--rtc-config", RTC_CONFIG)
    host = pair(daemon, device, "e2e-core")
    last = daemon.control({"type": "app", "cmd": "status"})["output"]["internet"]["last"]
    assert last["mode"] == "pairing" and last["result"] == "connected", last
    print("paired over the internet path")
    device.do("connect", host=host["id"])
    device.state("online", path="internet")
    device.until("welcome")
    print("connected over the internet path")
    connected = daemon.log_text().count("device connected")
    feed = feed()
    events = Events(device, feed)
    feed.read("a0", "a1")
    events.until("a1")
    proxy = Proxy(daemon.addr)
    device.do("services", services=discovery(host, proxy.addr))
    feed.read("b0", "b1")
    events.until("b1")
    # It looks for the Mac there every 30 s.
    with deadline(60, "the move to the local network"):
        while not proxy.open:
            time.sleep(0.2)
    time.sleep(1)
    feed.read("c0", "c1")
    events.until("c1")
    device.do("services", services=[])
    proxy.target = "127.0.0.1:1"
    proxy.cut()
    device.state("online", path="internet")
    feed.read("d0", "d1")
    events.until("d1")
    events.whole([f"{k}{i}" for k in "abcd" for i in range(2)])
    assert daemon.log_text().count("device connected") == connected, "a handshake besides the first"
    print("the channel moved to the local network and back to the internet path, with every event once")

    device.do("disconnect", host=host["id"], keep=False)
    device.do("remove", host=host["id"], tell=True)
    assert device.until("untold", seconds=60)["how"] == "told"
    print("a Mac forgotten was told through the relay")
    device.quit()


def main(work):
    work = os.path.realpath(work)
    project = os.path.join(work, "project")
    os.makedirs(project)
    config, log = use_fakes(work, project, work)
    config += "dev_local_clients = true\n"
    worker = daemon = None
    try:
        if ARGS.internet:
            from real_gateway import LocalWorker
            worker = LocalWorker()
            config = (f'[relay]\ngateway = "{worker.url}"\n\n'
                      '[transport]\nstun = []\ne2e_allow_unsignaled_classes = true\n\n' + config)
        daemon = Daemon(DENREI, work, config)
        feed = lambda: Feed(daemon, work, log, project)
        if ARGS.internet:
            with deadline(30, "the daemon's relay connection"):
                while daemon.control({"type": "app", "cmd": "status"})["output"]["relay"]["state"] != "connected":
                    time.sleep(0.2)
            internet(work, daemon, worker.url, feed)
        else:
            local(work, daemon, feed)
        print("device e2e: ok")
    finally:
        if worker:
            worker.close()
        if daemon:
            daemon.stop()
            owned_gone()


with tempfile.TemporaryDirectory(prefix="denrei-device-") as work:
    main(work)
