#!/usr/bin/env python3
"""End-to-end check of sealed pushes between a device and the Mac app, through the gateway.

Runs a daemon whose gateway is a fake on this machine, which plays the push gateway and
APNs. The script plays the Mac app: it hands the daemon an APNs token, and delivers the
pushes for that token to the daemon over the control socket, as the Mac app does. The
device is `rca-swift-dev`, the Swift client of ios/RCAKit, which reads the pushes for its
own token from the fake.

    cargo build --manifest-path daemon/Cargo.toml
    swift build --package-path ios/RCAKit
    python3 scripts/push-e2e.py daemon/target/debug/rca ios/RCAKit/.build/debug/rca-swift-dev

It checks that both tokens get bound through challenge pushes, that pairing exchanges the
push addresses, that the daemon opens a sealed push from the device and answers it with a
sealed push to the device, and that it ignores a tampered push, a replayed one and one from
a revoked device. Then a session (driven through its hooks, as Claude Code would) asks for
an approval: the device gets a sealed alert, which it shows as its Notification Service
Extension does (`rca-swift-dev notify`: the text, thread and actions, from the verified
alert only once), answers Allow from it as the app does (`rca-swift-dev act`: the command
comes from the verified record, through the device outbox, as a sealed push), the hook gets
the allow, and the device's notification is replaced by a quiet withdrawal. The fake checks
every P-256 signature a real gateway checks.

Everything lives in a temporary directory; nothing touches your own rca setup.
"""

import argparse
import base64
import hashlib
import http.server
import json
import os
import re
import secrets
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, read_until, spawn

parser = argparse.ArgumentParser(description="End-to-end check of sealed pushes through the gateway.")
parser.add_argument("rca", help="the rca binary")
parser.add_argument("swift", help="the rca-swift-dev binary")
ARGS = parser.parse_args()
RCA = os.path.abspath(ARGS.rca)
SWIFT = os.path.abspath(ARGS.swift)

ENV = "sandbox"
TOPICS = {"mac": "com.example.rca.mac", "ios": "com.example.rca"}
BINDING_LIFETIME = 400 * 86_400
# How long the daemon gets to act on a push before its silence counts as ignoring it.
QUIET = 3


