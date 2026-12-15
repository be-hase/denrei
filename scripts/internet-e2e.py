#!/usr/bin/env python3
"""End-to-end check of the internet path on one machine, through a fake gateway.

Runs a daemon and a device side, `rca dev-client --internet`, both on `rca-rtc` over the
loopback interface. Only a build with the `e2e-unsignaled-classes` feature can use loopback
candidates, so build one apart from the usual target directory:

    cargo build --manifest-path daemon/Cargo.toml --features e2e-unsignaled-classes --target-dir daemon/target/e2e
    python3 scripts/internet-e2e.py daemon/target/e2e/debug/rca

The script plays the Mac app (it hands the daemon an APNs token and delivers the pushes for
that token over the control socket) and the device's APNs (it hands the device the pushes
for its token). The fake gateway issues bindings through challenge pushes and routes push
requests by the token in the address; it checks no signatures (push-e2e.py covers what the
gateway checks).

It pairs the device over the local path, then checks that the device's `rtc.offer`, sent
through the gateway, gets an `rtc.answer` back the same way, that the data channel opens and
carries the channel handshake to a `welcome`, and that the daemon's status and `rca doctor`
report the internet path's last attempt.

Everything lives in a temporary directory; nothing touches your own rca setup.
"""

import argparse
import base64
import hashlib
import http.server
import json
import os
import secrets
import sys
import tempfile
import threading
import time
import urllib.request

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, read_until, spawn

parser = argparse.ArgumentParser(description="End-to-end check of the internet path.")
parser.add_argument("rca", help="an rca binary built with --features e2e-unsignaled-classes")
ARGS = parser.parse_args()
RCA = os.path.abspath(ARGS.rca)

ENV = "sandbox"
TOPICS = {"mac": "com.example.rca.mac", "ios": "com.example.rca"}


def b64(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def unb64(text):
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


class FakeGateway:
    """Bindings through challenge pushes, and pushes routed by token: those for the Mac
    app's token go to `deliver_to_mac`, the others wait in an inbox per token."""

    def __init__(self):
        self.lock = threading.Condition()
        self.inbox = {}
        self.deliver_to_mac = None
        self.mac_token = None
        fake = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length))
                route = {"/v1/bind": fake.bind, "/v1/bind/confirm": fake.confirm,
                         "/v1/push": fake.push}.get(self.path)
                status, answer, then = route(body) if route else (404, {"error": "not found"}, None)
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
        if token == self.mac_token:
            self.deliver_to_mac(payload)
        else:
            with self.lock:
                self.inbox.setdefault(token, []).append(payload)
                self.lock.notify_all()

    def bind(self, req):
        c, t = secrets.token_bytes(32), int(time.time())
        payload = {"aps": {"content-available": 1}, "rca": {"v": 1, "bind": {"c": b64(c), "t": t}}}
        return 202, {"ok": True}, lambda: self.apns(req["token"], payload)

    def confirm(self, req):
        t = req["t"]
        body = json.dumps({"v": 1, "token": req["token"], "app": req["app"], "env": ENV,
                           "topic": TOPICS[req["app"]], "owner": req["owner"], "issued": t,
                           "expires": t + 400 * 86_400}, separators=(",", ":"))
        return 200, {"binding": {"body": b64(body.encode()),
                                 "sig": b64(hashlib.sha512(body.encode()).digest())}}, None

    def push(self, req):
        address = json.loads(unb64(req["address"]["body"]))
        binding = json.loads(unb64(address["binding"]["body"]))
        r = json.loads(unb64(req["request"]["body"]))
        aps = {"content-available": 1}
        if r.get("urgent"):
            text = "A device is connecting" if binding["app"] == "mac" else "Your Mac answered"
            aps = {"alert": {"title": "rca", "body": text}, "content-available": 1}
        payload = {"aps": aps, "rca": {"v": 1, "f": r["from"], "s": r["payload"]}}
        return 200, {"ok": True}, lambda: self.apns(binding["token"], payload)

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


def post(url, body):
    req = urllib.request.Request(url + "/v1/push", data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=10) as r:
        assert r.status == 200


