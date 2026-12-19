"""The gateway Worker itself, run locally for the end-to-end scripts (`--real-gateway`).

`LocalWorker` runs gateway/scripts/local-worker.mjs, which builds the Worker and runs it in
workerd through Miniflare, with its requests to APNs sent here instead. It puts a small proxy
in front of the Worker, which notes each bind and push request before the Worker sees it,
and plays APNs: each request the Worker makes there is checked against the request it came
from, as the gateway's spec says it is built (docs/spec/04-transport.md#push-gateway,
gateway/README.md): the provider token (an ES256 JWT signed with the run's APNs key, for its
Key ID and Team ID), the token, topic, push type, priority, expiration, collapse id, apns-id
and payload. Anything that doesn't check out, or fails on the way, is kept in `problems`.

Needs Node.js and the gateway's packages (`npm ci` in gateway/).
"""

import http.server
import json
import os
import queue
import re
import signal
import subprocess
import threading
import time
import urllib.error
import urllib.request

from e2e_support import unb64

GATEWAY_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "gateway")
APNS_HOST = "api.sandbox.push.apple.com"  # the development mode serves the sandbox
TOPICS = {"ios": "com.example.denrei", "mac": "com.example.denrei.mac"}  # cloudflare.config.ts
TITLE = "denrei"
MAX_EXPIRY = 600
STARTUP = 180  # seconds for the build and the Worker to come up


def uuid(raw):
    h = raw.hex()
    return f"{h[0:8]}-{h[8:12]}-{h[12:16]}-{h[16:20]}-{h[20:]}"


def topic_of(app):
    """The APNs topic of a binding's app (src/payloads.ts, bindingTopic)."""
    if app == "mac":
        return TOPICS["mac"]
    if app in ("ios-liveactivity", "ios-start"):
        return f"{TOPICS['ios']}.push-type.liveactivity"
    return TOPICS["ios"]


class ApnsCall:
    """One request the Worker made to APNs. `request` is what it came from:
    ("push", app, token, request, address, binding) or ("bind", app, token)."""

    def __init__(self, token, headers, body, request):
        self.token = token
        self.headers = headers
        self.body = body
        self.payload = json.loads(body)
        self.request = request

    def __repr__(self):
        return f"ApnsCall({self.token[:8]}…, {self.headers.get('apns-push-type')}, {self.payload})"


def expected_aps(app, r):
    """The APNs payload the gateway builds for push request `r` to a binding for `app`."""
    denrei = {"v": 1, "f": r.get("from"), "s": r.get("payload")}
    kind = r["kind"]
    if kind == "sealed":
        if not r["urgent"]:
            return "background", 5, {"aps": {"content-available": 1}, "denrei": denrei}
        if app == "mac":
            return "alert", 10, {"aps": {"alert": {"title": TITLE, "body": "A device is connecting"},
                                         "content-available": 1}, "denrei": denrei}
        return "alert", 10, {"aps": {"alert": {"title": TITLE, "loc-key": "Your Mac answered"},
                                     "content-available": 1, "mutable-content": 1}, "denrei": denrei}
    if kind == "alert":
        a = r["alert"]
        return "alert", a["priority"], {"aps": {"alert": {"title": TITLE, "loc-key": "New activity"},
                                                "mutable-content": 1, "thread-id": a["thread"],
                                                "interruption-level": a["level"]}, "denrei": denrei}
    if kind == "background":
        return "background", 5, {"aps": {"content-available": 1}}
    if kind == "liveactivity":
        p = r["payload"]
        aps = {"timestamp": p["timestamp"], "event": p["event"], "content-state": p["content-state"]}
        for ours, theirs in (("stale", "stale-date"), ("relevance", "relevance-score"),
                             ("dismiss", "dismissal-date"), ("attributes-type", "attributes-type"),
                             ("attributes", "attributes"), ("alert", "alert")):
            if ours in p:
                aps[theirs] = p[ours]
        if p.get("input-push-token"):
            aps["input-push-token"] = 1
        return "liveactivity", p.get("priority", 5), {"aps": aps}
    return None, None, None


def _handler(route, problems, lock):
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self._serve(b"")

        def do_POST(self):
            self._serve(self.rfile.read(int(self.headers.get("Content-Length", "0"))))

        def _serve(self, body):
            try:
                status, headers, data = route(self.command, self.path, dict(self.headers), body)
            except Exception as e:  # noqa: BLE001 - kept as a problem, answered as a failure
                with lock:
                    problems.append(f"{self.command} {self.path}: {type(e).__name__}: {e}")
                status, headers, data = 500, {"Content-Type": "application/json"}, b'{"error": "harness"}'
            self.send_response(status)
            for k, v in headers.items():
                self.send_header(k, v)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *_):
            pass

    return Handler


