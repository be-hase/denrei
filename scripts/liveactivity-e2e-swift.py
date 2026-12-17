#!/usr/bin/env python3
"""End-to-end check of Live Activities from the Swift client, through a fake gateway.

The same fake gateway and APNs as liveactivity-e2e.py (`FakeGateway`, which checks every
push request as the gateway does and keeps the APNs request it would make), with the device
played by `denrei-swift-dev`, the Swift client of ios/DenreiKit: its addresses for made-up Live
Activity tokens are issued by DenreiKit, its `liveactivity.token` and `liveactivity.end`
commands are DenreiKit's, and it opens the daemon's push-to-start reference as the app does.

It checks that an activity's token gets the session's state at once, that an instruction
from the device makes it running with the turn's generation, that an approval goes at once
at priority 10, that an activity ended on the device stays ended (a later token, of a higher
generation too, is refused with `ended` and nothing is pushed), and that a session that needs
you starts an activity on a device in the background, with a reference only it can open,
whose token is then taken with that reference.

    cargo build --manifest-path daemon/Cargo.toml
    swift build --package-path ios/DenreiKit
    python3 scripts/liveactivity-e2e-swift.py daemon/target/debug/denrei ios/DenreiKit/.build/debug/denrei-swift-dev

Everything lives in a temporary directory; nothing touches your own denrei setup.
"""

import argparse
import importlib.util
import json
import os
import secrets
import sys
import tempfile
import time

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, Hook, canonical_b64, read_until, spawn

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("liveactivity_e2e", os.path.join(HERE, "liveactivity-e2e.py"))
la = importlib.util.module_from_spec(spec)
spec.loader.exec_module(la)


class Swift:
    """`denrei-swift-dev connect`, typed into; it prints every message from the daemon as a
    JSON line."""

    def __init__(self, swift, home, daemon, session, env):
        self.proc = spawn([swift, "connect", "--dir", home, "--addr", daemon.addr, "--session", session], env)
        welcome = json.loads(read_until(self.proc, lambda l: l.startswith('{"t":"welcome"'), "the welcome"))
        self.host_name = welcome["host"]["name"]

    def say(self, line):
        self.proc.stdin.write(line + "\n")
        self.proc.stdin.flush()

    def line(self, pred, what):
        return read_until(self.proc, pred, what, seconds=20)

    def result(self, pred, what):
        """The next command result that `pred` takes (other messages are passed over)."""
        def taken(l):
            if not l.startswith("{"):
                return False
            m = json.loads(l)
            return m.get("t") == "result" and pred(m)
        return json.loads(self.line(taken, what))

    def event(self, pred, what):
        def taken(l):
            if not l.startswith("{"):
                return False
            m = json.loads(l)
            return m.get("t") == "event" and pred(m)
        return json.loads(self.line(taken, what))

    def close(self):
        try:
            self.say("/quit")
            self.proc.stdin.close()
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()


def token_taken(activity, gen):
    return lambda m: m.get("ok") and (m.get("data") or {}).get("activity") == activity \
        and (m.get("data") or {}).get("gen") == gen


