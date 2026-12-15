"""Helpers shared by the end-to-end scripts: processes with deadlines, and a daemon in a
temporary directory."""

import contextlib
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
    """`rca daemon` with its own RCA_HOME and control socket under `work`. `config` is
    appended to the config file that `rca init` writes."""

    def __init__(self, rca, work, config=""):
        self.rca = rca
        self.socket = os.path.join(work, "host.sock")
        self.env = dict(os.environ, RCA_HOME=os.path.join(work, "host"), RCA_CONTROL_SOCK=self.socket,
                        RCA_LOG="info", NO_COLOR="1", NO_PROXY="127.0.0.1,localhost")
        r = self.run(["init"])
        assert r.returncode == 0, r.stderr
        if config:
            with open(os.path.join(work, "host", "config.toml"), "a") as f:
                f.write("\n" + config)
        self.log_path = os.path.join(work, "daemon.log")
        self.log = open(self.log_path, "w")
        self.proc = subprocess.Popen([rca, "daemon"], env=self.env, stdout=self.log, stderr=self.log)
        # Stopped again if anything (a signal included) ends the wait for it to start.
        try:
            self.addr = self._started()
        except BaseException:
            self.stop()
            raise

    def _started(self):
        for _ in range(50):
            time.sleep(0.2)
            m = re.search(r"local path listening.*port=(\d+)", self.log_text())
            if m:
                return f"127.0.0.1:{m.group(1)}"
            if self.proc.poll() is not None:
                break
        raise SystemExit("the local path did not start:\n" + self.log_text())

    def run(self, args, **kw):
        kw.setdefault("timeout", 60)
        return subprocess.run([self.rca] + args, env=self.env, capture_output=True, text=True, **kw)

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


def pair_dev_client(rca, daemon, work, name):
    """Pairs an `rca dev-client` device named `name` with `daemon`; returns its environment."""
    env = dict(os.environ, RCA_HOME=os.path.join(work, f"dev-{name}"),
               RCA_CONTROL_SOCK=os.path.join(work, f"dev-{name}.sock"))
    p = spawn([rca, "pair"], daemon.env)
    link = read_until(p, lambda l: l.startswith("rca://pair"), "the link").strip()
    dev = spawn([rca, "dev-client", "--pair", link, "--addr", daemon.addr, "--name", name], env)
    read_until(p, lambda l: l.startswith("Words:"), "the words")
    read_until(dev, lambda l: l.startswith("    "), "the device words")
    p.stdin.write("y\n")
    p.stdin.flush()
    assert p.wait(timeout=30) == 0, p.stdout.read()
    assert dev.wait(timeout=30) == 0, dev.stdout.read()
    return env
