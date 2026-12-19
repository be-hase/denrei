#!/usr/bin/env python3
"""End-to-end check of the internet path on one machine, through a fake gateway.

Runs a daemon and a device side, `denrei dev-client --internet`, both on `denrei-rtc` over the
loopback interface. Only a build with the `e2e-unsignaled-classes` feature can use loopback
candidates, so build one apart from the usual target directory:

    cargo build --manifest-path daemon/Cargo.toml --features e2e-unsignaled-classes --target-dir daemon/target/e2e
    python3 scripts/internet-e2e.py daemon/target/e2e/debug/denrei

With `--swift <path>`, the device is `denrei-swift-dev`, the Swift client of ios/DenreiKit, on its
own `denrei-rtc` (the static library, with the same feature, in an xcframework of its own):

    DENREI_RTC_FEATURES=e2e-unsignaled-classes scripts/build-rtc-xcframework.sh ios/build/e2e/DenreiRtc.xcframework
    DENREI_RTC_XCFRAMEWORK=../build/e2e/DenreiRtc.xcframework swift build --package-path ios/DenreiKit --scratch-path ios/DenreiKit/.build-e2e
    python3 scripts/internet-e2e.py daemon/target/e2e/debug/denrei --swift ios/DenreiKit/.build-e2e/debug/denrei-swift-dev

It binds its own APNs token at the fake gateway, so the daemon's answer reaches it as a push.
With `--pair-over-internet` as well, it also pairs over the internet path (a `pair.offer` with
the link's pairing address), which needs a daemon that answers pairing offers.

The script plays the Mac app (it hands the daemon an APNs token and delivers the pushes for
that token over the control socket) and the device's APNs (it hands the device the pushes
for its token). The fake gateway issues bindings through challenge pushes and routes push
requests by the token in the address; it checks no signatures (push-e2e.py covers what the
gateway checks).

It pairs the device over the local path, then checks that the device's `rtc.offer`, sent
through the gateway, gets an `rtc.answer` back the same way, that the data channel opens and
carries the channel handshake to a `welcome`, and that the daemon's status and `denrei doctor`
report the internet path's last attempt. It then moves a channel between the paths while
events stream: from the internet path to the local one, and after a broken
connection back to a new data channel, each time without a handshake, and checks that every
event arrives once, in order.

Everything lives in a temporary directory; nothing touches your own denrei setup.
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
from e2e_support import Daemon, deadline, hook, read_until, spawn

parser = argparse.ArgumentParser(description="End-to-end check of the internet path.")
parser.add_argument("denrei", help="a denrei binary built with --features e2e-unsignaled-classes")
parser.add_argument("--swift", metavar="PATH", help="use this denrei-swift-dev as the device")
parser.add_argument("--pair-over-internet", action="store_true",
                    help="with --swift: pair over the internet path too (the daemon must answer pair.offer)")
ARGS = parser.parse_args()
DENREI = os.path.abspath(ARGS.denrei)
SWIFT = ARGS.swift and os.path.abspath(ARGS.swift)
if ARGS.pair_over_internet and not SWIFT:
    parser.error("--pair-over-internet needs --swift")
# denrei-rtc on loopback, which only a test build allows.
RTC_CONFIG = json.dumps({"stun": [], "interfaces": ["lo0"], "e2e_allow_unsignaled_classes": True})

ENV = "sandbox"
TOPICS = {"mac": "com.example.denrei.mac", "ios": "com.example.denrei"}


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
        payload = {"aps": {"content-available": 1}, "denrei": {"v": 1, "bind": {"c": b64(c), "t": t}}}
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
        if r.get("urgent") and binding["app"] == "mac":
            aps = {"alert": {"title": "denrei", "body": "A device is connecting"}, "content-available": 1}
        elif r.get("urgent"):
            aps = {"alert": {"title": "denrei", "loc-key": "Your Mac answered"}, "content-available": 1,
                   "mutable-content": 1}
        payload = {"aps": aps, "denrei": {"v": 1, "f": r["from"], "s": r["payload"]}}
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


STDIN = threading.Lock()


def write_line(proc, line):
    """One line to `proc`'s stdin, whole, whichever thread writes."""
    with STDIN:
        proc.stdin.write(line + "\n")
        proc.stdin.flush()


def feed(proc, gateway, token):
    """Plays the device's APNs: every push for `token` goes to `proc`'s stdin while it runs.
    Returns a function that stops the feeder and waits until it has."""
    stopped = threading.Event()

    def run():
        while proc.poll() is None and not stopped.is_set():
            payload = gateway.take(token, 0.5)
            if payload is not None:
                try:
                    write_line(proc, json.dumps(payload))
                except (BrokenPipeError, ValueError):
                    return
    thread = threading.Thread(target=run, daemon=True)
    thread.start()

    def stop():
        stopped.set()
        thread.join()
    return stop


