#!/usr/bin/env python3
"""End-to-end check of notifications, from the agent to what APNs would get.

Runs the gateway Worker locally (real_gateway.LocalWorker: workerd through Miniflare; needs
Node.js and `npm ci` in gateway/), which prints what it would send to APNs and sends nothing, a
daemon with that gateway, and a fake `claude` (fake_agents.py). The device, `denrei dev-client`,
gives the daemon a notification address over the local path and goes away. The script then checks
that an approval, a turn that ended, and one that failed each reach APNs once, in the form the
app expects, that the device can open what they say, and that nothing comes for a kind that is
off, for a stopped turn, or once the device is revoked. Then an Android device, the terminal
client of the device core (denrei-device), pairs and goes away, and gets what FCM would.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    cargo build --manifest-path daemon/Cargo.toml -p denrei-device --example device
    python3 scripts/notify-e2e.py daemon/target/debug/denrei

Everything lives in a temporary directory; nothing touches your own denrei setup.
"""

import argparse
import json
import os
import queue
import sys
import tempfile
import time

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from device_client import DeviceClient, discovery, pair
from e2e_support import Daemon, deadline, pair_dev_client, read_until, require_dev_client, spawn
from fake_agents import owned_gone, use_fakes
from real_gateway import LocalWorker

parser = argparse.ArgumentParser(description="End-to-end check of notifications.")
parser.add_argument("denrei", help="a denrei binary built with --features dev-client")
DENREI = os.path.abspath(parser.parse_args().denrei)
DEVICE = os.path.join(os.path.dirname(DENREI), "examples", "device")
require_dev_client(DENREI)
HOLD = 3  # seconds before the daemon tells of an event


class Device:
    """`denrei dev-client` as the paired device: connected only inside `with`."""

    def __init__(self, daemon, env, history=0):
        self.daemon, self.env, self.history = daemon, env, str(history)

    def __enter__(self):
        self.client = spawn([DENREI, "dev-client", "--device", "--addr", self.daemon.addr,
                             "--history", self.history, "--raw"], self.env)
        self.until(lambda l: "/help for commands" in l, "the welcome")
        return self

    def __exit__(self, *_):
        if self.client.poll() is None:
            self.send("/quit")
            self.client.wait(timeout=10)

    def send(self, line):
        self.client.stdin.write(line + "\n")
        self.client.stdin.flush()

    def until(self, pred, what):
        return read_until(self.client, pred, what)

    def result(self, line):
        self.send(line)
        r = json.loads(self.until(lambda l: l.startswith("{") and '"command_id"' in l and '"ok"' in l, line))
        assert r["ok"], r
        return r


def android(work, daemon, worker, project):
    """An Android device of its own: it starts a turn, and is told of it through FCM."""
    phone = DeviceClient(DEVICE, os.path.join(work, "android"), "--notify-key", worker.notify_key)
    host = pair(DENREI, daemon, phone, "e2e-android", daemon)
    phone.do("services", services=discovery(host, daemon.addr))

    def connect():
        phone.do("connect", host=host["id"])
        phone.until("msg", lambda m: m["t"] == "caught_up", 60)

    def told(on):
        """The Mac took what the user wants."""
        while json.load(open(os.path.join(work, "android", "hosts.json")))[0].get("notify_told", []) != on:
            time.sleep(0.1)

    def command(op, **fields):
        phone.do("send", host=host["id"], id=op, json=json.dumps(
            {"t": "cmd", "id": op, "command_id": f"{op}-{time.time()}", "sent_at": int(time.time() * 1000), "op": op, **fields}))
        r = phone.until("msg", lambda m: m["t"] == "result" and m["id"] == op)
        assert r["ok"], r

    def leave():
        phone.do("disconnect", host=host["id"], keep=True)
        phone.state("offline")

    phone.do("notifies", shows=True, token="fid-e2e")
    with deadline(60, "the Mac to take the address", phone.proc):
        connect()
        told(["answer", "done"])
    command("launch.start", agent="claude", path=project, prompt="approve: make")
    session = phone.until("msg", lambda m: m.get("kind") == "approval.requested", 60)["s"]
    leave()

    def push(reason):
        try:
            p = worker.fcm.get(timeout=20)
        except queue.Empty:
            raise SystemExit(f"no FCM message for {reason}:\n" + daemon.log_text()[-3000:]) from None
        m = p["message"]
        assert p["path"] == "/v1/projects/local/messages:send" and m["fid"] == "fid-e2e", p
        assert m["android"]["restricted_package_name"] == "app.example" and "notification" not in m, m
        data = m["data"]
        assert data["host"] == host["id"], data
        phone.do("read_notification", host=data["host"], message=data["message"])
        said = phone.until("answer", lambda a: isinstance(a, dict) and "event" in a)
        assert (said["reason"], said["s"], said["quiet"]) == (reason, session, False), said
        return data["replaces"]

    first = push("approval")
    print("an approval reached FCM, and the Android device opened it")
    phone.do("connect", host=host["id"])
    phone.state("online")
    phone.do("notify", host=host["id"], on=["answer"])
    with deadline(20, "the Mac to take the change", phone.proc):
        told(["answer"])
    phone.do("notifies", shows=False, token="fid-e2e")
    with deadline(20, "the Mac to be told that nothing shows", phone.proc):
        told([])
    phone.do("notifies", shows=True, token="fid-e2e")
    phone.do("notify", host=host["id"], on=["answer", "done"])
    with deadline(20, "the Mac to be told again", phone.proc):
        told(["answer", "done"])
    print("what the user and the system change reached the Mac at once")
    command("turn.stop", s=session)
    leave()
    time.sleep(HOLD + 3)
    assert worker.fcm.empty() and first
    phone.quit()


