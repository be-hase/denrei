#!/usr/bin/env python3
"""A Mac for the Android app in an emulator: a daemon with the fake agents of fake_agents.py.

The emulator has a network of its own, so the app doesn't find the Mac there: this script tells
a debug build of the app where it is. It opens a pairing link in the app, and answers the
pairing at the Mac's end once the words show; answer it in the app too. The daemon then runs
until it is interrupted, or its standard input ends. `pair` on the standard input pairs again,
and `mac` tells the app again where the Mac is.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    (cd android && ./gradlew installDebug)
    python3 scripts/android-emulator.py daemon/target/debug

With `--notify`, the gateway runs here too (real_gateway.py, which needs `npm ci` in gateway/), and
what it sends to FCM goes to the app as Google Play services hands it over. Once notifications are
allowed in the app, `token` on the standard input registers it. The emulator's image is
one with Google APIs, but without Google Play, whose shell can be root. Build the app with these in
android/local.properties, whose key is no secret:

    denrei.notify.development=BI5TO2-gv3tGJbswZnwB-2B--fi4qA_vWzAGKHAxh7Kjc-sdveAzGDZtBp-DpvWQAFPHNjPLBBshxV4ahsH0ALQ
    denrei.firebase.development=../scripts/fake-firebase.json

Everything lives in the empty directory `--work`, or in a temporary one; nothing touches your
own denrei setup.
"""

import argparse
import base64
import hashlib
import hmac
import json
import os
import shlex
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, read_until, spawn, unb64
from fake_agents import owned_gone, use_fakes
from real_gateway import LocalWorker

ADB = os.path.join(os.environ.get("ANDROID_HOME", os.path.expanduser("~/Library/Android/sdk")), "platform-tools/adb")
APP = "dev.hsbrysk.denrei.debug/dev.hsbrysk.denrei.MainActivity"
RECEIVER = "dev.hsbrysk.denrei.debug/com.google.firebase.iid.FirebaseInstanceIdReceiver"
# The gateway's notification key with --notify. Nothing real is sealed to it.
NOTIFY_SECRET = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAc"
TOKEN = "emulator"


def tag(key, *parts):
    mac = hmac.new(key, b"".join(parts), hashlib.sha256).digest()[:10]
    return base64.b32encode(mac).decode().lower()


def start_app(*args):
    """`am start` with `args`, which the emulator's shell reads."""
    command = " ".join(shlex.quote(a) for a in ("am", "start", "-n", APP, *args))
    subprocess.run([ADB, "shell", command], check=True, stdout=subprocess.DEVNULL)


def firebase(action, **extras):
    """What Google Play services tells the app: only it may, or root."""
    args = ["am", "broadcast", "-n", RECEIVER, "-a", action]
    for name, value in extras.items():
        args += ["--es", name, value]
    command = " ".join(shlex.quote(a) for a in args)
    subprocess.run([ADB, "shell", command], check=True, stdout=subprocess.DEVNULL)


def deliver(worker):
    """Hands the app what the gateway sent to FCM."""
    while True:
        message = worker.fcm.get()["message"]
        assert message["fid"] == TOKEN, message
        firebase("com.google.android.c2dm.intent.RECEIVE", **message["data"])
        print("delivered a notification", flush=True)


def tell(daemon, name):
    """The Mac as the emulator reaches it: 10.0.2.2 is this machine's loopback."""
    port = daemon.addr.rsplit(":", 1)[1]
    start_app("--es", "denrei.services", json.dumps([{"name": name, "addrs": [f"10.0.2.2:{port}"]}]))


def tell_paired(daemon, work):
    """By the name a paired device looks for today, which comes from the discovery key."""
    db = sqlite3.connect(f"file:{work}/host/denrei.db?mode=ro", uri=True)
    try:
        [key] = db.execute("SELECT value FROM meta WHERE key = 'discovery_key'").fetchone()
    finally:
        db.close()
    tell(daemon, tag(unb64(key), b"denrei-local/1", str(int(time.time()) // 86400).encode()))


def pair(daemon, denrei):
    mac = spawn([denrei, "pair"], daemon.env)
    link = read_until(mac, lambda l: l.startswith("denrei://pair"), "the link").strip()
    ticket = unb64(urllib.parse.parse_qs(urllib.parse.urlparse(link).query)["t"][0])
    tell(daemon, tag(ticket, b"denrei-local-pair/1"))
    start_app("-a", "android.intent.action.VIEW", "-d", link)
    print("go on with the pairing in the app", flush=True)
    print(read_until(mac, lambda l: l.startswith("Words:"), "the words", 300).strip(), flush=True)
    mac.stdin.write("y\n")
    mac.stdin.flush()
    assert mac.wait(timeout=120) == 0, mac.stdout.read()


def main(work, args):
    denrei = os.path.abspath(os.path.join(args.target, "denrei"))
    projects = [os.path.join(work, name) for name in ("shop", "notes")]
    if os.listdir(work):
        raise SystemExit(f"{work} is not empty")
    for path in projects:
        os.makedirs(path)
    subprocess.run(["git", "init", "-q", projects[0]], check=True)
    config, _ = use_fakes(work, *projects)
    worker = None
    if args.notify:
        # It starts anew as root, and is gone for a moment.
        subprocess.run([ADB, "root"], check=True, stdout=subprocess.DEVNULL)
        while subprocess.run([ADB, "shell", "id", "-u"], capture_output=True, text=True).stdout.strip() != "0":
            time.sleep(0.5)
        worker = LocalWorker("--notify-secret", NOTIFY_SECRET, "--notify-app", APP.split("/")[0])
        threading.Thread(target=deliver, args=(worker,), daemon=True).start()
        config = f'[relay]\ngateway = "{worker.url}"\n\n[transport]\nstun = []\n\n' + config
    daemon = Daemon(denrei, work, config + "dev_local_clients = true\n")
    try:
        print(f"the daemon runs in {work}", flush=True)
        pair(daemon, denrei)
        tell_paired(daemon, work)
        print("running; Ctrl-C ends it", flush=True)
        for line in sys.stdin:
            if line.strip() == "pair":
                pair(daemon, denrei)
            if line.strip() == "token":
                firebase("com.google.firebase.messaging.FCM_REGISTERED", token=TOKEN)
            else:
                tell_paired(daemon, work)
    except KeyboardInterrupt:
        pass
    finally:
        if worker:
            worker.close()
        daemon.stop()
        owned_gone()


parser = argparse.ArgumentParser(description="A Mac with fake agents for the Android app in an emulator.")
parser.add_argument("target", help="the directory with the denrei binary")
parser.add_argument("--notify", action="store_true", help="with notifications, through a gateway run here")
parser.add_argument("--work", help="an empty directory to run in")
ARGS = parser.parse_args()
if ARGS.work:
    os.makedirs(ARGS.work, exist_ok=True)
    main(os.path.realpath(ARGS.work), ARGS)
else:
    with tempfile.TemporaryDirectory(prefix="denrei-android-") as directory:
        main(os.path.realpath(directory), ARGS)