class LocalWorker:
    """The gateway Worker on this machine, with APNs played by this object.

    Subclasses may override:
    - `accepted(call)`: called under `lock` when APNs takes a call, before it is delivered;
    - `apns_answer(call)`: APNs's answer to a call, `(status, reason or None)`; 200 by default;
    - `delivered(call)`: called in order, on a thread of its own, for each call APNs took.
    """

    def __init__(self):
        self.lock = threading.Condition()
        self.calls = []  # every ApnsCall APNs took, in order
        self.refused = []  # (path, status, answer) of every request the Worker refused
        self.problems = []  # requests to APNs that don't check out, and failures on the way
        self._pending = {}  # apns-id -> [push request, ...], noted by the proxy
        self._binds = {}  # token -> [app, ...] of /v1/bind requests, noted by the proxy
        self._deliveries = queue.Queue()
        self._servers = []
        self.proc = None
        self._stderr = []
        self._delivery_thread = threading.Thread(target=self._deliver_loop, daemon=True)
        self._delivery_thread.start()
        try:
            self._start()
        except BaseException:
            self.close()
            raise

    def _serve(self, route):
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _handler(route, self.problems, self.lock))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self._servers.append(server)
        return f"http://127.0.0.1:{server.server_address[1]}"

    def _start(self):
        if not os.path.isdir(os.path.join(GATEWAY_DIR, "node_modules")):
            raise SystemExit("the gateway's packages are missing: run `npm ci` in gateway/")
        apns_url = self._serve(self._apns)
        self.proc = subprocess.Popen(
            ["node", os.path.join("scripts", "local-worker.mjs"), "--apns", apns_url],
            cwd=GATEWAY_DIR, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            start_new_session=True)
        threading.Thread(target=self._drain_stderr, daemon=True).start()
        lines = queue.Queue()
        threading.Thread(target=lambda: lines.put(self.proc.stdout.readline()), daemon=True).start()
        try:
            line = lines.get(timeout=STARTUP)
        except queue.Empty:
            line = ""
        if not line:
            raise SystemExit("the local Worker didn't start:\n" + "".join(self._stderr[-40:]))
        info = json.loads(line)
        self.worker_url = info["url"]
        self.apns_key = info["apns_key"]
        self.key_id = info["key_id"]
        self.team_id = info["team_id"]
        self.gateway_key = info["gateway_key"]
        self.url = self._serve(self._forward)

    def _drain_stderr(self):
        for line in self.proc.stderr:
            self._stderr.append(line)

    def settle(self, seconds=10):
        """Waits until every call APNs took has been delivered."""
        end = time.time() + seconds
        while self._deliveries.unfinished_tasks:
            assert time.time() < end, "deliveries didn't finish"
            time.sleep(0.05)

    def close(self):
        for server in self._servers:
            server.shutdown()
            server.server_close()
        if self.proc is not None and self.proc.poll() is None:
            self.proc.stdin.close()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                os.killpg(self.proc.pid, signal.SIGKILL)
                self.proc.wait(timeout=10)
        self._deliveries.put(None)
        self._delivery_thread.join(timeout=10)

    # ------------------------------------------------------------ hooks for subclasses

    def accepted(self, call):
        pass

    def apns_answer(self, call):
        return 200, None

    def delivered(self, call):
        pass

    # ------------------------------------------------------------ the proxy

    def _note(self, path, body):
        """Notes a request before the Worker sees it, to check what it sends APNs."""
        if path == "/v1/bind":  # a first bind or a renewal: both push a challenge
            with self.lock:
                self._binds.setdefault(body.get("token"), []).append(body.get("app"))
        elif path == "/v1/push":
            try:
                address, request = body["address"], body["request"]
                a = json.loads(unb64(address["body"]))
                b = json.loads(unb64(a["binding"]["body"]))
                r = json.loads(unb64(request["body"]))
                key = uuid(unb64(r["id"]))
            except (KeyError, TypeError, ValueError):
                return  # malformed: the Worker refuses it, and nothing reaches APNs
            with self.lock:
                self._pending.setdefault(key, []).append(("push", b["app"], b["token"], r, a, b))

    def _forward(self, method, path, headers, raw):
        if method == "POST":
            try:
                body = json.loads(raw)
            except ValueError:
                body = None
            if isinstance(body, dict):
                self._note(path, body)
        req = urllib.request.Request(self.worker_url + path, data=raw if method == "POST" else None, method=method,
                                     headers={"Content-Type": headers.get("Content-Type", "application/json")})
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        try:
            with opener.open(req, timeout=30) as r:
                status, data, rh = r.status, r.read(), dict(r.headers)
        except urllib.error.HTTPError as e:
            status, data, rh = e.code, e.read(), dict(e.headers)
        if status >= 300:
            try:
                answer = json.loads(data)
            except ValueError:
                answer = data.decode(errors="replace")
            with self.lock:
                self.refused.append((path, status, answer))
        out = {"Content-Type": rh.get("Content-Type", "application/json")}
        if "Retry-After" in rh:
            out["Retry-After"] = rh["Retry-After"]
        return status, out, data

    # ------------------------------------------------------------ APNs

    def _check_jwt(self, authorization):
        m = re.fullmatch(r"bearer ([\w-]+)\.([\w-]+)\.([\w-]+)", authorization or "")
        if not m:
            return "no bearer provider token"
        header, claims = json.loads(unb64(m.group(1))), json.loads(unb64(m.group(2)))
        if header != {"alg": "ES256", "kid": self.key_id}:
            return f"provider token header {header}"
        if claims.get("iss") != self.team_id or abs(claims.get("iat", 0) - time.time()) > 3600:
            return f"provider token claims {claims}"
        from e2e_support import p256_verify
        if not p256_verify(self.apns_key, f"{m.group(1)}.{m.group(2)}".encode(), m.group(3)):
            return "provider token signature"
        return None

    def _match(self, token, h, payload):
        """What the call came from, and why it doesn't check out (or None)."""
        apns_id = h.get("apns-id")
        if apns_id is None:
            # Only bind challenges go without an apns-id.
            apps = self._binds.get(token)
            if not apps or "bind" not in payload.get("denrei", {}):
                return None, "a push with no apns-id that isn't a bind challenge"
            app = apps.pop(0)
            want = {"apns-push-type": "background", "apns-priority": "5", "apns-topic": topic_of(app),
                    "apns-expiration": "0"}
            got = {k: h.get(k) for k in want}
            if got != want or set(payload) != {"aps", "denrei"} or payload["aps"] != {"content-available": 1}:
                return None, f"bind challenge {got} {payload}"
            return ("bind", app, token), None
        reqs = self._pending.get(apns_id)
        if not reqs:
            return None, f"apns-id {apns_id} matches no push request"
        req = reqs.pop(0)
        _, app, btoken, r, a, b = req
        push_type, priority, aps = expected_aps(app, r)
        now = int(time.time())
        expires = int(h.get("apns-expiration", "-1"))
        caps = [r["expires"], a["expires"], b["expires"]]
        if token != btoken:
            return req, f"token {token} for a binding of {btoken}"
        if (h.get("apns-push-type"), h.get("apns-priority"), h.get("apns-topic")) != \
                (push_type, str(priority), topic_of(app)):
            return req, f"headers {h} for a {r['kind']} push to {app}"
        if not (expires <= min(caps) and (expires == min(caps) or now + MAX_EXPIRY - 5 <= expires <= now + MAX_EXPIRY)):
            return req, f"apns-expiration {expires} for {caps}"
        if h.get("apns-collapse-id") != r.get("collapse"):
            return req, f"apns-collapse-id {h.get('apns-collapse-id')} for {r.get('collapse')}"
        if payload != aps:
            return req, f"payload {payload}, not {aps}"
        return req, None

    def _apns(self, method, path, headers, raw):
        req = json.loads(raw)
        h = {k.lower(): v for k, v in req["headers"].items()}
        m = re.fullmatch(rf"https://{re.escape(APNS_HOST)}/3/device/([0-9a-f]+)", req["url"])
        why = f"{req['method']} {req['url']}" if req["method"] != "POST" or not m else None
        why = why or self._check_jwt(h.get("authorization"))
        source = None
        with self.lock:
            if why is None:
                source, why = self._match(m.group(1), h, json.loads(req["body"]))
            if why is not None:
                self.problems.append(f"APNs request: {why}")
                return 400, {"Content-Type": "application/json"}, json.dumps({"reason": "BadRequest"}).encode()
            call = ApnsCall(m.group(1), h, req["body"], source)
            status, reason = self.apns_answer(call)
            if status != 200:
                return status, {"Content-Type": "application/json"}, json.dumps({"reason": reason}).encode()
            # Taken: kept and queued for delivery in one step, so the two orders agree.
            self.calls.append(call)
            self.accepted(call)
            self._deliveries.put(call)
            self.lock.notify_all()
        return 200, {"apns-id": h.get("apns-id", "")}, b""

    def _deliver_loop(self):
        while True:
            call = self._deliveries.get()
            try:
                if call is None:
                    return
                self.delivered(call)
            except Exception as e:  # noqa: BLE001 - kept as a problem
                with self.lock:
                    self.problems.append(f"delivering {call}: {type(e).__name__}: {e}")
            finally:
                self._deliveries.task_done()


def apns_request(call):
    """A call as the end-to-end scripts compare APNs requests: push type, priority, topic,
    expiration and payload."""
    return {"push-type": call.headers["apns-push-type"], "priority": int(call.headers["apns-priority"]),
            "topic": call.headers["apns-topic"], "expires": int(call.headers["apns-expiration"]),
            "payload": call.payload}