def b64(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def unb64(text):
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def canonical_b64(text, size):
    """The bytes of `text` if it is canonical base64url of `size` bytes, as the gateway reads
    it: no padding, only [A-Za-z0-9_-], and encoding the bytes again gives the same text (so
    no stray bits in the last character). None otherwise."""
    if not isinstance(text, str) or not re.fullmatch(r"[A-Za-z0-9_-]+", text):
        return None
    try:
        data = unb64(text)
    except ValueError:
        return None
    return data if len(data) == size and b64(data) == text else None


# ---------------------------------------------------------------- P-256 signatures

P = 2**256 - 2**224 + 2**192 + 2**96 - 1
N = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551
B = 0x5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B
G = (0x6B17D1F2E12C4247F8BCE6E563A440F277037D812DEB33A0F4A13945D898C296,
     0x4FE342E2FE1A7F9B8EE7EB4A7C0F9E162BCE33576B315ECECBB6406837BF51F5)


def _add(p1, p2):
    if p1 is None:
        return p2
    if p2 is None:
        return p1
    (x1, y1), (x2, y2) = p1, p2
    if x1 == x2 and (y1 + y2) % P == 0:
        return None
    if p1 == p2:
        m = (3 * x1 * x1 - 3) * pow(2 * y1, -1, P) % P
    else:
        m = (y2 - y1) * pow(x2 - x1, -1, P) % P
    x3 = (m * m - x1 - x2) % P
    return x3, (m * (x1 - x3) - y1) % P


def _mul(k, point):
    result = None
    while k:
        if k & 1:
            result = _add(result, point)
        point = _add(point, point)
        k >>= 1
    return result


def p256_verify(public_b64, message, sig_b64):
    """ECDSA P-256 with SHA-256: `public_b64` a base64url SEC1 uncompressed point, the
    signature 64 bytes r || s."""
    try:
        pub, sig = unb64(public_b64), unb64(sig_b64)
    except ValueError:
        return False
    if len(pub) != 65 or pub[0] != 4 or len(sig) != 64:
        return False
    q = (int.from_bytes(pub[1:33], "big"), int.from_bytes(pub[33:], "big"))
    if not all(0 <= c < P for c in q) or (q[1] ** 2 - q[0] ** 3 + 3 * q[0] - B) % P:
        return False
    r, s = int.from_bytes(sig[:32], "big"), int.from_bytes(sig[32:], "big")
    if not (0 < r < N and 0 < s < N):
        return False
    e = int.from_bytes(hashlib.sha256(message).digest(), "big")
    w = pow(s, -1, N)
    point = _add(_mul(e * w % N, G), _mul(r * w % N, q))
    return point is not None and point[0] % N == r


# ---------------------------------------------------------------- the fake gateway


class Refused(Exception):
    def __init__(self, status, message):
        super().__init__(message)
        self.status = status


class FakeGateway:
    """The gateway and APNs in one: it sends challenges, issues bindings and takes push
    requests, checking what a real gateway checks (but the Ed25519 binding signature,
    which it makes up). Pushes for the Mac app's token go to `deliver_to_mac`; those for
    other tokens wait in an inbox per token."""

    def __init__(self):
        self.lock = threading.Condition()
        self.challenges = {}  # (token, app, owner) -> (c, t)
        self.bindings = {}  # sig -> body text
        self.inbox = {}  # token -> [APNs payload]
        self.requests = []  # every accepted push request: (app, token, request body)
        self.deliver_to_mac = None
        self.mac_token = None
        fake = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                try:
                    length = int(self.headers.get("Content-Length", "0"))
                    if length > 8 * 1024:
                        raise Refused(413, "too large")
                    body = json.loads(self.rfile.read(length))
                    route = {"/v1/bind": fake.bind, "/v1/bind/confirm": fake.confirm,
                             "/v1/push": fake.push}.get(self.path)
                    if route is None:
                        raise Refused(404, "not found")
                    status, answer, then = route(body)
                except Refused as e:
                    status, answer, then = e.status, {"error": str(e)}, None
                except (ValueError, KeyError, TypeError) as e:
                    status, answer, then = 400, {"error": f"malformed: {e}"}, None
                data = json.dumps(answer).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
                if then:
                    then()

            def log_message(self, *_):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()

    def apns(self, token, payload):
        """APNs delivers `payload` to `token`."""
        if token == self.mac_token:
            self.deliver_to_mac(payload)
        else:
            with self.lock:
                self.inbox.setdefault(token, []).append(payload)
                self.lock.notify_all()

    def bind(self, req):
        token, app, owner = req["token"], req["app"], req["owner"]
        if app not in TOPICS:
            raise Refused(400, "unknown app")
        if "renew" in req:
            renew = req["renew"]
            sig = renew["binding"]["sig"]
            msg = b"rca-bind-renew/1" + len(sig).to_bytes(2, "big") + sig.encode() + renew["t"].to_bytes(8, "big")
            if sig not in self.bindings or not p256_verify(owner, msg, renew["sig"]):
                raise Refused(403, "renewal does not check out")
        c, t = secrets.token_bytes(32), int(time.time())
        with self.lock:
            self.challenges[(token, app, owner)] = (c, t)
        payload = {"aps": {"content-available": 1}, "rca": {"v": 1, "bind": {"c": b64(c), "t": t}}}
        # Answered first: the challenge push comes after the 202, as it can.
        return 202, {"ok": True}, lambda: self.apns(token, payload)

    def confirm(self, req):
        token, app, owner, t = req["token"], req["app"], req["owner"], req["t"]
        with self.lock:
            issued = self.challenges.get((token, app, owner))
        c = unb64(req["c"])
        if issued != (c, t) or time.time() - t > 600:
            raise Refused(403, "no such challenge")
        if not p256_verify(owner, b"rca-bind-confirm/1" + c, req["sig"]):
            raise Refused(403, "the owner's signature does not check out")
        body = json.dumps({"v": 1, "token": token, "app": app, "env": ENV, "topic": TOPICS[app],
                           "owner": owner, "issued": t, "expires": t + BINDING_LIFETIME},
                          separators=(",", ":"))
        binding = {"body": b64(body.encode()), "sig": b64(hashlib.sha512(body.encode()).digest())}
        with self.lock:
            self.bindings[binding["sig"]] = binding["body"]
        return 200, {"binding": binding}, None

    def push(self, req):
        address, request = req["address"], req["request"]
        a = json.loads(unb64(address["body"]))
        binding = a["binding"]
        with self.lock:
            known = self.bindings.get(binding["sig"]) == binding["body"]
        if not known:
            raise Refused(403, "unknown binding")
        bind = json.loads(unb64(binding["body"]))
        if not p256_verify(bind["owner"], b"rca-push-address/1" + address["body"].encode(), address["sig"]):
            raise Refused(403, "the address's signature does not check out")
        r = json.loads(unb64(request["body"]))
        if canonical_b64(r.get("id"), 16) is None:
            raise Refused(400, "request.id: not 16 bytes")
        if r["address_sig"] != address["sig"]:
            raise Refused(403, "the request names another address")
        if not p256_verify(a["sender"], b"rca-push-request/1" + request["body"].encode(), request["sig"]):
            raise Refused(403, "the request's signature does not check out")
        now = time.time()
        if not (now < r["expires"] <= now + 600 + 60) or now >= min(a["expires"], bind["expires"]):
            raise Refused(403, "expired")
        if "collapse" in r and not re.fullmatch(r"[\x20-\x7e]{1,64}", r["collapse"]):
            raise Refused(400, "request.collapse: 1 to 64 printable ASCII bytes")
        rca = {"v": 1, "f": r["from"], "s": r["payload"]}
        if r["kind"] == "alert":
            alert = r["alert"]
            if bind["app"] != "ios":
                raise Refused(403, "only the iOS app takes alert pushes")
            if not 1 <= len(alert["thread"].encode()) <= 64 or alert["level"] not in ("passive", "active", "time-sensitive") \
                    or alert["priority"] not in (5, 10):
                raise Refused(400, "request.alert: malformed")
            payload = {"aps": {"alert": {"title": "rca", "body": "New activity"}, "mutable-content": 1,
                               "thread-id": alert["thread"], "interruption-level": alert["level"]}, "rca": rca}
        elif r["kind"] == "sealed" and isinstance(r["urgent"], bool):
            aps = {"content-available": 1}
            if r["urgent"] and bind["app"] == "mac":
                aps = {"alert": {"title": "rca", "body": "A device is connecting"}, "content-available": 1}
            payload = {"aps": aps, "rca": rca}
        else:
            raise Refused(400, "not a sealed or alert push")
        if len(json.dumps(payload, separators=(",", ":"), ensure_ascii=False).encode()) > 4096:
            raise Refused(413, "the APNs payload is larger than 4 KB")
        with self.lock:
            self.requests.append((bind["app"], bind["token"], r))
        return 200, {"ok": True}, lambda: self.apns(bind["token"], payload)

    def take(self, token, seconds):
        """The next push to `token` within `seconds`, or None."""
        end = time.time() + seconds
        with self.lock:
            while not self.inbox.get(token):
                left = end - time.time()
                if left <= 0:
                    return None
                self.lock.wait(left)
            return self.inbox[token].pop(0)


# ---------------------------------------------------------------- the device


class Device:
    """rca-swift-dev, keeping its identity in a directory, with its own APNs token."""

    def __init__(self, work, gateway, name):
        self.name = name
        self.dir = os.path.join(work, f"swift-{name}")
        self.token = secrets.token_hex(32)
        self.gateway = gateway
        self.env = dict(os.environ, NO_PROXY="127.0.0.1,localhost")

    def run(self, *args, check=True):
        r = subprocess.run([SWIFT, *args, "--dir", self.dir], env=self.env, capture_output=True,
                           text=True, timeout=60)
        if check and r.returncode != 0:
            raise SystemExit(f"rca-swift-dev {args[0]} failed: {r.stdout}{r.stderr}")
        return r

    def bind(self):
        proc = spawn([SWIFT, "bind", "--dir", self.dir, "--gateway", self.gateway.url,
                      "--token", self.token, "--env", ENV, "--topic", TOPICS["ios"]], self.env)
        read_until(proc, lambda l: '"bind.requested"' in l, f"{self.name}'s bind request")
        challenge = self.gateway.take(self.token, 10)
        assert challenge and "bind" in challenge["rca"], challenge
        proc.stdin.write(json.dumps(challenge) + "\n")
        proc.stdin.flush()
        done = json.loads(read_until(proc, lambda l: l.startswith("{"), f"{self.name}'s binding"))
        assert done.get("ok") is True and done["expires"] > time.time(), done
        assert proc.wait(timeout=10) == 0

    def pair(self, daemon):
        pair = spawn([RCA, "pair"], daemon.env)
        link = read_until(pair, lambda l: l.startswith("rca://pair"), "the link").strip()
        dev = spawn([SWIFT, "pair", link, "--addr", daemon.addr, "--dir", self.dir, "--name", self.name],
                    self.env)
        words_mac = read_until(pair, lambda l: l.startswith("Words:"), "the words").split(":", 1)[1].strip()
        words_dev = read_until(dev, lambda l: l.startswith("Words:"), "the device words").split(":", 1)[1].strip()
        assert words_mac == words_dev, (words_mac, words_dev)
        pair.stdin.write("y\n")
        pair.stdin.flush()
        assert pair.wait(timeout=30) == 0, pair.stdout.read()
        assert dev.wait(timeout=30) == 0, dev.stdout.read()
        return link

    def identity(self):
        with open(os.path.join(self.dir, "device.json")) as f:
            return json.load(f)

    def sealed(self, message):
        """The push request for `message`, sealed to the host (not sent)."""
        return self.run("push", json.dumps(message)).stdout.strip()

    def send(self, message):
        """Seals `message` to the host and pushes it through the gateway."""
        r = self.run("push", json.dumps(message), "--gateway", self.gateway.url)
        assert json.loads(r.stdout) == {"ok": True}, r.stdout

    def receive(self, payload):
        """Opens a push from the host, as the app does; the message, or None if it doesn't
        check out."""
        r = self.run("receive", json.dumps(payload), check=False)
        return json.loads(r.stdout) if r.returncode == 0 else None

    def notify(self, payload):
        """Handles an alert as the Notification Service Extension does: how it shows, or
        {"generic": true, ...} when it keeps the gateway's text."""
        r = self.run("notify", json.dumps(payload), check=False)
        return json.loads(r.stdout)

    def act(self, payload, action, *extra):
        """Takes an action on an alert `notify` kept, as the app does, through the gateway."""
        r = self.run("act", json.dumps(payload), action, "--gateway", self.gateway.url, *extra, check=False)
        return json.loads(r.stdout)

    def acks(self, seconds):
        """The `address.ack` messages pushed to the device within `seconds`. Other pushes
        (such as the host's `host.address`) are taken in, as the app would."""
        acks = []
        end = time.time() + seconds
        while True:
            payload = self.gateway.take(self.token, max(0, end - time.time()))
            if payload is None:
                return acks
            msg = self.receive(payload)
            assert msg is not None, f"a push to {self.name} that doesn't check out"
            if msg["t"] == "address.ack":
                acks.append(msg)
                # The first one is enough unless the caller waits for silence.
                if seconds > QUIET:
                    return acks

    def expect_host_address(self, seconds):
        """The next `host.address` pushed to the device within `seconds`, taken in."""
        end = time.time() + seconds
        while True:
            payload = self.gateway.take(self.token, max(0, end - time.time()))
            assert payload is not None, f"no host.address pushed to {self.name}"
            msg = self.receive(payload)
            assert msg is not None, f"a push to {self.name} that doesn't check out"
            if msg["t"] == "host.address":
                return msg

    def expect_ack(self, what):
        acks = self.acks(20)
        assert acks, f"no acknowledgement by push after {what}"
        issued = next(iter(self.identity()["push"]["issued"].values()))
        assert acks[0]["slot"] == "ios" and acks[0]["gen"] == issued["gen"], (acks, issued)
        return acks[0]

    def expect_no_ack(self, what):
        acks = self.acks(QUIET)
        assert not acks, f"the daemon acknowledged {what}: {acks}"


def held_addresses(work, slot):
    """The device addresses the daemon holds for `slot`: generation and signature. Read from
    its database, which it keeps open; read-only."""
    db = sqlite3.connect(f"file:{os.path.join(work, 'host', 'rca.db')}?mode=ro", uri=True)
    try:
        rows = db.execute("SELECT gen, address FROM device_addresses WHERE slot = ? AND gone = 0", (slot,))
        return [(gen, json.loads(address)["sig"]) for gen, address in rows]
    finally:
        db.close()


def acked_generation(work, address_sig):
    """The generation the daemon has recorded as acknowledged for its address with this
    signature, from its database (read-only)."""
    db = sqlite3.connect(f"file:{os.path.join(work, 'host', 'rca.db')}?mode=ro", uri=True)
    try:
        for acked, address in db.execute("SELECT acked_gen, address FROM host_addresses"):
            if json.loads(address)["sig"] == address_sig:
                return acked
        return None
    finally:
        db.close()


def command_result(work, command_id):
    """The result the daemon stored for a command, from its database (read-only)."""
    db = sqlite3.connect(f"file:{os.path.join(work, 'host', 'rca.db')}?mode=ro", uri=True)
    try:
        row = db.execute("SELECT result_json FROM commands_seen WHERE command_id = ?", (command_id,)).fetchone()
        return json.loads(row[0]) if row else None
    finally:
        db.close()


class Hook:
    """One hook call on the control socket, as the hook client makes it for Claude Code."""

    def __init__(self, daemon, event, fields):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect(daemon.socket)
        hook_input = {"session_id": "e2e-session", "cwd": "/Users/u/project", "prompt_id": "p1",
                      "permission_mode": "default", **fields}
        line = {"type": "hook", "agent": "claude", "event": event, "input": hook_input}
        self.sock.sendall((json.dumps(line) + "\n").encode())
        self.data = b""

    def reply(self, seconds=10):
        """The next line from the daemon."""
        self.sock.settimeout(seconds)
        while b"\n" not in self.data:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise SystemExit("the daemon closed a hook connection without an answer")
            self.data += chunk
        line, self.data = self.data.split(b"\n", 1)
        return json.loads(line)

    def close(self):
        self.sock.close()


def hook(daemon, event, fields):
    """A hook that is answered at once: its output."""
    h = Hook(daemon, event, fields)
    try:
        r = h.reply()
        assert r["type"] == "result", r
        return r.get("output")
    finally:
        h.close()


def post(url, body):
    req = urllib.request.Request(url + "/v1/push", data=body.encode(), headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=10) as r:
        assert r.status == 200


def main(work):
    gateway = FakeGateway()
    daemon = None
    try:
        daemon = Daemon(RCA, work, config=f'[push]\ngateway = "{gateway.url}"\n')
        print(f"daemon listening on {daemon.addr}, gateway at {gateway.url}")

        def log_mark():
            return len(daemon.log_text())

        def wait_log(mark, text, what):
            with deadline(10, what):
                while text not in daemon.log_text()[mark:]:
                    time.sleep(0.1)

        def to_mac(payload):
            reply = daemon.control({"type": "app", "cmd": "push", "args": {"payload": payload}})
            assert reply.get("output") == {"ok": True}, reply

        gateway.deliver_to_mac = to_mac
        gateway.mac_token = secrets.token_hex(32)

        # The Mac app's token: the daemon binds it with the challenge the "Mac app" delivers.
        reply = daemon.control({"type": "app", "cmd": "push_token",
                                "args": {"token": gateway.mac_token, "env": ENV, "topic": TOPICS["mac"],
                                         "not_after": int(time.time() * 1000) + 5000}})
        assert reply.get("output") == {"ok": True}, reply
        with deadline(30, "the Mac app's binding"):
            while True:
                status = daemon.control({"type": "app", "cmd": "status"})["output"]["push"]
                if status["state"] == "bound":
                    break
                assert status["state"] != "failed", status
                time.sleep(0.2)
        print("the Mac app's token is bound (challenge push, then confirmation)")

        device = Device(work, gateway, "e2e-device")
        device.bind()
        print("the device's token is bound (challenge push, then confirmation)")

        device.pair(daemon)
        issued = next(iter(device.identity()["push"]["issued"].values()))
        assert held_addresses(work, "ios") == [(issued["gen"], issued["address"]["sig"])], held_addresses(work, "ios")
        host = device.identity()["host"]
        assert "host_push" in host, host
        mac_address = json.loads(unb64(host["host_push"]["body"]))
        assert json.loads(unb64(mac_address["binding"]["body"]))["app"] == "mac", mac_address
        print("paired: the pairing request carried the device's address, and the answer the Mac app's for the device")

        # No channel is open: the device's push.addresses goes through the gateway.
        device.send({"t": "push.addresses"})
        assert any(app == "mac" for app, _, _ in gateway.requests), gateway.requests
        device.expect_ack("push.addresses")
        acked = next(iter(device.identity()["push"]["issued"].values()))
        assert acked["acked"] == acked["gen"], acked
        print("the Mac received a sealed push from the device through the gateway, "
              "and acknowledged the device's address with a sealed push back")

        # The device acknowledges the Mac app's address the same way.
        assert acked_generation(work, host["host_push"]["sig"]) == 0, "acknowledged before the device did"
        device.send({"t": "address.ack", "slot": "mac", "gen": mac_address["gen"]})
        with deadline(10, "the daemon to record the acknowledgement"):
            while acked_generation(work, host["host_push"]["sig"]) != mac_address["gen"]:
                time.sleep(0.1)
        print("the device acknowledged the Mac app's address by push, and the daemon recorded it")

        # A gateway (or anyone on its path) that alters the sealed message: ignored.
        body = device.sealed({"t": "push.addresses"})
        r = json.loads(unb64(json.loads(body)["request"]["body"]))
        s = r["payload"]
        flip = "A" if s[100] != "A" else "B"
        mark = log_mark()
        to_mac({"aps": {"content-available": 1}, "rca": {"v": 1, "f": r["from"], "s": s[:100] + flip + s[101:]}})
        wait_log(mark, "a sealed push didn't check out", "the tampered push to be refused")
        device.expect_no_ack("a tampered push")
        print("a tampered sealed push is ignored")

        # The same push, untouched, then again: the replay is ignored.
        post(gateway.url, body)
        device.expect_ack("the untouched push")
        mark = log_mark()
        post(gateway.url, body)
        wait_log(mark, "ignored a replayed signaling message", "the replay to be refused")
        device.expect_no_ack("a replayed push")
        print("a replayed sealed push is ignored")

        # A revoked device: its pushes still pass the gateway, but the daemon ignores them.
        other = Device(work, gateway, "e2e-other")
        other.bind()
        other.pair(daemon)
        other.send({"t": "push.addresses"})
        other.expect_ack("the other device's push.addresses")
        r = daemon.run(["devices", "revoke", "e2e-other"])
        assert r.returncode == 0, r.stderr
        mark = log_mark()
        other.send({"t": "push.addresses"})
        wait_log(mark, "ignored a sealed push from a device that isn't paired", "the revoked device's push")
        other.expect_no_ack("a revoked device's push")
        print("a revoked device's sealed push is ignored")

        # The revocation replaced the discovery key: the device still paired gets it by push,
        # with a higher epoch, in a new address (sent once a channel had a minute to take it).
        msg = device.expect_host_address(90)
        assert msg["discovery_epoch"] > host["discovery_epoch"] >= 1, (msg, host)
        assert msg["discovery_key"] != host["discovery_key"], msg
        now = device.identity()["host"]
        assert now["discovery_epoch"] == msg["discovery_epoch"] and now["discovery_key"] == msg["discovery_key"], now
        print("the device still paired got the new discovery key and its epoch by push")

        # A session turns rc on; its turn at the PC asks for an approval.
        out = hook(daemon, "UserPromptExpansion", {"command_name": "rca:on", "prompt": "/rca:on", "prompt_id": "p0"})
        assert "remote control is now ON" in json.dumps(out), out
        hook(daemon, "UserPromptSubmit", {"prompt": "/rca:on", "prompt_id": "p0"})
        stop = Hook(daemon, "Stop", {"last_assistant_message": "Remote control is on.", "prompt_id": "p0"})
        time.sleep(0.5)
        stop.close()  # Esc at the PC: the Stop hook doesn't wait for a device
        hook(daemon, "UserPromptSubmit", {"prompt": "build it"})
        tool = {"tool_name": "Bash", "tool_input": {"command": "make dist"}}
        hook(daemon, "PreToolUse", {**tool, "tool_use_id": "t1"})
        asked = len(gateway.requests)
        rule = {"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "make dist"}],
                "behavior": "allow", "destination": "localSettings"}
        approval = Hook(daemon, "PermissionRequest", {**tool, "permission_suggestions": [rule]})

        alert_payload = gateway.take(device.token, 10)
        assert alert_payload is not None, "no alert pushed to the device"
        app, _, request = gateway.requests[asked]
        assert app == "ios" and request["kind"] == "alert", request
        thread = request["alert"]["thread"]
        assert re.fullmatch(r"[a-z2-7]{26}", thread), thread
        assert request["collapse"] == f"appr:{thread}", request
        assert request["alert"]["level"] == "time-sensitive" and request["alert"]["priority"] == 10, request
        assert request["expires"] <= time.time() + 480 + 5, request
        aps = alert_payload["aps"]
        assert aps["alert"] == {"title": "rca", "body": "New activity"} and "category" not in aps, aps
        alert = device.receive(alert_payload)
        assert alert is not None, "the alert doesn't open on the device"
        event = alert["event"]
        assert alert["t"] == "alert" and alert["kind"] == "approval" and alert["complete"] is True, alert
        assert alert["title"] == "Claude · project needs approval", alert
        assert event["kind"] == "approval.requested" and event["input"] == {"command": "make dist"}, event
        assert event["session_rules"] == [{**rule, "destination": "session"}], event
        assert device.receive(alert_payload) is None, "a replayed alert opened again"
        shown = device.notify(alert_payload)
        assert shown.get("generic") is not True, shown
        assert shown["title"] == alert["title"] and shown["thread"] == thread, (shown, thread)
        assert shown["category"] == "RCA_APPROVAL" and shown["level"] == "time-sensitive", shown
        assert shown["approval"]["digest"] == event["digest"] and shown["approval"]["complete"] is True, shown
        assert shown["approval"]["session_rules"] == ["Bash(make dist)"], shown
        assert shown["actions"] == ["allow", "allow_session", "deny"], shown
        # A replay under the same collapse id shows the latest of the session's approval
        # alerts again, quietly: here, the same one.
        replayed = device.notify(alert_payload)
        assert replayed.get("generic") is not True and replayed["title"] == alert["title"], replayed
        assert replayed["level"] == "passive" and replayed["sound"] is False, replayed
        assert alert["n"] == event["n"] and alert["seq"] == event["seq"], alert
        print("the approval reached the device as a sealed time-sensitive alert, shown with its actions once verified")

        # A decision for another input than the one shown is refused; the one shown is taken.
        decide = {"t": "cmd", "op": "approval.decide", "s": event["s"], "n": event["n"], "decision": "allow"}
        wrong = {**decide, "command_id": "e2e-wrong-digest", "digest": b64(bytes(32))}
        device.send(wrong)
        with deadline(10, "the refusal of a decision for another input"):
            while command_result(work, "e2e-wrong-digest") is None:
                time.sleep(0.1)
        assert command_result(work, "e2e-wrong-digest")["code"] == "changed"
        acted = device.act(alert_payload, "allow")
        assert acted["ok"] is True, acted
        allow_id = acted["command_id"]
        again = device.act(alert_payload, "deny")
        assert again == {"ok": False, "error": "already answered from this device"}, again
        with deadline(10, "the hook to get the allow"):
            answer = approval.reply(10)
        approval.close()
        assert answer["type"] == "result", answer
        assert answer["output"]["hookSpecificOutput"]["decision"]["behavior"] == "allow", answer
        assert command_result(work, allow_id)["ok"] is True
        print("the device's Allow, taken from its verified alert as a sealed push bound to the digest, answered the hook")

        # The approval's notification is replaced by a quiet one saying what happened.
        withdrawal_payload = gateway.take(device.token, 20)
        assert withdrawal_payload is not None, "no withdrawal pushed to the device"
        request = gateway.requests[-1][2]
        assert request["collapse"] == f"appr:{thread}", request
        assert request["alert"] == {"thread": thread, "level": "passive", "priority": 5}, request
        withdrawal = device.receive(withdrawal_payload)
        assert withdrawal["kind"] == "approval.resolved" and withdrawal["body"] == "Allowed from e2e-device", withdrawal
        assert withdrawal["event"]["decision"] == "allow", withdrawal
        shown = device.notify(withdrawal_payload)
        assert shown["body"] == withdrawal["body"] and shown["thread"] == thread, shown
        assert shown["level"] == "passive" and shown["sound"] is False and "category" not in shown, shown
        # The request, replayed late, doesn't replace it, and can't be answered again.
        late = device.notify(alert_payload)
        assert late["body"] == withdrawal["body"] and late["actions"] == ["open"], late
        print("the notification was replaced by a passive withdrawal: " + withdrawal["body"])
        print("push e2e: ok")
    finally:
        gateway.close()
        if daemon:
            daemon.stop()


with tempfile.TemporaryDirectory(prefix="rca-push-e2e-") as work:
    main(work)
