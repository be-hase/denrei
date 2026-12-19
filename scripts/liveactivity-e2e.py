#!/usr/bin/env python3
"""End-to-end check of Live Activities: what the daemon pushes for them, through the gateway.

Runs a daemon whose gateway is a fake on this machine, which plays the push gateway and
APNs: it checks every request as the gateway does and turns it into the APNs request the
gateway would make, which the script compares in full. The device is `denrei dev-client
--device`, which signs the addresses of made-up Live Activity tokens, as the app does for the
tokens iOS gives it; their bindings come from the fake's `/v1/bind/child`, signed for with
the device's key under an `ios` binding the fake issued it. Sessions are driven through
their hooks, as Claude Code would.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    python3 scripts/liveactivity-e2e.py daemon/target/debug/denrei

It checks that an activity's token gets the session's state at once, that a state change
goes at once (needing you at priority 10) while a new tool waits for the 15-second
coalescing, that rc off ends the activity and dismisses it, that a session that needs you
starts an activity on a device that wants it and is in the background, with a reference
only the device can open, that the started activity's token is taken with it, and that
an activity ended on the device stays ended, and revoking the device ends its activities.

The fake gateway (`FakeGateway`) and the checks of the APNs requests can be used from
another script that plays the device differently; `main` is run only from the command line.

With `--real-gateway`, the gateway is the Worker itself (gateway/src), run locally in
workerd by gateway/scripts/local-worker.mjs, and only APNs is played by the script (see
real_gateway.py). The device's `ios` binding then comes from a real challenge, and its child
bindings and every push go through the Worker; the same comparisons are made on the APNs
requests the Worker sends. It needs Node.js and `npm ci` in gateway/.

Everything lives in a temporary directory; nothing touches your own denrei setup. It takes
about a minute, most of it the coalescing wait.
"""

import argparse
import hashlib
import http.server
import json
import os
import re
import secrets
import sys
import tempfile
import threading
import time

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
import urllib.request

from e2e_support import (Daemon, Hook, b64, canonical_b64, hook, p256_public, p256_sign, p256_verify,
                         pair_dev_client, read_until, spawn, unb64)

DENREI = None  # the denrei binary, set by the command line

ENV = "sandbox"
TOPIC = "com.example.denrei"
BINDING_LIFETIME = 400 * 86_400
# How long the daemon gets to push before its silence counts as not pushing.
QUIET = 3
# How long after its timestamp each push expires.
EXPIRES_IN = 480
# How far ahead of the clock the daemon lets an activity's push timestamps run.
MAX_AHEAD = 10
# The gateway's limits: the longest an APNs push is kept, and the clock difference allowed.
MAX_EXPIRY = 600
CLOCK_SKEW = 60
CHALLENGE_LIFETIME = 600
CHILD_APPS = ("ios-liveactivity", "ios-start")


def lp(text):
    data = text.encode()
    return len(data).to_bytes(2, "big") + data


def child_message(parent_sig, app, token, t):
    """What the owner signs for a child binding (gateway/src/canonical.ts)."""
    return b"denrei-bind-child/1" + lp(parent_sig) + lp(app) + lp(token) + t.to_bytes(8, "big")


def unix_time(o, key, where):
    v = o.get(key)
    if not isinstance(v, int) or isinstance(v, bool) or not 0 <= v <= 2**53 - 1:
        raise Refused(400, f"{where}.{key}: not a Unix time")
    return v


class Refused(Exception):
    def __init__(self, status, message):
        super().__init__(message)
        self.status = status


def only_for(p, key, allowed, event):
    if key in p and not allowed:
        raise Refused(400, f"request.payload.{key}: not for {event}")


