#!/usr/bin/env python3
"""End-to-end check of the relay path with the development client.

Runs a daemon against a local relay, pairs the dev client, connects through the relay,
then revokes the device and checks that its live connection ends and it can't reconnect.

    cd relay && npx wrangler dev --var RCA_HOSTS:'*'      # in another terminal
    cargo build --manifest-path daemon/Cargo.toml
    python3 scripts/relay-e2e.py daemon/target/debug/rca [relay URL]

Everything lives in a temporary directory; nothing touches your own rca setup.
"""

import os
import signal
import subprocess
import sys
import tempfile
import time

RCA = os.path.abspath(sys.argv[1])
RELAY = sys.argv[2] if len(sys.argv) > 2 else "http://127.0.0.1:8787"


def main(work: str) -> None:
    host_env = dict(os.environ, RCA_HOME=os.path.join(work, "host"),
                    RCA_CONTROL_SOCK=os.path.join(work, "host.sock"), RCA_LOG="info")
    dev_env = dict(os.environ, RCA_HOME=os.path.join(work, "dev"),
                   RCA_CONTROL_SOCK=os.path.join(work, "dev.sock"))

    def rca(args, env, **kw):
        return subprocess.run([RCA] + args, env=env, capture_output=True, text=True, **kw)

    def spawn(args, env, **kw):
        return subprocess.Popen([RCA] + args, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, text=True, bufsize=1, **kw)

    def read_until(proc, pred, what):
        seen = []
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

        pair = spawn(["pair"], host_env)
        link = read_until(pair, lambda l: l.startswith("rca://pair"), "the link").strip()
        dev = spawn(["dev-client", "--pair", link, "--name", "e2e-device"], dev_env)
        words_mac = read_until(pair, lambda l: l.startswith("Words:"), "the words").split(":", 1)[1].strip()
        words_dev = read_until(dev, lambda l: l.startswith("    "), "the device words").strip()
        assert words_mac == words_dev, (words_mac, words_dev)
        print("fingerprint words match")
        pair.stdin.write("y\n")
        pair.stdin.flush()
        assert pair.wait(timeout=30) == 0, pair.stdout.read()
        assert dev.wait(timeout=30) == 0, dev.stdout.read()
        print("paired")

        # The relay already holds the new list: connect right away.
        client = spawn(["dev-client", "--relay", "--history", "0"], dev_env)
        first = client.stdout.readline()
        assert first.startswith("connected to"), first + client.stdout.read()
        client.stdin.write("/ls\n/quit\n")
        client.stdin.flush()
        assert client.wait(timeout=10) == 0
        print("connected through the relay")

        live = spawn(["dev-client", "--relay", "--history", "0"], dev_env)
        first = live.stdout.readline()
        assert first.startswith("connected to"), first
        r = rca(["devices", "revoke", "e2e-device"], host_env)
        assert r.returncode == 0, r.stderr
        try:
            live.wait(timeout=10)
        except subprocess.TimeoutExpired:
            live.kill()
            raise SystemExit("the live connection survived the revocation")
        print("revocation ended the live connection")
        r = subprocess.run([RCA, "dev-client", "--relay", "--history", "0"], env=dev_env,
                           input="/quit\n", capture_output=True, text=True, timeout=30)
        assert r.returncode != 0, r.stdout
        print("a revoked device can't connect")
        print("relay e2e: ok")
    finally:
        daemon.send_signal(signal.SIGTERM)
        daemon.wait(timeout=10)


with tempfile.TemporaryDirectory(prefix="rca-e2e-") as work:
    main(work)
