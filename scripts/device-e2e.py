#!/usr/bin/env python3
"""End-to-end check of the device core the apps run on (daemon/crates/denrei-device).

A daemon and `device`, a terminal client on that crate, on one machine. Pairs over the local
path and the words match; connects; breaks the connection while events of a session (a fake
`claude`, fake_agents.py) stream, and the channel goes on with no event lost or repeated;
is told how much of the Mac is in use; forgets the Mac while the daemon is stopped, and tells
it once it is back; is told of a revocation; and gives pairings up before, after and as the Mac
confirms. With `--internet`, the gateway Worker runs locally too (as in internet-e2e.py), and
the device pairs and connects over the internet path, and moves to the local network and back.
With `--unreachable`, which takes a minute, it is told apart that the Mac is away and that the
gateway can't be reached.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    cargo build --manifest-path daemon/Cargo.toml -p denrei-device --example device
    python3 scripts/device-e2e.py daemon/target/debug

    cargo build --manifest-path daemon/Cargo.toml --features e2e-unsignaled-classes --target-dir daemon/target/e2e
    cargo build --manifest-path daemon/Cargo.toml -p denrei-device --example device --features e2e-unsignaled-classes --target-dir daemon/target/e2e
    python3 scripts/device-e2e.py daemon/target/e2e/debug --internet
    python3 scripts/device-e2e.py daemon/target/e2e/debug --unreachable

Everything lives in a temporary directory; nothing touches your own denrei setup.
"""

import argparse
import base64
import json
import os
import socket
import sys
import tempfile
import threading
import time
import urllib.parse

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from device_client import DeviceClient, discovery, pair, tag
from e2e_support import Daemon, deadline, read_until, spawn, unb64
from fake_agents import Feed, owned_gone, use_fakes

parser = argparse.ArgumentParser(description="End-to-end check of the device core.")
parser.add_argument("target", help="the directory with the denrei binary and examples/device")
parser.add_argument("--internet", action="store_true", help="also over the internet path")
parser.add_argument("--unreachable", action="store_true", help="only what the device says when the Mac or the gateway is away")
ARGS = parser.parse_args()
DENREI = os.path.abspath(os.path.join(ARGS.target, "denrei"))
DEVICE = os.path.abspath(os.path.join(ARGS.target, "examples", "device"))
# denrei-rtc on loopback, which only a test build allows.
RTC_CONFIG = json.dumps({"stun": [], "interfaces": ["lo0"], "e2e_allow_unsignaled_classes": True})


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


def link_query(host):
    return urllib.parse.urlencode({"v": 2, "host": host["id"], "hk": host["key"], "bk": host["box_key"],
                                   "t": base64.urlsafe_b64encode(os.urandom(32)).decode().rstrip("=")})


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
    device = DeviceClient(DEVICE, os.path.join(work, "device"))
    host = pair(DENREI, daemon, device, "e2e-core", proxy)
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

    # How much of the Mac is in use: that of the CPU is counted from the first question on.
    def usage(n):
        device.do("send", host=host["id"], id=f"u{n}",
                  json=json.dumps({"t": "cmd", "id": f"u{n}", "command_id": f"e2e-usage-{n}", "sent_at": int(time.time() * 1000),
                                   "op": "host.usage"}))
        result = device.until("msg", lambda m: m["t"] == "result")
        assert result["id"] == f"u{n}" and result["ok"], result
        return result["data"]
    first = usage(1)
    time.sleep(0.5)
    second = usage(2)
    assert "cpu" not in first and 0 <= second["cpu"] <= 1, (first, second)
    assert 0 < second["memory"]["used"] <= second["memory"]["total"] and 0 < second["disk"]["free"] <= second["disk"]["total"], second
    assert "battery" not in second or 0 <= second["battery"]["charge"] <= 1, second
    print("the Mac told how much of it is in use")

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

    host = pair(DENREI, daemon, device, "e2e-core", proxy)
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
    device = DeviceClient(DEVICE, os.path.join(work, "device"), "--gateway", gateway, "--rtc-config", RTC_CONFIG)
    host = pair(DENREI, daemon, device, "e2e-core")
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


def unreachable(work, daemon, worker):
    device = DeviceClient(DEVICE, os.path.join(work, "device"), "--gateway", worker.url, "--rtc-config", RTC_CONFIG)
    host = pair(DENREI, daemon, device, "e2e-core")
    daemon.stop()

    def fails():
        device.do("connect", host=host["id"])
        # An attempt lasts a minute.
        error = device.until("state", lambda d: d["state"] == "failed", seconds=90)["error"]
        device.do("disconnect", host=host["id"], keep=False)
        return error["code"]

    code = fails()
    assert code == "relay_offline", code
    print("a Mac that is away is told by the gateway")
    worker.close()
    code = fails()
    assert code == "relay", code
    print("a gateway that can't be reached isn't taken for a Mac that doesn't answer")
    device.quit()


def main(work):
    work = os.path.realpath(work)
    project = os.path.join(work, "project")
    os.makedirs(project)
    config, log = use_fakes(work, project, work)
    config += "dev_local_clients = true\n"
    worker = daemon = None
    try:
        if ARGS.internet or ARGS.unreachable:
            from real_gateway import LocalWorker
            worker = LocalWorker()
            config = (f'[relay]\ngateway = "{worker.url}"\n\n'
                      '[transport]\nstun = []\ne2e_allow_unsignaled_classes = true\n\n' + config)
        daemon = Daemon(DENREI, work, config)
        feed = lambda: Feed(daemon, work, log, project)
        if worker:
            with deadline(30, "the daemon's relay connection"):
                while daemon.control({"type": "app", "cmd": "status"})["output"]["relay"]["state"] != "connected":
                    time.sleep(0.2)
            if ARGS.unreachable:
                unreachable(work, daemon, worker)
            else:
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