class FakeGateway:
    """The gateway and APNs in one, for Live Activity tokens: it issues the bindings itself
    (with a made-up signature), takes child binding requests (`/v1/bind/child`) under them,
    and takes `liveactivity` push requests, checking what a real gateway checks. Each
    accepted push is kept as the APNs request it would make."""

    def __init__(self):
        self.lock = threading.Condition()
        self.bindings = {}  # sig -> body text
        self.inbox = []  # (app, token, APNs request)
        self.refused = []  # every refusal, which the daemon should never cause
        self.stamps = {}  # token -> the latest timestamp pushed to it
        fake = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self):
                try:
                    length = int(self.headers.get("Content-Length", "0"))
                    if length > 8 * 1024:
                        raise Refused(413, "too large")
                    body = json.loads(self.rfile.read(length))
                    if self.path == "/v1/push":
                        status, answer = fake.push(body)
                    elif self.path == "/v1/bind/child":
                        status, answer = fake.child(body)
                    else:
                        raise Refused(404, "not found")
                except Refused as e:
                    status, answer = e.status, {"error": str(e)}
                except (ValueError, KeyError, TypeError) as e:
                    status, answer = 400, {"error": f"malformed: {e}"}
                if status != 200:
                    with fake.lock:
                        fake.refused.append(answer)
                data = json.dumps(answer).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *_):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()

    def issue(self, token, app, owner):
        """A binding of `token` for `app` to `owner`, as the gateway issues a child binding."""
        t = int(time.time())
        binding = self.make(token, app, owner, t, t + BINDING_LIFETIME)
        return json.dumps(binding, separators=(",", ":"))

    def known(self, binding):
        with self.lock:
            return self.bindings.get(binding["sig"]) == binding["body"]

    def child(self, req):
        """`/v1/bind/child`: a binding for a Live Activity token under the owner's `ios`
        binding, signed for by the owner."""
        token, app, parent, sig = req["token"], req["app"], req["parent"], req["sig"]
        t = unix_time(req, "t", "child")
        if not isinstance(token, str) or not re.fullmatch(r"(?:[0-9a-f]{2}){16,256}", token):
            raise Refused(400, "child.token: not a lowercase hex APNs token")
        if app not in CHILD_APPS:
            raise Refused(400, "child.app: not a Live Activity token")
        if not self.known(parent):
            raise Refused(403, "unknown binding")
        pb = json.loads(unb64(parent["body"]))
        now = int(time.time())
        if pb["app"] != "ios":
            raise Refused(403, "child.parent: not an ios binding")
        if now >= pb["expires"]:
            raise Refused(403, "child.parent: expired")
        if not (t <= now + CLOCK_SKEW and now - t < CHALLENGE_LIFETIME):
            raise Refused(403, "child.t: not fresh")
        if not p256_verify(pb["owner"], child_message(parent["sig"], app, token, t), sig):
            raise Refused(403, "child signature")
        binding = self.make(token, app, pb["owner"], t, min(t + BINDING_LIFETIME, pb["expires"]))
        return 200, {"binding": binding}

    def parent_binding(self, token, secret):
        """The owner's `ios` binding of `token` (a dict), issued without a challenge."""
        return json.loads(self.issue(token, "ios", p256_public(secret)))

    def make(self, token, app, owner, issued, expires):
        body = json.dumps({"v": 1, "token": token, "app": app, "env": ENV, "topic": TOPIC, "owner": owner,
                           "issued": issued, "expires": expires}, separators=(",", ":"))
        binding = {"body": b64(body.encode()), "sig": b64(hashlib.sha512(body.encode()).digest())}
        with self.lock:
            self.bindings[binding["sig"]] = binding["body"]
        return binding

    def push(self, req):
        address, request = req["address"], req["request"]
        a = json.loads(unb64(address["body"]))
        for key in ("gen", "expires"):
            unix_time(a, key, "address")
        binding = a["binding"]
        if not self.known(binding):
            raise Refused(403, "unknown binding")
        bind = json.loads(unb64(binding["body"]))
        if not p256_verify(bind["owner"], b"denrei-push-address/1" + address["body"].encode(), address["sig"]):
            raise Refused(403, "the address's signature does not check out")
        r = json.loads(unb64(request["body"]))
        if canonical_b64(r.get("id"), 16) is None:
            raise Refused(400, "request.id: not 16 bytes")
        if r["address_sig"] != address["sig"]:
            raise Refused(403, "the request names another address")
        if not p256_verify(a["sender"], b"denrei-push-request/1" + request["body"].encode(), request["sig"]):
            raise Refused(403, "the request's signature does not check out")
        now = int(time.time())
        unix_time(r, "expires", "request")
        if not (now < r["expires"] <= now + MAX_EXPIRY + CLOCK_SKEW) or now >= min(a["expires"], bind["expires"]):
            raise Refused(403, "expired")
        # Live Activity pushes go only to addresses for peers (a pairing address takes only
        # sealed pushes).
        if a.get("purpose") != "peer":
            raise Refused(403, "a pairing address allows only sealed pushes")
        if r["kind"] != "liveactivity":
            raise Refused(403, f"a binding for {bind['app']} doesn't take {r['kind']} pushes")
        for key in ("from", "urgent", "alert"):
            if key in r:
                raise Refused(400, f"request.{key}: not for liveactivity")
        p = r["payload"]
        event = p["event"]
        if event not in ("start", "update", "end"):
            raise Refused(400, "request.payload.event: unknown")
        unix_time(p, "timestamp", "request.payload")
        for key in ("stale", "dismiss"):
            if key in p:
                unix_time(p, key, "request.payload")
        app = bind["app"]
        if app == "ios-start" and event != "start" or app == "ios-liveactivity" and event == "start" \
                or app not in ("ios-start", "ios-liveactivity"):
            raise Refused(403, f"a binding for {app} doesn't take {event} events")
        known_keys = {"event", "timestamp", "content-state", "priority", "stale", "dismiss", "relevance",
                      "attributes-type", "attributes", "alert", "input-push-token"}
        if set(p) - known_keys:
            raise Refused(400, f"request.payload: unknown {sorted(set(p) - known_keys)}")
        only_for(p, "stale", event != "end", event)
        only_for(p, "dismiss", event == "end", event)
        only_for(p, "relevance", event != "end", event)
        only_for(p, "alert", event != "end", event)
        for key in ("attributes-type", "attributes", "input-push-token"):
            only_for(p, key, event == "start", event)
        if event == "start" and not ("attributes-type" in p and "attributes" in p and "alert" in p):
            raise Refused(400, "request.payload: start needs attributes-type, attributes and alert")
        if "relevance" in p and not (isinstance(p["relevance"], int) and 0 <= p["relevance"] <= 100):
            raise Refused(400, "request.payload.relevance: not an integer from 0 to 100")
        priority = p.get("priority", 5)
        if priority not in (5, 10):
            raise Refused(400, "request.payload.priority: 5 or 10")
        aps = {"timestamp": p["timestamp"], "event": event, "content-state": p["content-state"]}
        for ours, theirs in (("stale", "stale-date"), ("relevance", "relevance-score"),
                             ("dismiss", "dismissal-date"), ("attributes-type", "attributes-type"),
                             ("attributes", "attributes"), ("alert", "alert")):
            if ours in p:
                aps[theirs] = p[ours]
        if p.get("input-push-token"):
            aps["input-push-token"] = 1
        payload = {"aps": aps}
        if len(json.dumps(payload, separators=(",", ":"), ensure_ascii=False).encode()) > 4096:
            raise Refused(413, "the APNs payload is larger than 4 KB")
        # The gateway's expiration: the earliest of the request's, 600 s on, the address's and
        # the binding's.
        expires = min(r["expires"], now + MAX_EXPIRY, a["expires"], bind["expires"])
        apns = {"push-type": "liveactivity", "priority": priority, "topic": f"{TOPIC}.push-type.liveactivity",
                "expires": expires, "payload": payload}
        with self.lock:
            # Not the gateway's check but ActivityKit's: an activity takes only content newer
            # than what it shows, so the daemon's pushes to one token go with later timestamps.
            if p["timestamp"] <= self.stamps.get(bind["token"], -1):
                raise Refused(409, "request.payload.timestamp: not later than the last one to this token")
            self.stamps[bind["token"]] = p["timestamp"]
            self.inbox.append((app, bind["token"], apns))
            self.lock.notify_all()
        return 200, {"ok": True}

    def take(self, seconds):
        """The next APNs request within `seconds`: (app, token, request), or None."""
        end = time.time() + seconds
        with self.lock:
            while not self.inbox:
                left = end - time.time()
                if left <= 0:
                    return None
                self.lock.wait(left)
            return self.inbox.pop(0)

    def expect(self, token, what, seconds=10):
        got = self.take(seconds)
        assert got is not None, f"no push for {what}"
        assert got[1] == token, (what, got)
        return got[2]

    def expect_none(self, what, seconds=QUIET):
        got = self.take(seconds)
        assert got is None, f"an unexpected push ({what}): {got}"


