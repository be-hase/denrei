#!/usr/bin/env python3
"""End-to-end check of the internet path on one machine, through the gateway's relay.

Runs the gateway Worker locally (real_gateway.LocalWorker: workerd through Miniflare; needs
Node.js and `npm ci` in gateway/), a daemon that keeps its relay connection to it, and a
device side, `denrei dev-client --internet`, both on `denrei-rtc` over the loopback
interface. Only a build with the `e2e-unsignaled-classes` feature can use loopback
candidates, so build one apart from the usual target directory:

    cargo build --manifest-path daemon/Cargo.toml --features e2e-unsignaled-classes --target-dir daemon/target/e2e
    python3 scripts/internet-e2e.py daemon/target/e2e/debug/denrei

With `--swift <path>`, the device is `denrei-swift-dev`, the Swift client of ios/DenreiKit, on its
own `denrei-rtc` (the static library, with the same feature, in an xcframework of its own):

    DENREI_RTC_FEATURES=e2e-unsignaled-classes scripts/build-rtc-xcframework.sh ios/build/e2e/DenreiRtc.xcframework
    DENREI_RTC_XCFRAMEWORK=../build/e2e/DenreiRtc.xcframework swift build --package-path ios/DenreiKit --scratch-path ios/DenreiKit/.build-e2e
    python3 scripts/internet-e2e.py daemon/target/e2e/debug/denrei --swift ios/DenreiKit/.build-e2e/debug/denrei-swift-dev

With `--pair-over-internet` as well, it also pairs over the internet path (a `pair.offer`
under the link's pairing grant), which needs a daemon that answers pairing offers.

It waits for the daemon's relay connection, pairs the device over the local path (its answer
carries the device's grant), then checks that the device's `rtc.offer`, sent through the
relay, gets an `rtc.answer` back as the reply, that the data channel opens and carries the
channel handshake to a `welcome`, and that the daemon's status and `denrei doctor` report the
relay and the internet path's last attempt. It then moves a channel between the paths while
events of a session (a fake `claude`, fake_agents.py) stream: from the internet path to the local one, and after a broken connection back
to a new data channel, each time without a handshake, and checks that every event arrives
once, in order. Last, it stops the daemon and checks that the relay answers that the Mac is
offline.

Everything lives in a temporary directory; nothing touches your own denrei setup.
"""

import argparse
import json
import os
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, read_until, spawn
from fake_agents import Feed, owned_gone, use_fakes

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



STDIN = threading.Lock()


def write_line(proc, line):
    """One line to `proc`'s stdin, whole, whichever thread writes."""
    with STDIN:
        proc.stdin.write(line + "\n")
        proc.stdin.flush()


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


def dev_client(work, daemon, gateway, feed):
    # Paired over the local path while the daemon has a gateway, so the answer carries the
    # device's grant for the relay.
    dev_env = dict(os.environ, DENREI_HOME=os.path.join(work, "dev"),
                   DENREI_CONTROL_SOCK=os.path.join(work, "dev.sock"), NO_PROXY="127.0.0.1,localhost")
    pair = spawn([DENREI, "pair"], daemon.env)
    link = read_until(pair, lambda l: l.startswith("denrei://pair"), "the link").strip()
    assert "&g=" in link, f"the link has no pairing grant: {link}"
    dev = spawn([DENREI, "dev-client", "--pair", link, "--addr", daemon.addr, "--name", "e2e-device"], dev_env)
    confirm_pairing(pair, dev, "    ")
    with open(os.path.join(work, "dev", "dev-device.json")) as f:
        assert json.load(f).get("host_grant"), "the pairing answer carried no grant"
    print("paired over the local path; the answer carried the device's grant")

    client = spawn([DENREI, "dev-client", "--internet", "--gateway", gateway], dev_env)
    read_until(client, lambda l: l.startswith('{"relayed":"rtc.offer","status":200'), "the offer")
    print("the device's rtc.offer went through the relay to the daemon")
    opened = read_until(client, lambda l: l.startswith('{"open"'), "the data channel", seconds=30)
    print(f"the daemon's answer came back as the reply, and the data channel opened ({json.loads(opened)['open']})")
    welcome = json.loads(read_until(client, lambda l: l.startswith('{"welcome"'), "the welcome"))
    assert welcome["welcome"]["t"] == "welcome", welcome
    assert welcome["welcome"]["host"].get("grant"), "the welcome carried no grant"
    assert client.wait(timeout=10) == 0, client.stdout.read()
    print("the channel handshake ran on the data channel, and the device got its welcome")

    handshakes = daemon.log_text().count("device connected")
    client = spawn([DENREI, "dev-client", "--internet", "--gateway", gateway, "--switch", "--addr", daemon.addr],
                   dev_env)
    read_until(client, lambda l: l.startswith('{"welcome"'), "the welcome", seconds=40)
    move_mid_stream(daemon, client, handshakes, feed)
    return dev_env