def confirm_pairing(pair, dev, prefix):
    """Compares the words at both ends, then confirms at `denrei pair`."""
    words_mac = read_until(pair, lambda l: l.startswith("Words:"), "the words").split(":", 1)[1].strip()
    words_dev = read_until(dev, lambda l: l.startswith(prefix), "the device words", seconds=40)
    words_dev = words_dev.split(":", 1)[1].strip() if prefix.startswith("Words") else words_dev.strip()
    assert words_mac == words_dev, (words_mac, words_dev)
    pair.stdin.write("y\n")
    pair.stdin.flush()
    assert pair.wait(timeout=30) == 0, pair.stdout.read()
    assert dev.wait(timeout=30) == 0, dev.stdout.read()


def dev_client(work, daemon, gateway):
    # Paired over the local path while the Mac app has a binding, so the answer carries
    # the Mac app's address for the device.
    dev_env = dict(os.environ, DENREI_HOME=os.path.join(work, "dev"),
                   DENREI_CONTROL_SOCK=os.path.join(work, "dev.sock"), NO_PROXY="127.0.0.1,localhost")
    pair = spawn([DENREI, "pair"], daemon.env)
    link = read_until(pair, lambda l: l.startswith("denrei://pair"), "the link").strip()
    dev = spawn([DENREI, "dev-client", "--pair", link, "--addr", daemon.addr, "--name", "e2e-device"], dev_env)
    confirm_pairing(pair, dev, "    ")
    print("paired over the local path")

    token = secrets.token_hex(32)
    client = spawn([DENREI, "dev-client", "--internet", "--token", token], dev_env)
    line = read_until(client, lambda l: l.startswith('{"push"'), "the offer")
    post(gateway.url, json.loads(line)["push"])
    print("the device's rtc.offer went through the gateway to the Mac app")
    feed(client, gateway, token)
    opened = read_until(client, lambda l: l.startswith('{"open"'), "the data channel", seconds=30)
    print(f"the daemon answered through the gateway, and the data channel opened ({json.loads(opened)['open']})")
    welcome = json.loads(read_until(client, lambda l: l.startswith('{"welcome"'), "the welcome"))
    assert welcome["welcome"]["t"] == "welcome", welcome
    assert client.wait(timeout=10) == 0, client.stdout.read()
    print("the channel handshake ran on the data channel, and the device got its welcome")
    switch_paths(daemon, gateway, dev_env, token)


def switch_paths(daemon, gateway, dev_env, token):
    """A channel made on the internet path moves to the local path and back while events
    stream, without a handshake; every event arrives once, in order."""
    handshakes = daemon.log_text().count("device connected")
    client = spawn([DENREI, "dev-client", "--internet", "--token", token, "--switch", "--addr", daemon.addr],
                   dev_env)
    post(gateway.url, json.loads(read_until(client, lambda l: l.startswith('{"push"'), "the offer"))["push"])
    feed(client, gateway, token)
    read_until(client, lambda l: l.startswith('{"welcome"'), "the welcome", seconds=40)
    move_mid_stream(daemon, gateway, client, handshakes, posts_offers=True)


def move_mid_stream(daemon, gateway, client, handshakes, posts_offers):
    """Moves the channel of `client`, open on the internet path, to the local path and back
    while events stream. `posts_offers`: the client prints its offers for the script to post
    (the Swift client posts its own)."""
    hook(daemon, "UserPromptExpansion", {"command_name": "denrei:on", "prompt": "/denrei:on", "prompt_id": "p0"})
    hook(daemon, "UserPromptSubmit", {"prompt": "/denrei:on", "prompt_id": "p0"})
    seqs, finished = [], []

    def tools(names):
        for n in names:
            hook(daemon, "PostToolUse", {"tool_name": "Read", "tool_input": {"file_path": f"/tmp/e2e-{n}"},
                                         "tool_use_id": f"t{n}"})

    def collect(done):
        def pred(line):
            if line.startswith("{"):
                msg = json.loads(line)
                if msg.get("t") == "event" and msg.get("s") == "claude:e2e-session":
                    seqs.append(msg["seq"])
                    if msg.get("kind") == "tool.finished":
                        finished.append(msg.get("tool_use_id"))
                return done(msg)
            return False
        return pred

    # Internet to local, with events still on their way over the data channel.
    tools(range(0, 10))
    write_line(client, "/resume local")
    tools(range(10, 15))
    read_until(client, collect(lambda m: m.get("resumed") == "local"), "the move to the local path")
    # The connection breaks; events go on meanwhile; then back to a new data channel.
    tools(range(15, 20))
    write_line(client, "/drop")
    time.sleep(0.5)
    tools(range(20, 25))
    write_line(client, "/resume internet")
    if posts_offers:
        offer = read_until(client, collect(lambda m: "push" in m), "the second offer")
        post(gateway.url, json.loads(offer)["push"])
    read_until(client, collect(lambda m: m.get("resumed") == "internet"), "the move back to the internet path",
               seconds=40)
    tools(range(25, 30))
    tools(["last"])
    read_until(client, collect(lambda m: m.get("t") == "event" and m.get("tool_use_id") == "tlast"),
               "the last event")
    assert seqs == list(range(seqs[0], seqs[0] + len(seqs))), seqs
    assert finished == [f"t{n}" for n in range(30)] + ["tlast"], finished
    log = daemon.log_text()
    assert log.count("device channel resumed") >= 2, log[-3000:]
    assert log.count("device connected") == handshakes + 1, "a handshake besides the first"
    write_line(client, "/quit")
    client.wait(timeout=10)
    print(f"the channel moved from the internet path to the local one and back mid-stream: {len(seqs)} events, "
          "each once, in order, with no new handshake")