class RealGateway:
    """The gateway Worker itself (real_gateway.LocalWorker), with the same face as
    FakeGateway: each push the Worker sends to APNs is kept as the APNs request it is
    (LocalWorker checks it against the push request it came from), and the device's `ios`
    binding comes from a real challenge."""

    def __init__(self):
        from real_gateway import LocalWorker, apns_request

        fake = self
        self.inbox = []
        self.stamps = {}
        self.challenges = {}  # token -> the challenge pushed to it

        class Worker(LocalWorker):
            def apns_answer(self, call):
                if call.request[0] == "push":
                    # Not the gateway's check but ActivityKit's, as in FakeGateway.
                    ts = call.payload["aps"].get("timestamp", -1)
                    if ts <= fake.stamps.get(call.token, -1):
                        self.problems.append(f"timestamp not later than the last one to this token: {call}")
                        return 400, "BadRequest"
                    fake.stamps[call.token] = ts
                return 200, None

            def accepted(self, call):
                if call.request[0] == "bind":
                    fake.challenges[call.token] = call.payload["denrei"]["bind"]
                else:
                    fake.inbox.append((call.request[1], call.token, apns_request(call)))

        self.worker = Worker()
        self.lock = self.worker.lock
        self.url = self.worker.url
        self.refused = self.worker.refused
        # Requests to APNs that don't check out, and failures on the way.
        self.problems = self.worker.problems

    def close(self):
        self.worker.close()

    take = FakeGateway.take
    expect_none = FakeGateway.expect_none

    def expect(self, token, what, seconds=30):
        # Longer than FakeGateway's: each push goes through the Worker, which can be slow
        # on a loaded machine.
        return FakeGateway.expect(self, token, what, seconds)

    def _post(self, path, body):
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        req = urllib.request.Request(self.url + path, data=json.dumps(body).encode(),
                                     headers={"Content-Type": "application/json"}, method="POST")
        with opener.open(req, timeout=10) as resp:
            return resp.status, json.loads(resp.read())

    def parent_binding(self, token, secret):
        """The owner's `ios` binding of `token` (a dict), through the challenge."""
        owner = p256_public(secret)
        status, _ = self._post("/v1/bind", {"token": token, "app": "ios", "owner": owner})
        assert status == 202, status
        with self.lock:
            end = time.time() + 10
            while token not in self.challenges:
                left = end - time.time()
                assert left > 0, "no challenge pushed"
                self.lock.wait(left)
            ch = self.challenges.pop(token)
        sig = p256_sign(secret, b"denrei-bind-confirm/1" + unb64(ch["c"]))
        status, answer = self._post("/v1/bind/confirm", {"token": token, "app": "ios", "owner": owner,
                                                         "t": ch["t"], "c": ch["c"], "sig": sig})
        assert status == 200, answer
        return answer["binding"]