def main(work):
    gateway = FakeGateway()
    daemon = None
    try:
        config = (f'[push]\ngateway = "{gateway.url}"\n\n'
                  '[transport]\nstun = []\ne2e_allow_unsignaled_classes = true\n')
        daemon = Daemon(RCA, work, config=config)
        print(f"daemon listening on {daemon.addr}, gateway at {gateway.url}")

        def to_mac(payload):
            reply = daemon.control({"type": "app", "cmd": "push", "args": {"payload": payload}})
            assert reply.get("output") == {"ok": True}, reply

        gateway.deliver_to_mac = to_mac
        gateway.mac_token = secrets.token_hex(32)
        reply = daemon.control({"type": "app", "cmd": "push_token",
                                "args": {"token": gateway.mac_token, "env": ENV, "topic": TOPICS["mac"],
                                         "not_after": int(time.time() * 1000) + 5000}})
        assert reply.get("output") == {"ok": True}, reply
        with deadline(30, "the Mac app's binding"):
            while True:
                status = daemon.control({"type": "app", "cmd": "status"})["output"]
                if status["push"]["state"] == "bound":
                    break
                assert status["push"]["state"] != "failed", status
                time.sleep(0.2)
        assert status["internet"]["enabled"] is True, status["internet"]
        print("the Mac app's token is bound: the internet path is on")

        # Paired over the local path while the Mac app has a binding, so the answer carries
        # the Mac app's address for the device.
        dev_env = dict(os.environ, RCA_HOME=os.path.join(work, "dev"),
                       RCA_CONTROL_SOCK=os.path.join(work, "dev.sock"), NO_PROXY="127.0.0.1,localhost")
        pair = spawn([RCA, "pair"], daemon.env)
        link = read_until(pair, lambda l: l.startswith("rca://pair"), "the link").strip()
        dev = spawn([RCA, "dev-client", "--pair", link, "--addr", daemon.addr, "--name", "e2e-device"], dev_env)
        words_mac = read_until(pair, lambda l: l.startswith("Words:"), "the words").split(":", 1)[1].strip()
        words_dev = read_until(dev, lambda l: l.startswith("    "), "the device words").strip()
        assert words_mac == words_dev, (words_mac, words_dev)
        pair.stdin.write("y\n")
        pair.stdin.flush()
        assert pair.wait(timeout=30) == 0, pair.stdout.read()
        assert dev.wait(timeout=30) == 0, dev.stdout.read()
        print("paired over the local path")

        token = secrets.token_hex(32)
        client = spawn([RCA, "dev-client", "--internet", "--token", token], dev_env)
        line = read_until(client, lambda l: l.startswith('{"push"'), "the offer")
        post(gateway.url, json.loads(line)["push"])
        print("the device's rtc.offer went through the gateway to the Mac app")

        # The device's APNs: every push for its token, until it has connected.
        def device_apns():
            while client.poll() is None:
                payload = gateway.take(token, 0.5)
                if payload is not None:
                    try:
                        client.stdin.write(json.dumps(payload) + "\n")
                        client.stdin.flush()
                    except (BrokenPipeError, ValueError):
                        return

        threading.Thread(target=device_apns, daemon=True).start()
        opened = read_until(client, lambda l: l.startswith('{"open"'), "the data channel", seconds=30)
        print(f"the daemon answered through the gateway, and the data channel opened ({json.loads(opened)['open']})")
        welcome = json.loads(read_until(client, lambda l: l.startswith('{"welcome"'), "the welcome"))
        assert welcome["welcome"]["t"] == "welcome", welcome
        assert client.wait(timeout=10) == 0, client.stdout.read()
        print("the channel handshake ran on the data channel, and the device got its welcome")

        internet = daemon.control({"type": "app", "cmd": "status"})["output"]["internet"]
        assert internet["last"]["result"] == "connected" and internet["last"]["mode"] == "device", internet
        doctor = daemon.run(["doctor"]).stdout
        assert "ok    internet path:" in doctor, doctor
        print("the status and rca doctor report the attempt")
        print("internet e2e: ok")
    finally:
        gateway.close()
        if daemon:
            daemon.stop()


with tempfile.TemporaryDirectory(prefix="rca-net-") as work:
    main(work)