def main(work):
    work = os.path.realpath(work)
    project = os.path.join(work, "project")
    os.makedirs(project)
    worker = daemon = None
    try:
        worker = LocalWorker()
        launch, _ = use_fakes(work, project, work)
        daemon = Daemon(DENREI, work, f'[relay]\ngateway = "{worker.url}"\n\n[transport]\nstun = []\n\n' + launch)
        env = pair_dev_client(DENREI, daemon, work, "e2e-device")
        device = Device(daemon, env)
        replaces = []

        def push(reason):
            """The next push, opened by the device; nothing else may be on its way."""
            try:
                p = worker.pushes.get(timeout=20)
            except queue.Empty:
                raise SystemExit(f"no push for {reason}:\n" + daemon.log_text()[-3000:]) from None
            assert p["path"] == "/3/device/" + "07" * 32 and p["topic"] == "app.example", p
            payload = p["payload"]
            assert payload["aps"]["mutable-content"] == 1, payload
            with device:
                sealed = max((v for v in payload["denrei"].values() if isinstance(v, str)), key=len)
                device.send(f"/opened {sealed}")
                said = json.loads(device.until(lambda l: l.startswith("notification "), "what it says")
                                  .split(" ", 1)[1])
            assert said["reason"] == reason and said["s"] == session, said
            assert abs(said["t"] - time.time()) < 60, said
            replaces.append(p["replaces"])
            quiet(1)
            return said

        def quiet(seconds):
            time.sleep(seconds)
            assert worker.pushes.empty(), worker.pushes.get()

        def tell(line, state):
            """The device sends `line` and goes once the session's turn is `state`."""
            with device:
                if session:
                    device.send(f"/use {session}")
                device.send(line)
                device.until(lambda l: '"turn.updated"' in l and f'"state":"{state}"' in l, f"{line}: {state}")

        session = None
        with device:
            device.result(f"/notify {worker.notify_key} answer done")
            device.send(f"/launch claude {project} approve: make")
            bound = json.loads(device.until(lambda l: '"launch.updated"' in l and '"bound"' in l, "the session"))
            session = bound["session"]
            device.until(lambda l: '"approval.requested"' in l, "the approval")
        said = push("approval")
        assert said["title"], said
        print("an approval reached APNs, sealed to the device")

        with Device(daemon, env, history=50) as d:
            d.until(lambda l: '"approval.requested"' in l, "the approval, from the history")
            d.send("/allow")
            d.until(lambda l: '"approval.resolved"' in l, "the decision")
        push("done")
        print("so did the turn's end")

        tell("fail: You've hit your limit", "running")
        push("failed")
        assert len(set(replaces)) == 1, replaces
        print("and a turn that failed; each takes the place of the one before")

        with device:
            device.result(f"/notify {worker.notify_key} answer")
        tell("only this", "running")
        quiet(HOLD + 3)
        print("nothing came for a kind that is off")

        with device:
            device.result(f"/notify {worker.notify_key} answer done")
        tell("slow: work", "running")
        tell("/stop", "idle")
        quiet(HOLD + 3)
        print("nothing came for a stopped turn")

        with device:
            device.send(f"/use {session}")
            device.send("approve: make")
            device.until(lambda l: '"approval.requested"' in l, "the approval")
        r = daemon.run(["devices", "revoke", "e2e-device"])
        assert r.returncode == 0, r.stderr
        quiet(HOLD + 3)
        print("nothing came once the device was revoked")

        android(work, daemon, worker, project)
        assert worker.pushes.empty()
        print("notify e2e: ok")
    finally:
        if worker:
            worker.close()
        if daemon:
            daemon.stop()
            owned_gone()


with tempfile.TemporaryDirectory(prefix="denrei-notify-") as work:
    main(work)