def main(work, swift):
    gateway = la.FakeGateway()
    daemon = None
    client = None
    hooks = []
    try:
        daemon = Daemon(la.DENREI, work, config=f'[push]\ngateway = "{gateway.url}"\n')
        print(f"daemon listening on {daemon.addr}, gateway at {gateway.url}")
        home = os.path.join(work, "swift")
        env = dict(os.environ, NO_PROXY="127.0.0.1,localhost")
        p = spawn([la.DENREI, "pair"], daemon.env)
        link = read_until(p, lambda l: l.startswith("denrei://pair"), "the link").strip()
        dev = spawn([swift, "pair", link, "--addr", daemon.addr, "--dir", home, "--name", "swift"], env)
        read_until(p, lambda l: l.startswith("Words:"), "the words")
        read_until(dev, lambda l: l.startswith("Words:"), "the device words")
        p.stdin.write("y\n")
        p.stdin.flush()
        assert p.wait(timeout=30) == 0 and dev.wait(timeout=30) == 0
        with open(os.path.join(home, "device.json")) as f:
            host_id = json.load(f)["host"]["id"]

        sid = "claude:e2e-one"
        client = Swift(swift, home, daemon, sid, env)
        client.say("/owner")
        owner = client.line(lambda l: l.startswith("owner "), "the device's key").split()[1].strip()
        client.say('/prefs {"live_activity": "standard"}')
        client.result(lambda m: m.get("ok") and "live_activity" in json.dumps(m.get("data")), "the preferences")
        stop = la.rc_on(daemon, "e2e-one")
        hooks.append(stop)
        client.event(lambda m: m.get("s") == sid, "the session")

        # The token of an activity the device started: the state at once.
        token_a = secrets.token_hex(32)
        before = int(time.time())
        client.say(f"/la A {sid} 1 {gateway.issue(token_a, 'ios-liveactivity', owner)}")
        client.result(token_taken("A", 1), "the token's result")
        apns = gateway.expect(token_a, "the new token")
        t = la.check_times(apns, before, int(time.time()))
        aps = apns["payload"]["aps"]
        idle_since = aps["content-state"]["since"]
        assert before - 30 <= idle_since <= t, apns
        assert apns["priority"] == 5 and aps == {
            "timestamp": t, "event": "update", "content-state": la.content(since=idle_since, dir="project"),
            "stale-date": t + 3600, "relevance-score": 25,
        }, apns
        gateway.expect_none("nothing changed")
        print("ok: a token from the Swift client gets the session's state at once")

        # An instruction from the device: running, with the turn's generation.
        client.say("build it")
        delivered = stop.reply()
        assert delivered["type"] == "deliver" and delivered["text"] == "[denrei] build it", delivered
        stop.ack(delivered["promptId"])
        out = stop.reply()
        assert out["type"] == "result" and out["output"]["decision"] == "block", out
        stop.close()
        turn = client.event(lambda m: m.get("s") == sid and m.get("kind") == "turn.updated"
                            and m.get("state") == "running", "the running turn")
        apns = gateway.expect(token_a, "the running turn")
        cs = apns["payload"]["aps"]["content-state"]
        assert cs["state"] == "running" and cs["gen"] == turn["gen"] and cs["started"] == cs["since"], cs
        print("ok: an instruction from the Swift client makes it running, with the turn's generation")

        # An approval: needs you, at once and at priority 10.
        tool = {"tool_name": "Bash", "tool_input": {"command": "make deploy"}}
        approval = Hook(daemon, "PermissionRequest", {"session_id": "e2e-one", "prompt_id": "p1", **tool})
        hooks.append(approval)
        apns = gateway.expect(token_a, "the approval")
        cs = apns["payload"]["aps"]["content-state"]
        assert apns["priority"] == 10 and cs["state"] == "needs_you" and cs["gen"] == turn["gen"], apns
        print("ok: needing you goes at once at priority 10")

        # Ended on the device: nothing more, and no token brings it back, a newer one included.
        client.say("/la-end A")
        client.result(lambda m: m.get("ok"), "the end's result")
        client.say(f"/la A {sid} 2 {gateway.issue(secrets.token_hex(32), 'ios-liveactivity', owner)}")
        refused = client.result(lambda m: not m.get("ok"), "the refusal of an ended activity's token")
        assert refused.get("code") == "ended", refused
        gateway.expect_none("an activity ended on the device")
        print("ok: an activity ended from the Swift client stays ended")

        # A remote start: wanted, a push-to-start address, and the app in the background.
        token_start = secrets.token_hex(32)
        client.say('/prefs {"live_activity": "minimal", "live_activity_start": true}')
        client.result(lambda m: m.get("ok") and "live_activity_start" in json.dumps(m.get("data")), "the preferences")
        client.say(f"/address ios-start 1 {gateway.issue(token_start, 'ios-start', owner)}")
        client.result(lambda m: m.get("ok") and "ios-start" in json.dumps(m.get("data")), "the start address")
        client.say("/bg")
        time.sleep(1)
        sid2 = "claude:e2e-two"
        stop2 = la.rc_on(daemon, "e2e-two")
        hooks.append(stop2)
        client.event(lambda m: m.get("s") == sid2, "the second session")
        ask = Hook(daemon, "PermissionRequest", {"session_id": "e2e-two", "prompt_id": "p0", **tool})
        hooks.append(ask)
        apns = gateway.expect(token_start, "the remote start")
        aps = apns["payload"]["aps"]
        t = la.check_times(apns, before, int(time.time()))
        assert apns["priority"] == 10 and aps["event"] == "start", apns
        assert aps["attributes-type"] == "DenreiActivityAttributes" and aps["attributes"]["host"] == host_id, aps
        assert aps["content-state"]["state"] == "needs_you" and aps["input-push-token"] == 1, aps
        client.say(f"/open {aps['attributes']['ref']}")
        opened = json.loads(client.line(lambda l: l.startswith("opened ") or l.startswith("open failed"),
                                        "the reference").split(" ", 1)[1])
        assert opened["t"] == "liveactivity.start" and opened["s"] == sid2, opened
        assert canonical_b64(opened["id"], 16) and t - 5 <= opened["at"] <= t, opened
        # Opened by this device only: a reference that isn't sealed to it doesn't open.
        client.say("/open AAAA")
        assert client.line(lambda l: l.startswith("open"), "a reference not for it").startswith("open failed")
        print("ok: a session that needs you starts an activity, whose reference the Swift client opens")

        # The started activity's token comes with the reference's id; the content follows.
        token_b = secrets.token_hex(32)
        client.say(f"/la B {sid2} 1 {gateway.issue(token_b, 'ios-liveactivity', owner)} {opened['id']}")
        client.result(token_taken("B", 1), "the started token's result")
        apns = gateway.expect(token_b, "the started activity's token")
        aps = apns["payload"]["aps"]
        assert aps["event"] == "update" and aps["content-state"]["state"] == "needs_you", apns
        gateway.expect_none("a second start for the session")
        print("ok: the started activity's token is taken with its reference")

        assert not gateway.refused, gateway.refused
        print("liveactivity e2e (Swift): all checks passed")
    except BaseException:
        if daemon is not None:
            print("---- daemon log ----\n" + daemon.log_text()[-6000:], file=sys.stderr)
        raise
    finally:
        for h in hooks:
            h.close()
        if client is not None:
            client.close()
        if daemon is not None:
            daemon.stop()
        gateway.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of Live Activities from the Swift client.")
    parser.add_argument("denrei", help="the denrei binary")
    parser.add_argument("swift", help="the denrei-swift-dev binary")
    args = parser.parse_args()
    la.DENREI = os.path.abspath(args.denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-liveactivity-e2e-swift-") as work:
        main(work, os.path.abspath(args.swift))