class Owner:
    """The device's side of child bindings: its `ios` binding (issued by the fake), and its
    key to sign for Live Activity tokens under it, as the app does."""

    def __init__(self, gateway, secret):
        self.gateway, self.secret = gateway, secret
        self.key = p256_public(secret)
        self.parent = gateway.parent_binding(secrets.token_hex(32), secret)

    def bind(self, token, app="ios-liveactivity"):
        """The binding of a token, as `/v1/bind/child` gives it: JSON text."""
        t = int(time.time())
        req = {"token": token, "app": app, "parent": self.parent, "t": t,
               "sig": p256_sign(self.secret, child_message(self.parent["sig"], app, token, t))}
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        http_req = urllib.request.Request(f"{self.gateway.url}/v1/bind/child", data=json.dumps(req).encode(),
                                          headers={"Content-Type": "application/json"}, method="POST")
        with opener.open(http_req, timeout=10) as resp:
            binding = json.loads(resp.read())["binding"]
        return json.dumps(binding, separators=(",", ":"))


def check_times(apns, before, after):
    """The push's times: its timestamp is now (or a little later: each activity's pushes get
    increasing timestamps), it expires 8 minutes on, and goes stale an hour on."""
    aps = apns["payload"]["aps"]
    assert before <= aps["timestamp"] <= after + MAX_AHEAD, (aps, before, after)
    assert apns["expires"] == aps["timestamp"] + EXPIRES_IN, apns
    if "stale-date" in aps:
        assert aps["stale-date"] == aps["timestamp"] + 3600, aps
    if "dismissal-date" in aps:
        assert aps["dismissal-date"] == aps["timestamp"], aps
    return aps["timestamp"]