def swift_device(work, daemon, gateway):
    env = dict(os.environ, NO_PROXY="127.0.0.1,localhost")
    d = os.path.join(work, "swift-device")
    token = secrets.token_hex(32)
    bind = spawn([SWIFT, "bind", "--dir", d, "--gateway", gateway.url, "--token", token, "--env", ENV,
                  "--topic", TOPICS["ios"]], env)
    read_until(bind, lambda l: '"bind.requested"' in l, "the device's bind request")
    challenge = gateway.take(token, 10)
    assert challenge and "bind" in challenge["denrei"], challenge
    bind.stdin.write(json.dumps(challenge) + "\n")
    bind.stdin.flush()
    assert json.loads(read_until(bind, lambda l: l.startswith("{"), "the device's binding")).get("ok") is True
    assert bind.wait(timeout=10) == 0
    print("the device's token is bound")

    pair = spawn([DENREI, "pair"], daemon.env)
    link = read_until(pair, lambda l: l.startswith("denrei://pair"), "the link").strip()
    if ARGS.pair_over_internet:
        assert "pa=" in link, f"the link has no pairing address: {link}"
        dev = spawn([SWIFT, "pair", link, "--internet", "--gateway", gateway.url, "--rtc-config", RTC_CONFIG,
                     "--dir", d, "--name", "e2e-swift"], env)
        stop_pair_feeding = feed(dev, gateway, token)
        confirm_pairing(pair, dev, "Words:")
        stop_pair_feeding()
        print("paired over the internet path: pair.offer, its answer, and the pairing handshake on the data channel")
        status = daemon.control({"type": "app", "cmd": "status"})["output"]["internet"]
        assert status["last"]["mode"] == "pairing" and status["last"]["result"] == "connected", status
    else:
        dev = spawn([SWIFT, "pair", link, "--addr", daemon.addr, "--dir", d, "--name", "e2e-swift"], env)
        confirm_pairing(pair, dev, "Words:")
        print("paired over the local path")

    client = spawn([SWIFT, "connect", "--internet", "--dir", d, "--gateway", gateway.url,
                    "--rtc-config", RTC_CONFIG], env)
    stop_feeding = feed(client, gateway, token)
    read_until(client, lambda l: '"offer.sent"' in l, "the offer")
    print("the device's rtc.offer went through the gateway to the Mac app")
    opened = read_until(client, lambda l: l.startswith('{"open"'), "the data channel", seconds=30)
    print(f"the daemon answered through the gateway, and the data channel opened ({json.loads(opened)['open']})")
    welcome = json.loads(read_until(client, lambda l: '"t":"welcome"' in l, "the welcome"))
    assert welcome["t"] == "welcome", welcome
    assert client.wait(timeout=10) == 0, client.stdout.read()
    print("the channel handshake ran on the data channel, and the device got its welcome")

    # The first client's feeder takes no push meant for the next one.
    stop_feeding()
    handshakes = daemon.log_text().count("device connected")
    client = spawn([SWIFT, "connect", "--internet", "--dir", d, "--gateway", gateway.url,
                    "--rtc-config", RTC_CONFIG, "--switch", "--addr", daemon.addr], env)
    feed(client, gateway, token)
    read_until(client, lambda l: '"t":"welcome"' in l, "the welcome", seconds=40)
    move_mid_stream(daemon, gateway, client, handshakes, posts_offers=False)


def main(work):
    gateway = FakeGateway()
    daemon = None
    try:
        config = (f'[push]\ngateway = "{gateway.url}"\n\n'
                  '[transport]\nstun = []\ne2e_allow_unsignaled_classes = true\n')
        daemon = Daemon(DENREI, work, config=config)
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

        if SWIFT:
            swift_device(work, daemon, gateway)
        else:
            dev_client(work, daemon, gateway)

        internet = daemon.control({"type": "app", "cmd": "status"})["output"]["internet"]
        assert internet["last"]["result"] == "connected" and internet["last"]["mode"] == "device", internet
        doctor = daemon.run(["doctor"]).stdout
        assert "ok    internet path:" in doctor, doctor
        print("the status and denrei doctor report the attempt")
        print("internet e2e: ok")
    finally:
        gateway.close()
        if daemon:
            daemon.stop()


with tempfile.TemporaryDirectory(prefix="denrei-net-") as work:
    main(work)
