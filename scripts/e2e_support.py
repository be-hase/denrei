"""Helpers shared by the end-to-end scripts: processes with deadlines, and a daemon in a
temporary directory."""

import base64
import contextlib
import hashlib
import json
import os
import re
import signal
import socket
import subprocess
import time


@contextlib.contextmanager
def deadline(seconds, what, proc=None):
    """Fails (and kills `proc`) if the block takes longer than `seconds`. Not nestable."""
    def expire(*_):
        if proc is not None:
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


def read_until(proc, pred, what, seconds=30):
    """Reads lines of `proc` until one satisfies `pred`, and returns it."""
    seen = []
    try:
        with deadline(seconds, what, proc):
            while True:
                line = proc.stdout.readline()
                if not line:
                    raise SystemExit(f"ended before {what}:\n" + "".join(seen))
                seen.append(line)
                if pred(line):
                    return line
    except SystemExit as e:
        if seen and not str(e).startswith("ended before"):
            raise SystemExit(f"{e}; seen:\n" + "".join(seen)) from None
        raise


def plain(text):
    """`text` without terminal colors."""
    return re.sub(r"\x1b\[[0-9;]*m", "", text)


class Daemon:
    """`denrei daemon` with its own DENREI_HOME and control socket under `work`. `config` is
    appended to the config file that `denrei init` writes. Port mapping is off: no test asks
    this machine's router for anything."""

    def __init__(self, denrei, work, config=""):
        self.denrei = denrei
        self.socket = os.path.join(work, "host.sock")
        self.env = dict(os.environ, DENREI_HOME=os.path.join(work, "host"), DENREI_CONTROL_SOCK=self.socket,
                        DENREI_LOG="info", NO_COLOR="1", NO_PROXY="127.0.0.1,localhost")
        r = self.run(["init"])
        assert r.returncode == 0, r.stderr
        if "[transport]" in config:
            config = config.replace("[transport]", "[transport]\nport_mapping = false", 1)
        else:
            config = "[transport]\nport_mapping = false\n" + config
        # Input at the machine running the checks would hand approvals to the PC.
        if "[attach]" in config:
            config = config.replace("[attach]", "[attach]\nreturn_on_input = false", 1)
        else:
            config = "[attach]\nreturn_on_input = false\n" + config
        with open(os.path.join(work, "host", "config.toml"), "a") as f:
            f.write("\n" + config)
        self.log_path = os.path.join(work, "daemon.log")
        self.log = open(self.log_path, "w")
        self._start()

    def _start(self):
        # Only what this run of the daemon logs tells its port.
        start = len(self.log_text())
        self.proc = subprocess.Popen([self.denrei, "daemon"], env=self.env, stdout=self.log, stderr=self.log)
        # Stopped again if anything (a signal included) ends the wait for it to start.
        try:
            self.addr = self._started(start)
        except BaseException:
            self.stop()
            raise

    def restart(self):
        """Stops the daemon, if it runs, and starts it again on the same data (on a new port,
        in `addr`)."""
        self.stop()
        self.log = open(self.log_path, "a")
        self._start()

    def _started(self, start):
        for _ in range(50):
            time.sleep(0.2)
            m = re.search(r"local path listening.*port=(\d+)", self.log_text()[start:])
            if m:
                return f"127.0.0.1:{m.group(1)}"
            if self.proc.poll() is not None:
                break
        raise SystemExit("the local path did not start:\n" + self.log_text())

    def run(self, args, **kw):
        kw.setdefault("timeout", 60)
        return subprocess.run([self.denrei] + args, env=self.env, capture_output=True, text=True, **kw)

    def log_text(self):
        with open(self.log_path) as f:
            return plain(f.read())

    def control(self, request, timeout=10):
        """One request on the control socket, and its reply."""
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(timeout)
            s.connect(self.socket)
            s.sendall((json.dumps(request) + "\n").encode())
            data = b""
            while not data.endswith(b"\n"):
                chunk = s.recv(65536)
                if not chunk:
                    break
                data += chunk
        return json.loads(data)

    def stop(self):
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        self.log.close()


def require_dev_client(denrei):
    """Exits with how to build it unless `denrei` has `denrei dev-client` (the dev-client
    feature, off in release builds)."""
    r = subprocess.run([denrei, "dev-client", "--help"], capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"{denrei} has no dev-client command: build it with "
                         "cargo build --manifest-path daemon/Cargo.toml --features dev-client")


def pair_dev_client(denrei, daemon, work, name):
    """Pairs a `denrei dev-client` device named `name` with `daemon`; returns its environment."""
    require_dev_client(denrei)
    env = dict(os.environ, DENREI_HOME=os.path.join(work, f"dev-{name}"),
               DENREI_CONTROL_SOCK=os.path.join(work, f"dev-{name}.sock"))
    p = spawn([denrei, "pair"], daemon.env)
    link = read_until(p, lambda l: l.startswith("denrei://pair"), "the link").strip()
    dev = spawn([denrei, "dev-client", "--pair", link, "--addr", daemon.addr, "--name", name], env)
    read_until(p, lambda l: l.startswith("Words:"), "the words")
    read_until(dev, lambda l: l.startswith("    "), "the device words")
    p.stdin.write("y\n")
    p.stdin.flush()
    assert p.wait(timeout=30) == 0, p.stdout.read()
    assert dev.wait(timeout=30) == 0, dev.stdout.read()
    return env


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


def p256_public(secret_b64):
    """The base64url SEC1 uncompressed public key of a base64url P-256 secret scalar."""
    x, y = _mul(int.from_bytes(unb64(secret_b64), "big"), G)
    return b64(b"\x04" + x.to_bytes(32, "big") + y.to_bytes(32, "big"))


def p256_sign(secret_b64, message):
    """ECDSA P-256 with SHA-256 by the base64url secret scalar `secret_b64`: 64 bytes r || s,
    base64url."""
    d = int.from_bytes(unb64(secret_b64), "big")
    e = int.from_bytes(hashlib.sha256(message).digest(), "big")
    while True:
        k = int.from_bytes(os.urandom(32), "big") % N
        if k == 0:
            continue
        r = _mul(k, G)[0] % N
        s = pow(k, -1, N) * (e + r * d) % N
        if r and s:
            return b64(r.to_bytes(32, "big") + s.to_bytes(32, "big"))


# ---------------------------------------------------------------- hooks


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

    def ack(self, prompt_id):
        """Confirms a delivered instruction, as the hook client does."""
        self.sock.sendall((json.dumps({"type": "ack", "promptId": prompt_id}) + "\n").encode())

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