def content(agent="claude", state="idle", since=None, **more):
    c = {"v": 1, "agent": agent, "state": state, "since": since}
    c.update(more)
    return c


class Client:
    """`denrei dev-client --device`, typed into."""

    def __init__(self, daemon, env):
        self.proc = spawn([DENREI, "dev-client", "--device", "--addr", daemon.addr, "--history", "0"], env)
        read_until(self.proc, lambda l: "/help for commands" in l, "the client")

    def say(self, line):
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()

    def expect(self, pred, what):
        return read_until(self.proc, pred, what, seconds=20)

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=10)


def rc_on(daemon, session):
    """rc on for a session, through its hooks; its Stop hook is left waiting."""
    ids = {"session_id": session, "prompt_id": "p0"}
    hook(daemon, "UserPromptExpansion", {**ids, "command_name": "denrei:on", "prompt": "/denrei:on"})
    hook(daemon, "UserPromptSubmit", {**ids, "prompt": "/denrei:on"})
    stop = Hook(daemon, "Stop", {**ids, "last_assistant_message": "Remote control is on."})
    return stop


def main(work, real_gateway=False):
    gateway = RealGateway() if real_gateway else FakeGateway()
    daemon = None
    client = None
    hooks = []
    try:
        daemon = Daemon(DENREI, work, config=f'[push]\ngateway = "{gateway.url}"\n')
        print(f"daemon listening on {daemon.addr}, gateway at {gateway.url}")
        env = pair_dev_client(DENREI, daemon, work, "e2e-phone")
        with open(os.path.join(env["DENREI_HOME"], "dev-device.json")) as f:
            identity = json.load(f)
        host_id = identity["host_id"]
        client = Client(daemon, env)
        client.say("/owner")
        owner = client.expect(lambda l: l.startswith("owner "), "the device's key").split()[1].strip()
        device = Owner(gateway, identity["sign_secret"])
        assert device.key == owner, (device.key, owner)
        client.say('/prefs {"live_activity": "standard"}')
        sid = "claude:e2e-one"
        stop = rc_on(daemon, "e2e-one")
        hooks.append(stop)
        client.expect(lambda l: l.startswith("using "), "the session")

        # The token of an activity the device started: the state at once.
        token_a = secrets.token_hex(32)
        before = int(time.time())
        client.say(f"/la A 1 {device.bind(token_a)}")
        client.expect(lambda l: "live activity A at generation 1" in l, "the token's result")
        apns = gateway.expect(token_a, "the new token")
        t = check_times(apns, before, int(time.time()))
        idle_since = apns["payload"]["aps"]["content-state"]["since"]
        assert before - 30 <= idle_since <= t, apns
        assert apns == {
            "push-type": "liveactivity", "priority": 5, "topic": f"{TOPIC}.push-type.liveactivity",
            "expires": apns["expires"],
            "payload": {"aps": {"timestamp": t, "event": "update",
                                "content-state": content(since=idle_since, dir="project"),
                                "stale-date": t + 3600, "relevance-score": 25}},
        }, apns
        gateway.expect_none("nothing changed")
        print("ok: a new token gets the session's state at once")

        # An instruction from the device: running, at once. (The turn goes on from the Stop
        # hook, without a UserPromptSubmit.)
        client.say("build it")
        delivered = stop.reply()
        assert delivered["type"] == "deliver" and delivered["text"] == "[denrei] build it", delivered
        stop.ack(delivered["promptId"])
        out = stop.reply()
        assert out["type"] == "result" and out["output"]["decision"] == "block", out
        stop.close()
        apns = gateway.expect(token_a, "the running turn")
        aps = apns["payload"]["aps"]
        t = check_times(apns, before, int(time.time()))
        cs = aps["content-state"]
        assert isinstance(cs.get("gen"), int) and cs["started"] == cs["since"] <= t, cs
        assert apns["priority"] == 5 and aps == {
            "timestamp": t, "event": "update",
            "content-state": content(state="running", since=cs["since"], started=cs["since"], gen=cs["gen"],
                                     dir="project"),
            "stale-date": t + 3600, "relevance-score": 75,
        }, apns
        running_since, turn_gen = cs["since"], cs["gen"]

        # A tool: the same state, so it waits for the coalescing (15 s after the last push).
        pushed_at = time.time()
        tool = {"tool_name": "Bash", "tool_input": {"command": "make deploy"}}
        hook(daemon, "PreToolUse", {"session_id": "e2e-one", "prompt_id": "p1", **tool, "tool_use_id": "t1"})
        gateway.expect_none("a new tool within 15 seconds", seconds=10)
        apns = gateway.expect(token_a, "the tool", seconds=15)
        waited = time.time() - pushed_at
        assert 14 <= waited <= 20, waited
        aps = apns["payload"]["aps"]
        assert apns["priority"] == 5 and aps["content-state"] == content(
            state="running", since=running_since, started=running_since, gen=turn_gen, dir="project",
            tool="Bash"), aps
        print(f"ok: a new tool waits for the coalescing ({waited:.0f} s)")

        # An approval: needs you, at once and at priority 10, though within 15 seconds.
        approval = Hook(daemon, "PermissionRequest", {"session_id": "e2e-one", "prompt_id": "p1", **tool})
        hooks.append(approval)
        apns = gateway.expect(token_a, "the approval")
        aps = apns["payload"]["aps"]
        t = check_times(apns, before, int(time.time()))
        cs = aps["content-state"]
        assert apns["priority"] == 10 and aps == {
            "timestamp": t, "event": "update",
            "content-state": content(state="needs_you", since=cs["since"], started=running_since, gen=turn_gen,
                                     dir="project"),
            "stale-date": t + 3600, "relevance-score": 100,
        }, apns
        assert running_since <= cs["since"] <= t, cs
        client.expect(lambda l: "answer with" in l, "the approval on the device")
        client.say("/allow")
        decided = approval.reply()
        assert decided["output"]["hookSpecificOutput"]["decision"]["behavior"] == "allow", decided
        apns = gateway.expect(token_a, "the decision")
        cs = apns["payload"]["aps"]["content-state"]
        assert apns["priority"] == 5 and cs["state"] == "running" and cs["tool"] == "Bash", apns
        print("ok: needing you goes at once at priority 10, and its end at once")

        # rc off: the end, dismissed at once.
        hook(daemon, "PostToolUse", {"session_id": "e2e-one", "prompt_id": "p1", **tool, "tool_use_id": "t1",
                                     "tool_response": {}})
        client.say("/off")
        while True:
            apns = gateway.expect(token_a, "the end")
            if apns["payload"]["aps"]["event"] == "end":
                break
            # The tool's end may be pushed first, if its coalescing wait ran out.
            assert apns["payload"]["aps"]["content-state"]["state"] == "running", apns
        aps = apns["payload"]["aps"]
        t = check_times(apns, before, int(time.time()))
        assert apns["priority"] == 5 and aps == {
            "timestamp": t, "event": "end",
            "content-state": content(state="ended", since=t),
            "dismissal-date": t,
        }, apns
        gateway.expect_none("an ended activity")
        print("ok: rc off ends the activity and dismisses it")

        # A remote start: wanted, a push-to-start token, and the app in the background.
        token_start = secrets.token_hex(32)
        client.say('/prefs {"live_activity": "minimal", "live_activity_start": true}')
        client.say(f"/address ios-start 1 {device.bind(token_start, 'ios-start')}")
        client.say("/bg")
        time.sleep(1)
        stop2 = rc_on(daemon, "e2e-two")
        hooks.append(stop2)
        client.expect(lambda l: "using claude:e2e-two" in l, "the second session")
        ask = Hook(daemon, "PermissionRequest", {"session_id": "e2e-two", "prompt_id": "p0", **tool})
        hooks.append(ask)
        apns = gateway.expect(token_start, "the remote start")
        aps = apns["payload"]["aps"]
        t = check_times(apns, before, int(time.time()))
        reference = aps["attributes"]["ref"]
        cs = aps["content-state"]
        assert isinstance(cs.get("gen"), int) and cs["started"] <= cs["since"] <= t, cs
        assert apns["priority"] == 10 and aps == {
            "timestamp": t, "event": "start",
            "content-state": content(state="needs_you", since=cs["since"], started=cs["started"], gen=cs["gen"]),
            "stale-date": t + 3600, "relevance-score": 100,
            "attributes-type": "DenreiActivityAttributes", "attributes": {"host": host_id, "ref": reference},
            "alert": {"title": "Claude", "body": {"loc-key": "A session needs you"}}, "input-push-token": 1,
        }, apns
        client.say(f"/open {reference}")
        opened = json.loads(client.expect(lambda l: l.startswith("opened "), "the reference").split(" ", 1)[1])
        assert opened["t"] == "liveactivity.start" and opened["s"] == "claude:e2e-two", opened
        assert canonical_b64(opened["id"], 16) and t - 5 <= opened["at"] <= t, opened
        print("ok: a session that needs you starts an activity, with a sealed reference")

        # The started activity's token comes with the reference; the content follows.
        token_b = secrets.token_hex(32)
        client.say(f"/la B 1 {device.bind(token_b)} {opened['id']}")
        client.expect(lambda l: "live activity B at generation 1" in l, "the started token's result")
        apns = gateway.expect(token_b, "the started activity's token")
        cs = apns["payload"]["aps"]["content-state"]
        assert apns["payload"]["aps"]["event"] == "update" and cs["state"] == "needs_you", apns
        gateway.expect_none("a second start for the session")
        print("ok: the started activity's token is taken")

        # Ended on the device: no token brings it back, a newer one included.
        client.say("/la-end B")
        client.say(f"/la B 2 {device.bind(secrets.token_hex(32))}")
        client.expect(lambda l: "error (ended)" in l, "the refusal of an ended activity's token")
        gateway.expect_none("an activity ended on the device")
        print("ok: an activity ended on the device stays ended")

        # Revoking the device ends its activities.
        token_c = secrets.token_hex(32)
        client.say(f"/la C 1 {device.bind(token_c)}")
        client.expect(lambda l: "live activity C at generation 1" in l, "another activity's token")
        assert gateway.expect(token_c, "another activity")["payload"]["aps"]["event"] == "update"
        r = daemon.run(["devices", "revoke", "e2e-phone"])
        assert r.returncode == 0, r.stderr
        apns = gateway.expect(token_c, "the revocation")
        aps = apns["payload"]["aps"]
        t = check_times(apns, before, int(time.time()))
        assert aps["event"] == "end" and aps["dismissal-date"] == t, apns
        assert aps["content-state"]["state"] == "ended", aps
        gateway.expect_none("a revoked device")
        print("ok: revoking the device ends its activities")

        assert not gateway.refused, gateway.refused
        if real_gateway:
            assert not gateway.problems, gateway.problems
            print(f"ok: the gateway Worker made {len(gateway.worker.calls)} APNs requests, each as built from its "
                  "request, with a valid provider token")
        print("liveactivity e2e: all checks passed")
    except BaseException:
        if daemon is not None:
            print("---- daemon log ----\n" + daemon.log_text()[-6000:], file=sys.stderr)
        if real_gateway:
            print(f"---- gateway ----\nrefused: {gateway.refused}\nproblems: {gateway.problems}", file=sys.stderr)
        raise
    finally:
        for h in hooks:
            h.close()
        if client is not None:
            client.proc.kill()
        if daemon is not None:
            daemon.stop()
        gateway.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of Live Activity pushes through the gateway.")
    parser.add_argument("denrei", help="the denrei binary")
    parser.add_argument("--real-gateway", action="store_true",
                        help="run the gateway Worker itself locally, with only APNs played by the script")
    args = parser.parse_args()
    DENREI = os.path.abspath(args.denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-liveactivity-e2e-") as work:
        main(work, args.real_gateway)
