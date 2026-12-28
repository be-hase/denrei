"""The device core (denrei-device) in a terminal, its example `device`, for the end-to-end scripts."""

import base64
import hashlib
import hmac
import json
import os
import time
import urllib.parse

from e2e_support import read_until, spawn, unb64


def tag(key, *parts):
    mac = hmac.new(key, b"".join(parts), hashlib.sha256).digest()[:10]
    return base64.b32encode(mac).decode().lower()


class DeviceClient:
    """The terminal client `binary`, with its keys and Macs in `directory`."""

    def __init__(self, binary, directory, *options):
        self.proc = spawn([binary, directory, *options], os.environ)

    def do(self, what, **args):
        self.proc.stdin.write(json.dumps({"do": what, **args}) + "\n")
        self.proc.stdin.flush()

    def until(self, kind, pred=lambda d: True, seconds=30):
        found = []

        def check(line):
            m = json.loads(line) if line.startswith("{") else {}
            if m.get("kind") == kind and pred(m.get("data")):
                found.append(m.get("data"))
                return True
            return False
        read_until(self.proc, check, kind, seconds)
        return found[0]

    def state(self, state, **also):
        return self.until("state", lambda d: d["state"] == state and all(d.get(k) == v for k, v in also.items()), 60)

    def quit(self):
        self.proc.stdin.close()
        assert self.proc.wait(timeout=10) == 0, self.proc.stdout.read()


def pair(denrei, daemon, device, name, proxy=None):
    """Pairs, over the local network when `proxy` has the address the Mac is at."""
    mac = spawn([denrei, "pair"], daemon.env)
    link = read_until(mac, lambda l: l.startswith("denrei://pair"), "the link").strip()
    if proxy:
        ticket = unb64(urllib.parse.parse_qs(urllib.parse.urlparse(link).query)["t"][0])
        device.do("services", services=[{"name": tag(ticket, b"denrei-local-pair/1"), "addrs": [proxy.addr]}])
    device.do("pair", link=link, name=name, model="e2e")
    there = read_until(mac, lambda l: l.startswith("Words:"), "the words", 60).split(":", 1)[1].split()
    here = device.until("pair.words")
    assert here["words"] == there and here["name"], (here, there)
    device.do("answer_pairing", pairing=here["pairing"], matches=True)
    mac.stdin.write("y\n")
    mac.stdin.flush()
    host = device.until("pair.done")["host"]
    assert mac.wait(timeout=30) == 0, mac.stdout.read()
    device.do("add", record=host)
    assert device.until("answer", lambda a: a and "id" in a if isinstance(a, dict) else False)
    return host


def discovery(host, addr):
    day = str(int(time.time()) // 86400).encode()
    return [{"name": tag(unb64(host["discovery_key"]), b"denrei-local/1", day), "addrs": [addr]}]