def move_mid_stream(daemon, client, handshakes, feed):
    """Moves the channel of `client`, open on the internet path, to the local path and back
    while events stream."""
    feed = feed()
    seqs, finished = [], []

    def tools(names):
        feed.read(*(f"t{n}" for n in names))

    def collect(done):
        def pred(line):
            if line.startswith("{"):
                msg = json.loads(line)
                if msg.get("t") == "event" and msg.get("s") == feed.session:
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
    read_until(client, collect(lambda m: m.get("resumed") == "internet"), "the move back to the internet path",
               seconds=40)
    tools(range(25, 30))
    tools(["last"])
    read_until(client, collect(lambda m: m.get("kind") == "tool.finished" and m.get("tool_use_id") == "tlast"),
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


def swift_device(work, daemon, gateway, feed):
    env = dict(os.environ, NO_PROXY="127.0.0.1,localhost")
    d = os.path.join(work, "swift-device")
    pair = spawn([DENREI, "pair"], daemon.env)
    link = read_until(pair, lambda l: l.startswith("denrei://pair"), "the link").strip()
    if ARGS.pair_over_internet:
        assert "&g=" in link, f"the link has no pairing grant: {link}"
        dev = spawn([SWIFT, "pair", link, "--internet", "--gateway", gateway, "--rtc-config", RTC_CONFIG,
                     "--dir", d, "--name", "e2e-swift"], env)
        confirm_pairing(pair, dev, "Words:")
        print("paired over the internet path: pair.offer, its answer, and the pairing handshake on the data channel")
        status = daemon.control({"type": "app", "cmd": "status"})["output"]["internet"]
        assert status["last"]["mode"] == "pairing" and status["last"]["result"] == "connected", status
    else:
        dev = spawn([SWIFT, "pair", link, "--addr", daemon.addr, "--dir", d, "--name", "e2e-swift"], env)
        confirm_pairing(pair, dev, "Words:")
        print("paired over the local path")

    client = spawn([SWIFT, "connect", "--internet", "--dir", d, "--gateway", gateway,
                    "--rtc-config", RTC_CONFIG], env)
    read_until(client, lambda l: '"offer.sent"' in l, "the offer")
    print("the device's rtc.offer went through the relay to the daemon")
    opened = read_until(client, lambda l: l.startswith('{"open"'), "the data channel", seconds=30)
    print(f"the daemon's answer came back as the reply, and the data channel opened ({json.loads(opened)['open']})")
    welcome = json.loads(read_until(client, lambda l: '"t":"welcome"' in l, "the welcome"))
    assert welcome["t"] == "welcome", welcome
    assert client.wait(timeout=10) == 0, client.stdout.read()
    print("the channel handshake ran on the data channel, and the device got its welcome")

    handshakes = daemon.log_text().count("device connected")
    client = spawn([SWIFT, "connect", "--internet", "--dir", d, "--gateway", gateway,
                    "--rtc-config", RTC_CONFIG, "--switch", "--addr", daemon.addr], env)
    read_until(client, lambda l: '"t":"welcome"' in l, "the welcome", seconds=40)
    move_mid_stream(daemon, client, handshakes, feed)
    return None


def main(work):
    from real_gateway import LocalWorker
    work = os.path.realpath(work)
    project = os.path.join(work, "project")
    os.makedirs(project)
    worker = LocalWorker()
    gateway = worker.url
    daemon = None
    try:
        launch, log = use_fakes(work, project, work)
        config = (f'[relay]\ngateway = "{gateway}"\n\n'
                  '[transport]\nstun = []\ne2e_allow_unsignaled_classes = true\n\n'
                  + launch + "dev_local_clients = true\n")
        daemon = Daemon(DENREI, work, config=config)
        print(f"daemon listening on {daemon.addr}, gateway at {gateway}")
        with deadline(30, "the daemon's relay connection"):
            while True:
                status = daemon.control({"type": "app", "cmd": "status"})["output"]
                if status["relay"]["state"] == "connected":
                    break
                time.sleep(0.2)
        assert status["internet"]["enabled"] is True, status["internet"]
        print("the daemon proved its key to the gateway: the relay is connected, the internet path is on")

        device = swift_device if SWIFT else dev_client
        dev_env = device(work, daemon, gateway, lambda: Feed(daemon, work, log, project))

        internet = daemon.control({"type": "app", "cmd": "status"})["output"]["internet"]
        assert internet["last"]["result"] == "connected" and internet["last"]["mode"] == "device", internet
        doctor = daemon.run(["doctor"]).stdout
        assert "ok    internet path:" in doctor, doctor
        assert "relay: connected" in daemon.run(["status"]).stdout
        print("the status and denrei doctor report the relay and the attempt")

        if dev_env:
            # With the daemon gone, the relay answers at once that the Mac is offline.
            daemon.stop()
            client = spawn([DENREI, "dev-client", "--internet", "--gateway", gateway], dev_env)
            line = read_until(client, lambda l: l.startswith('{"relayed"'), "the offline answer")
            assert json.loads(line)["status"] == 503, line
            client.wait(timeout=10)
            print("with the daemon stopped, the relay answered that the Mac is offline")
        print("internet e2e: ok")
    finally:
        worker.close()
        if daemon:
            daemon.stop()
            owned_gone()


with tempfile.TemporaryDirectory(prefix="denrei-net-") as work:
    main(work)
