#!/usr/bin/env python3
"""Plays scenarios (protocol/scenarios) in the iPhone's app and in Android's, and compares.

    scripts/scenarios.py record               write what the iPhone's app shows as what is expected
    scripts/scenarios.py compare              play random scenarios in both, and compare them
    scripts/scenarios.py compare --log        and what this Mac's Denrei has stored
    scripts/scenarios.py speed                how long both take for a long conversation
    scripts/scenarios.py compare --against D  the iPhone's app here with the one of the checkout D

Each app's own tests check the scenarios of the repository. This is for what they don't: `record`
after a scenario was added or something was changed on purpose (look at the diff before it is
committed), and `compare` for sequences nobody thought of. A random scenario that differs is written
to a directory this names; `--seed` makes the same ones again.

Where both apps are the same code, comparing them shows little. `--against` plays the scenarios in the
iPhone's app of another checkout (a worktree of an earlier commit, with its own build of the library)
in place of Android's: for a change that isn't meant to change what is shown.

`--log` reads the events in ~/Library/Application Support/denrei/denrei.db, and changes nothing there.
They are your conversations: they go to a temporary directory that is deleted at the end, and what is
printed says where the apps differ, never what is said there.

Needs Xcode with the simulator (--simulator, "iPhone 17 Pro"), the app's build (scripts/
build-rtc-xcframework.sh first) and the Android SDK (ANDROID_HOME, JAVA_HOME).
"""

import argparse
import json
import os
import random
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unicodedata
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCENARIOS = ROOT / "protocol" / "scenarios"
LOG = Path.home() / "Library" / "Application Support" / "denrei" / "denrei.db"
T = 1_765_700_000_000


def scenarios(directory):
    return sorted(p for p in directory.glob("*.json") if not p.name.endswith(".expected.json"))


# Playing them


def run(name, command, cwd, env, private):
    done = subprocess.run(command, cwd=cwd, env={**os.environ, **env}, stdin=subprocess.DEVNULL, capture_output=True, text=True)
    if done.returncode != 0:
        if private:
            # A failed test may quote what it was given.
            sys.exit(f"{name} didn't play them. Without --log this says why.")
        lines = [l for l in (done.stdout + done.stderr).splitlines() if any(w in l for w in ("error:", "e: ", "✘", "AssertionError", "FAILED"))]
        sys.exit("\n".join([f"{name} didn't play them:"] + (lines or (done.stdout + done.stderr).splitlines())[-20:]))


def play_ios(source, out, simulator, private=False, root=ROOT, fast=False):
    """`fast`: compiled as a release is, but with its tests."""
    subprocess.run(["xcodegen", "generate", "-q"], cwd=root / "ios", check=True)
    run("The iPhone's app" + ("" if root == ROOT else f" of {root}"), [
        "xcodebuild", "-project", "Denrei.xcodeproj", "-scheme", "Denrei", "-destination", f"platform=iOS Simulator,name={simulator}",
        "-derivedDataPath", "build/dd-speed" if fast else "build/dd-test", "-only-testing:DenreiTests/ScenarioTests", "test",
        *(["SWIFT_OPTIMIZATION_LEVEL=-O", "SWIFT_COMPILATION_MODE=wholemodule"] if fast else []),
    ], root / "ios", {"TEST_RUNNER_DENREI_SCENARIOS": str(source), "TEST_RUNNER_DENREI_SCENARIOS_OUT": str(out)}, private)


def play_android(source, out, private=False):
    run("Android's app", ["./gradlew", ":app:testDebugUnitTest", "--tests", "*ScenarioTest*"], ROOT / "android",
        {"DENREI_SCENARIOS": str(source), "DENREI_SCENARIOS_OUT": str(out)}, private)


def players(args, fast=False):
    """The two that are compared: the name of each, and what plays the scenarios in it."""

    def here(source, out, private=False):
        play_ios(source, out, args.simulator, private, fast=fast)

    def there(source, out, private=False):
        play_ios(source, out, args.simulator, private, args.against.resolve(), fast)

    return {"here": here, "there": there} if args.against else {"iPhone": here, "Android": play_android}


def came(out, name):
    """What came out of one, after making sure that it did."""
    file = out / name
    if not file.exists():
        sys.exit(f"{name} wasn't played in {out.name}")
    return plain(json.loads(file.read_text()))


def plain(x):
    """Numbers as one kind, so that 1.0 is 1. Accents too: of two texts that read the same, Swift may
    keep the one it has."""
    if isinstance(x, str):
        return unicodedata.normalize("NFC", x)
    if isinstance(x, float) and x.is_integer() and abs(x) < 9e18:
        return int(x)
    if isinstance(x, list):
        return [plain(i) for i in x]
    if isinstance(x, dict):
        return {k: plain(v) for k, v in x.items()}
    return x


# Comparing


def take(shown, changes):
    for key, value in changes.items():
        if value is None:
            shown.pop(key, None)
        elif isinstance(value, dict) and value.keys() == {"keep", "then"}:
            shown[key] = shown[key][: value["keep"]] + value["then"]
        else:
            shown[key] = value


def differences(a, b):
    """The first step after which the two show something else, and what."""
    one, other = {}, {}
    for n, (x, y) in enumerate(zip(a, b), 1):
        take(one, x)
        take(other, y)
        keys = sorted(k for k in one.keys() | other.keys() if not same(one.get(k), other.get(k)))
        if keys:
            return n, [(k, *narrowed(one.get(k), other.get(k))) for k in keys]
    return (min(len(a), len(b)), [("steps", len(a), len(b))]) if len(a) != len(b) else None


def same(a, b):
    """`==`, but true isn't 1."""
    return a == b and json.dumps(a, sort_keys=True) == json.dumps(b, sort_keys=True)


def narrowed(a, b):
    """Of two lists, the first entries that differ."""
    if isinstance(a, list) and isinstance(b, list):
        at = next((i for i, (x, y) in enumerate(zip(a, b)) if not same(x, y)), min(len(a), len(b)))
        return a[at : at + 1], b[at : at + 1]
    return a, b


def report(name, found, private, every, names):
    n, facts = found
    print(f"{name}, step {n}:" if every == 1 else f"{name}, steps {(n - 1) * every + 1} to {n * every}:")
    width = max(map(len, names))
    for key, *values in facts:
        if private:
            # A session's id and a launch's are left out too.
            what = key.split(" ")[-1] if " " in key and not key.startswith("launch") else key.split(" ")[0]
            print(f"  {what}{inside(*values)}")
        else:
            print(f"  {key}")
            for name, value in zip(names, values):
                print(f"    {name:<{width}} {json.dumps(value, ensure_ascii=False)[:400]}")


def inside(a, b):
    """The fields that differ in the first entry of a list that does, by their names."""
    if not (isinstance(a, list) and isinstance(b, list)):
        return ""
    if not a or not b or not isinstance(a[0], dict) or not isinstance(b[0], dict):
        return ": an entry more" if len(a) != len(b) else ""
    return ": " + ", ".join(sorted(k for k in a[0].keys() | b[0].keys() if not same(a[0].get(k), b[0].get(k))))


# Random ones


class Random:
    """What a Mac could say, and a user do, in any order. Few ids, so that they are about each other."""

    TEXTS = ["go on", "run it", "", " ", "one\ntwo", "**done**", "日本語です。", "/review 42", "a\r\nb\r\n", "```\ncode\n```"]
    # What a command is written with, or begun with, and what only looks like it.
    SLASHED = ["/", "$", "/r", "/RE", "/o", "$odd", "/review", " /review  42 and\n43 ", "$review 42", "/compact", "/plan", "/clear now", "/btw",
               "/rename Mine", "/zzz", "/ review", "a /review", "/blocked", "/tools:lint", "/tools:lint x"]
    COMMANDS = [{"name": "review", "description": "Review a change", "hint": "[number]", "source": "project", "run": "agent"},
                {"name": "tools:lint", "description": "Lint", "kind": "skill", "source": "plugin:tools", "run": "agent", "hint": ""},
                {"name": "odd", "source": "elsewhere", "run": "later"}, {"name": "Résumé", "kind": "skill", "source": "synced", "run": "agent"},
                {"name": "blocked", "kind": "skill", "source": "repo", "run": "none", "why": "user_only", "hint": "[x]"},
                {"name": "compact", "description": "Compact", "kind": "builtin", "run": "daemon", "hint": "[what to keep]"},
                {"name": "btw", "kind": "builtin", "run": "daemon", "hint": "[question]"}, {"name": "copy", "run": "agent"},
                {"name": "model", "kind": "builtin", "run": "none", "why": "launched_only"}, {"name": "effort", "kind": "builtin", "run": "settings"},
                {"name": "plan", "kind": "builtin", "run": "settings"}, {"name": "clear", "kind": "builtin", "run": "new_session"},
                {"name": "review", "run": "daemon"}, {"name": ""}, "review", {"name": "user-one", "source": "user", "run": "agent"}]
    RULES = [{"type": "addRules", "behavior": "allow", "rules": [{"toolName": "Bash", "ruleContent": "npm test"}, {"toolName": "Read"}]},
             {"type": "addRules", "behavior": "deny", "rules": [{"toolName": "Bash"}]}, {"type": "addRules", "behavior": "ask", "rules": []},
             {"type": "addRules", "behavior": "later", "rules": [{"toolName": "Bash"}]}, {"type": "addRules", "behavior": "allow", "rules": [{"toolName": ""}]},
             {"type": "addRules", "behavior": "allow", "rules": [{"toolName": "Bash", "ruleContent": None}]},
             {"type": "addRules", "behavior": "allow", "rules": [{"toolName": "Bash", "ruleContent": "[REDACTED] x"}]},
             {"type": "replaceRules", "behavior": "allow", "rules": []},
             {"type": "replaceRules", "behavior": "ask", "rules": [{"toolName": "Bash"}, {"toolName": "Edit", "ruleContent": ""}]},
             {"type": "removeRules", "behavior": "deny", "rules": [{"toolName": "Bash"}]}, {"type": "addDirectories", "directories": ["/a", "/b/日本"]},
             {"type": "addDirectories", "directories": ["/a", 1]}, {"type": "removeDirectories", "directories": ["/a"]},
             {"type": "setMode", "mode": "acceptEdits"}, {"type": "setMode", "mode": "other"}, {"type": "later", "b": [1, None, True], "a": {"z": "é/\n", "y": 2}},
             "text", 7]
    REASONS = [None, {"code": "attachment_gone"}, {"code": "cancelled"}, {"code": "codex_open_in_app"}, {"code": "codex_archived"},
               {"code": "session_ended"}, {"code": "rc_turned_off", "reason": {"code": "turned_off_at_pc"}}, {"code": "later"}]

    # How the Mac refuses: with every code that has a text of its own, and what it may say besides.
    # Not with "app_too_old": Android's text names the device, not an iPhone.
    CODES = [None, "no_session", "rc_off", "unsynced", "stale", "old_epoch", "newer_turn", "old_turn", "stopped", "queue_full", "not_latest", "closed",
             "handed_back", "at_mac", "too_large", "bad_response", "not_paired", "not_allowed", "unsupported", "outdated", "bad_setting", "busy", "not_found",
             "bad_request", "limit", "not_launched", "bad_attachment", "unavailable", "changed", "later"]
    WHYS = ["unknown_session", "unknown_launch", "session_rc_off", "stale", "answer_at_pc", "mac_too_old", "open_at_mac", "unknown_command",
            "busy_releasing", "mac_working", "mac_changed", "mac_suspended", "take_over_too_late", "codex_open_in_app", "later"]

    def __init__(self, seed, asks=True):
        """`asks`: with what the app asks of the Mac, and the Mac's answers."""
        self.r = random.Random(seed)
        # Of its own, so that a seed makes the same steps with and without accents.
        self.accents = random.Random(f"accents {seed}") if asks else None
        self.steps = []
        self.seq = {}
        self.sent = {}
        self.commands = {}
        self.asked = {}
        self.asks = asks
        self.sends = 0
        # Some play New Session most of the time.
        self.forms = self.pick(0, 0.1, 0.8, 0.8) if asks else 0
        self.form = False
        # And some the Resume sheet.
        self.resumes = self.pick(0, 0, 0.1, 0.6) if asks else 0
        self.resume = False
        # And some the composer.
        self.composes = self.pick(0, 0, 0.2, 0.7) if asks and not self.resumes else 0
        self.composer = None

    # What gets accents in some, so that the same words come in both of their forms.
    ACCENTED = {"go on": "gó on", "run it": "rún it", "shop": "shöp", "notes": "ガイド", "review": "revïew", "why?": "whý?", "Why?": "Whý?",
                "**done**": "**döne**", "Fix": "Fïx", "Mine": "Mïne", "history": "histöry", "tools:": "töols:"}

    def accented(self, x):
        """`x` with accents, each text at random with them in the letters or as characters of their own. The steps' names stay."""
        if isinstance(x, dict):
            return {k: v if k == "do" else self.accented(v) for k, v in x.items()}
        if isinstance(x, list):
            return [self.accented(v) for v in x]
        if not isinstance(x, str):
            return x
        for plain, accented in self.ACCENTED.items():
            x = x.replace(plain, accented)
        return unicodedata.normalize(self.accents.choice(["NFC", "NFC", "NFD"]), x)

    def pick(self, *of):
        return self.r.choice(of)

    def maybe(self, chance=0.5):
        return self.r.random() < chance

    def mac(self, **message):
        self.steps.append({"mac": message})

    def do(self, what, **fields):
        self.steps.append({"do": what, **fields})

    def event(self, s, kind, **fields):
        n = self.seq[s] = self.seq.get(s, 0) + self.pick(1, 1, 1, 2)
        if self.maybe(0.02):
            n -= 3
        self.mac(t="event", s=s, seq=max(n, 1), at=T + n * 1000, kind=kind, **{k: v for k, v in fields.items() if v is not None})

    def summary(self, s):
        agent = s.split(":")[0]
        launch = {"id": f"l-{s[-1]}"}
        if agent == "claude":
            launch["held"] = self.pick("daemon", "daemon", "released", "releasing", "mac", "leftover")
        if self.maybe(0.2) or launch.get("held") == "mac":
            launch["mac"] = {"place": self.pick("terminal", "claude_app", "codex_app", "codex"), "state": self.pick("idle", "busy", "waiting"),
                             "since": T, "copy": self.maybe()}
        if self.maybe(0.05):
            launch["archived"] = True
        for of in (launch, launch.setdefault("settings", {})):
            for key, values in (("model", ("large", "claude-opus-5-5", "opus")), ("effort", ("low", "high")), ("mode", ("manual", "plan", "auto"))):
                if self.maybe(0.3):
                    of[key] = self.pick(*values)
        out = {"id": s, "agent": agent, "cwd": self.pick("/src/shop", "/src/shop/.claude/worktrees/odd-name", "/src/shop/.claude/worktrees/thin-name", "/Users/me/.codex/worktrees/k3/shop",
                                                         "/Users/me/shop"),
               "surface": self.pick("launched", "launched", "launched", "terminal"), "rc": self.maybe(0.95), "status": "active",
               "turn": self.pick("idle", "running", "running", "awaiting_approval", "stopping"), "queue": self.pick(0, 0, 1, 2), "launch": launch}
        for key, value, chance in (("title", self.pick("shop", "Fix the cart"), 0.3), ("label", "Mine", 0.1), ("aside", True, 0.05),
                                   ("turn_at_mac", True, 0.1), ("turn_gen", self.r.randint(1, 4), 0.5),
                                   ("background", [{"id": self.pick("b", "a1"), "kind": self.pick("shell", "schedule", "subagent"), "by": self.pick("mac", "device"), **self.pick({}, {"description": "Serve"}, {"agent_type": "Explore"})}], 0.1),
                                   ("subagents", [{"id": "a1", **self.pick({}, {"agent_type": "Explore"})}], 0.1)):
            if self.maybe(chance):
                out[key] = value
        return out

    def welcome(self):
        if self.asks:
            # The last channel is gone by then, with the answers still to come on it.
            self.do("disconnect")
        listed = [s for s, chance in (("claude:a", 0.9), ("codex:b", 0.9), ("claude:c", 0.3)) if self.maybe(chance)] or ["claude:a"]
        message = {"t": "welcome", "host": {"name": "Desk", "side_chat": True, "prompt_cancel": self.maybe()},
                   "sessions": [self.summary(s) for s in listed]}
        if self.maybe(0.15) and self.seq:
            gap = self.pick("trimmed", "reset")
            message["gaps"] = {listed[0]: gap}
            if gap == "reset":
                self.seq[listed[0]] = 0
        if self.maybe(0.4):
            message["launches"] = [self.launch()]
        self.mac(**message)

    def launch(self):
        n = self.pick("a", "b", "1", "2")
        state = self.pick("starting", "bound", "failed", "ended")
        out = {"launch": f"l-{n}", "agent": "claude", "path": self.pick("/src/shop", "/Users/me/shop"), "state": state}
        if state in ("bound", "ended"):
            out["session"] = self.pick("claude:a", "codex:b", "claude:c")
        if state == "failed":
            out["reason"] = "It couldn't start."
        return out

    def command(self, s):
        """An instruction sent from here, or from elsewhere."""
        mine = [a for a, its in self.sent.items() if its == s]
        return "{{" + self.r.choice(mine) + "}}" if mine and self.maybe(0.85) else self.pick("o1", "o2")

    def said(self):
        s = self.pick("claude:a", "claude:a", "codex:b")
        kind = self.r.choices(
            ["message.user", "message.assistant", "tool.started", "tool.finished", "turn.updated", "session.updated", "prompt.state",
             "approval.requested", "approval.resolved", "notice", "command.output", "side.updated", "session.connected",
             "session.disconnected", "launch.updated", "side.partial"],
            [6, 9, 14, 12, 8, 6, 16, 3, 3, 5, 2, 5, 1, 1, 3, 1])[0]
        tool = f"t{self.r.randint(1, 5)}"
        if kind == "message.user":
            device = self.maybe()
            self.event(s, kind, origin="device" if device else "pc", text=self.pick(*self.TEXTS), command_id=self.command(s) if device else None,
                       attachments=[{"id": "i1", "mime": "image/png", "bytes": 1}] if self.maybe(0.1) else None)
        elif kind == "message.assistant":
            self.event(s, kind, final=self.maybe(), markdown=self.pick(*self.TEXTS),
                       files=[{"path": "/src/shop/a.html", "mime": "text/html", "bytes": 1}] if self.maybe(0.1) else None)
        elif kind == "tool.started":
            name = self.pick("Bash", "Read", "Edit")
            self.event(s, kind, tool_use_id=None if self.maybe(0.05) else tool, name=name, summary=f"{name} /src/shop/{tool}", input={"x": tool},
                       diff="@@ -1 +1,2 @@\n-a\n+b\n+c\n" if name == "Edit" else None)
        elif kind == "tool.finished":
            self.event(s, kind, tool_use_id=None if self.maybe(0.05) else tool, ok=self.maybe(0.8), excerpt=self.pick(None, "out"),
                       lost=True if self.maybe(0.05) else None, image={"id": "i2", "mime": "image/png", "bytes": 1} if self.maybe(0.05) else None)
        elif kind == "turn.updated":
            self.event(s, kind, state=self.pick("running", "running", "idle", "idle", "awaiting_approval", "stopping"), gen=self.r.randint(1, 4))
        elif kind == "session.updated":
            new = s if self.maybe(0.95) else "claude:c"
            self.event(new, kind, **self.summary(new))
        elif kind == "prompt.state":
            state = self.pick("queued", "queued", "sent", "delivered", "delivered", "discarded", "rejected", "unknown")
            over = state in ("discarded", "rejected")
            detail = self.pick(*self.REASONS) if over else None
            told = state == "queued" and self.maybe(0.3)
            self.event(s, kind, command_id=self.command(s), state=state, position=self.r.randint(1, 3) if state == "queued" else None,
                       reason="a reason" if detail or over and self.maybe() else None, detail=detail,
                       text=self.pick(*self.TEXTS) if told else None, partial=True if told and self.maybe(0.3) else None,
                       images=self.pick(None, 1) if told else None)
        elif kind == "approval.requested":
            n = self.r.randint(1, 3)
            self.event(s, kind, n=n, tool="Bash", summary="Bash: ls", input={"command": "ls"}, options=["allow", "deny"], displayable=True, digest=f"d{n}",
                       session_rules=self.pick(None, {}, self.r.sample(self.RULES, self.r.randint(0, 3)), [self.r.choice(self.RULES)]),
                       session_rules_partial=True if self.maybe(0.1) else None)
        elif kind == "approval.resolved":
            self.event(s, kind, n=self.r.randint(1, 3), decision=self.pick("allow", "allow_session", "deny", "expired", "pc", "handed_back"))
        elif kind == "notice":
            code = self.pick("turn.stopped", "launch.settings_changed", "launch.settings_changed", "command.failed", "command.compacted", "other")
            mine = [c for c, (its, _) in self.commands.items() if its == s]
            self.event(s, kind, level=self.pick("info", "warn"), code=code, text=self.pick("Said", "Said again"),
                       command_id="{{" + self.r.choice(mine) + "}}" if mine and self.maybe() else None,
                       detail=self.pick(None, {"code": "command_failed", "name": "compact"}, {"code": "claude_not_resumed", "hint": "claude"}))
        elif kind == "command.output":
            mine = [(c, name) for c, (its, name) in self.commands.items() if its == s]
            command, name = self.r.choice(mine) if mine else (None, "context")
            self.event(s, kind, command_id="{{" + command + "}}" if command and self.maybe(0.8) else None, name=name, args=self.pick(None, "why?"), text="out")
        elif kind in ("side.updated", "side.partial"):
            mine = [a for a, its in self.asked.items() if its == s]
            asked, side = self.pick(("x1", "s1"), ("x2", "s2"))
            if mine and self.maybe(0.7):
                one = self.r.choice(mine)
                asked, side = "{{" + one + "}}", "{{" + one + ".side}}"
            if kind == "side.partial":
                self.mac(t=kind, s=s, side=side, command_id=asked, text="So far")
            else:
                self.event(s, kind, side=side, command_id=asked, state=self.pick("asking", "asking", "answered", "answered", "failed", "cancelled", "cleared"),
                           question="Why?", answer="Because.", reason="It failed")
        elif kind == "launch.updated":
            n = self.seq[""] = self.seq.get("", 0) + 1
            self.mac(t="event", s="", seq=n, at=T + n, kind=kind, **self.launch())
        else:
            self.event(s, kind, by=self.pick("pc", "device"), reason="ended")

    def done(self, here):
        s = self.r.choice(here)
        mine = [a for a, its in self.sent.items() if its == s]
        if self.maybe(0.08):
            # Rows have the ids of their events.
            last = self.seq.get(s, 0)
            near = [str(n) for n in range(max(1, last - 25), last + 1)]
            self.do("opens", s=s, ids=[self.pick("", "", "run-", "run-", "fold-") + n for n in self.r.sample(near, min(len(near), self.r.randint(0, 8)))])
        what = self.r.choices(["write", "send", "answer", "cancel", "again", "command", "command_end", "side", "side_end", "title", "launch", "commands"],
                              [7, 10, 8, 5, 4, 3, 3, 4, 3, 1, 1, 2])[0]
        if what == "write":
            self.do("write", s=s, text=self.pick(*self.TEXTS, *self.SLASHED))
        elif what == "send":
            text = self.pick("go on", "run it", "one\ntwo", "look")
            name = f"c{len(self.sent) + 1}"
            self.sent[name] = s
            fields = {"attachments": ["i1"]} if self.maybe(0.15) else {}
            if self.maybe(0.7):
                self.do("write", s=s, text=text)
            self.do("send", s=s, text=text, **{"as": name}, **fields)
        elif what == "answer" and mine:
            how = self.pick("answered", "answered", "refused", "lost")
            self.do(how, **{"as": self.r.choice(mine[-3:])}, **({"draft": self.pick("go on", "run it")} if how == "lost" else {}))
        elif what == "cancel" and mine:
            self.do(self.pick("cancel", "cancel", "cancel_answered"), s=s, id="{{" + self.r.choice(mine[-3:]) + "}}")
        elif what == "again" and mine:
            self.do("send_again", s=s, id="{{" + self.r.choice(mine) + "}}")
        elif what == "command":
            name, command = f"k{len(self.commands) + 1}", self.pick("compact", "context", "btw")
            self.commands[name] = (s, command)
            args = self.pick("", "why?")
            self.do("write", s=s, text=f"/{command} {args}".strip())
            self.do("command", s=s, name=command, args=args, **{"as": name})
            self.do("command_runs", s=s, name=command, id="{{" + name + "}}")
        elif what == "command_end":
            of = [c for c, (its, _) in self.commands.items() if its == s]
            if of:
                self.do(self.pick("command_taken", "command_failed"), s=s, id="{{" + self.r.choice(of) + "}}", on=self.maybe())
        elif what == "side":
            name = f"asked{len(self.asked) + 1}"
            self.asked[name] = s
            self.do("side_ask", s=s, text="Why?", **{"as": name})
        elif what == "side_end":
            of = [a for a, its in self.asked.items() if its == s]
            how = self.pick("side_shown", "side_unread", "side_clear", "side_add") if not of or self.maybe() else self.pick("side_failed", "side_remove", "side_cleared", "side_not_cleared")
            one = self.r.choice(of) if of else ""
            fields = {"side_shown": {"on": self.maybe()}, "side_add": {"text": "And?"}, "side_failed": {"id": "{{" + one + "}}", "why": "offline"},
                      "side_remove": {"id": "{{" + one + "}}"}, "side_cleared": {"side": "{{" + one + ".side}}"},
                      "side_not_cleared": {"side": "{{" + one + ".side}}"}}.get(how, {})
            self.do(how, s=s, **fields)
        elif what == "commands":
            offered = [c for c in self.COMMANDS if self.maybe(0.7)]
            self.r.shuffle(offered)
            self.do("commands", s=s, **({"on": True} if self.maybe(0.1) else {"data": {"commands": offered}}))
        elif what == "title":
            self.do("conversation_title", s=s, text="From the history")
        elif what == "launch":
            self.do("launch_taken", launch=self.pick("l-1", "l-2"), agent="claude", path="/src/shop", on=self.maybe())

    def ask(self):
        """Something is asked of the Mac: about as many commands go out as this counts."""
        s = self.pick("claude:a", "claude:a", "codex:b")
        self.sends += 1
        how = {"s": s, "as": f"r{self.sends}"}
        task = {"id": self.pick("b", "b1", "a1", "m1"), **how}
        what = self.r.choices(["tasks", "task_output", "task_log", "tasks_stop", "task_cancel", "tell", "load_commands", "load_models", "side_send",
                               "side_stop", "side_end", "launch", "disconnect"], [6, 2, 6, 3, 2, 8, 2, 2, 3, 2, 2, 3, 0.5])[0]
        if what in ("task_output", "task_cancel"):
            self.do(what, **task)
        elif what == "task_log":
            self.do(what, **task, **self.pick({}, {}, {"part": "earlier"}, {"part": "latest"}))
        elif what == "tasks_stop":
            self.do(what, **how, **({"ids": [task["id"]]} if self.maybe() else {}))
        elif what == "tell":
            op, fields = self.pick(
                ("turn.stop", {}), ("approval.decide", {"decision": self.pick("allow", "allow_session", "deny"), "reason": self.pick("No", "")}),
                ("prompt.send", {"text": self.pick(*self.TEXTS)}), ("session.end", {}), ("session.rename", {"text": self.pick(*self.TEXTS)}),
                ("launch.settings", {"mode": "plan", "keep": ["model"]}), ("session.take_over", {"hold": "h", "cancel": self.maybe()}))
            self.do(what, op=op, **how, **fields, **self.pick({}, {"for": self.pick("candidates", "start", "resume", "settings", "end")}))
        elif what == "load_models":
            self.do(what, agent=self.pick("claude", "codex"), **{"as": how["as"]})
        elif what == "side_send":
            self.do(what, s=s, text="Why?")
        elif what == "launch":
            fields = self.pick({"worktree": True}, {"text": "go"}, {"resume": "c1"}, {"resume": "c1", "copy": True}, {"resume": "c1", "read": True, "draft": "later"})
            self.do(what, agent=self.pick("claude", "codex"), path="/src/shop", **{"as": how["as"]}, **fields)
        elif what == "disconnect":
            self.do(what)
            if self.maybe():
                self.welcome()
        else:
            self.do(what, **how)

    def composing(self):
        """Something in the composer of the session on screen, which is opened first."""
        if not self.composer or self.maybe(0.05):
            self.composer = self.pick("claude:a", "claude:a", "codex:b")
            self.do("compose_open", s=self.composer)
            return
        s = self.composer
        mine = [a for a, its in self.sent.items() if its == s]
        what = self.r.choices(["write", "send", "again", "image", "listen", "said", "commands", "seen", "close"], [6, 12, 2, 2, 2, 3, 1, 3, 0.5])[0]
        if what == "write":
            self.do("write", s=s, text=self.pick("go on", "go on", "run it", *self.TEXTS, *self.SLASHED))
        elif what == "send":
            if self.maybe(0.6):
                self.do("write", s=s, text=self.pick("go on", "go on", "run it", *self.SLASHED))
            self.asks_for("compose_send")
        elif what == "again":
            self.asks_for("compose_again", id=self.r.choice([self.command(s), "{{q%d.command}}" % self.r.randint(1, self.sends + 1)]))
        elif what == "image":
            self.do("compose_image", ids=self.pick(["i1"], ["i1", "i2"]))
        elif what == "listen":
            if self.maybe():
                self.do("write", s=s, text="")
            self.do("compose_listen")
        elif what == "said":
            self.asks_for("compose_said", text=self.pick("go on", "/copy", "/review 42", "run it"), send=self.maybe(0.7), front=self.maybe(0.8))
        elif what == "commands":
            self.do("commands", s=s, data={"commands": self.COMMANDS})
        elif what == "seen":
            # The Mac says what became of one of the last ones sent.
            self.event(s, "prompt.state", command_id="{{q%d.command}}" % self.r.randint(max(1, self.sends - 3), self.sends + 1),
                       state=self.pick("queued", "delivered", "discarded", "rejected", "unconfirmed"), reason="a reason", detail=self.pick(*self.REASONS))
        else:
            self.composer = None
            self.do("compose_close")

    def new_session(self):
        """Something in New Session, which is opened first."""
        if not self.form:
            self.closes()
            self.form = True
            self.asks_for("form_open")
            if self.maybe(0.7):
                self.new_session_models()
            return
        what = self.r.choices(["agent", "search", "more", "reload", "pick", "worktree", "write", "settings", "history", "conversation", "change",
                               "as_it_was", "launch", "take_over", "settled", "read", "connected", "image", "close", "load_models"],
                              [2, 1, 1, 1, 9, 2, 5, 3, 5, 5, 2, 1, 9, 4, 3, 6, 1, 2, 2, 3])[0]
        fields = {}
        if what == "load_models":
            self.new_session_models()
            return
        if what == "agent":
            fields = {"agent": self.pick("claude", "claude", "codex")}
        elif what == "search":
            fields = {"text": self.pick("", "", "sh", "shop")}
        elif what == "pick":
            fields = {"path": self.pick("/src/shop", "/src/shop", "/src/notes")}
        elif what in ("worktree", "history"):
            fields = {"on": self.maybe(0.6 if what == "worktree" else 0.2)}
        elif what == "write":
            fields = {"text": self.pick(*self.TEXTS)}
        elif what == "settings":
            fields = self.pick({"model": self.pick("large", "small", "past", "mine", "-wrong")}, {"effort": self.pick("low", "high")}, {"mode": self.pick("manual", "plan")})
        elif what == "conversation":
            fields = {"id": self.pick("c1", "c1", "c2", "c3", "c4", "none")}
        elif what == "take_over":
            fields = {"interrupt": self.maybe()}
        elif what == "image":
            fields = {"ids": self.pick(["i1"], ["i1", "i2"])}
        if what == "close":
            self.form = False
        if what in ("agent", "search", "more", "reload", "history", "launch", "take_over"):
            self.asks_for("form_" + what, **fields)
        else:
            self.do("form_" + what, **fields)
        if what == "pick" and self.maybe(0.7):
            self.asks_for("form_history", on=False)
            if self.maybe(0.6):
                self.do("form_conversation", id=self.pick("c1", "c2", "c3", "c4"))
                if self.maybe(0.7):
                    # One that goes on is asked for in two commands.
                    self.asks_for("form_launch")
                    self.asks_for("form_take_over", interrupt=self.maybe())

    def closes(self):
        """The sheet that is open: there is one at a time."""
        if self.form:
            self.do("form_close")
        if self.resume:
            self.do("resume_close")
        self.form = self.resume = False

    def resuming(self):
        """Something in the Resume sheet, which is opened first."""
        if not self.resume or self.maybe(0.05):
            self.closes()
            self.resume = True
            self.do("resume_open", s=self.pick("claude:a", "claude:a", "codex:b"))
            if self.maybe(0.7):
                self.asks_for("resume_look")
            return
        what = self.r.choices(["settings", "look", "start", "take_over", "not_taken", "read", "close", "load_models", "ended"], [3, 5, 9, 4, 1, 6, 1, 1, 3])[0]
        if what == "load_models":
            self.new_session_models()
        elif what == "ended":
            s = self.pick("claude:a", "codex:b")
            self.event(s, "session.updated", **self.summary(s) | {"status": self.pick("closed", "closed", "active"), "turn": "idle"})
        elif what == "settings":
            self.do("resume_settings", **self.pick({"model": self.pick("large", "mine", "-wrong")}, {"effort": self.pick("low", "high")}, {"mode": self.pick("manual", "plan")}))
        elif what == "take_over":
            self.asks_for("resume_take_over", interrupt=self.maybe())
        elif what in ("look", "start"):
            self.asks_for("resume_" + what)
        else:
            self.resume = self.resume and what != "close"
            self.do("resume_" + what)

    def new_session_models(self):
        self.asks_for("load_models", agent=self.pick("claude", "claude", "codex"), **{"as": f"r{self.sends + 1}"})

    def asks_for(self, what, **fields):
        """...of the Mac, which mostly answers next."""
        self.sends += 1
        self.do(what, **fields)
        if self.maybe(0.7):
            self.answer()

    def mac_has(self):
        """What has a past conversation at the Mac."""
        return self.pick({}, {}, {"running": True}, {"at_mac": True}, *({"at_mac": True, "running": self.maybe(0.3), "mac": mac} for mac in (
            {"place": "terminal", "state": self.pick("idle", "busy", "waiting"), "take_over": True, "hold": "h", "remote": self.maybe()},
            {"place": self.pick("codex_app", "codex"), "state": self.pick("idle", "busy"), "copy": self.maybe(), "read": True, "app": "Codex"},
            {"place": "claude_app", "state": "busy"})))

    def answer(self):
        """To one of the last commands, or to none. It has all that any of them is answered with."""
        q = "{{unanswered}}" if self.maybe(0.8) else "{{q%d}}" % self.r.randint(max(1, self.sends - 3), self.sends + 3)
        if self.maybe(0.25):
            # Half of them those that New Session and the Resume sheet tell apart.
            code = self.pick(self.pick("unsupported", "not_found", "unavailable", "busy", "limit", "bad_request", "bad_attachment"), self.pick(*self.CODES))
            detail = self.pick({"code": self.pick(*self.WHYS)}, {"code": "launches_full", "running": 8}, {"code": "queue_full", "waiting": 5})
            self.mac(t="result", id=q, ok=False, code=code, **self.pick({}, {"message": "Said the Mac."}, {"message": "Said the Mac.", "detail": detail},
                                                                         {"message": "", **self.pick({}, {"detail": detail})}))
            return
        items = [self.pick({"id": f"i{n}", "at": T + n, "kind": "text", "text": f"Said {n}"}, {"id": f"i{n}", "at": T + n, "kind": "prompt", "text": "Do it"},
                           {"id": f"i{n}", "at": T + n, "kind": "tool", "name": "Grep", "summary": "Grep: x", "input": {"n": 1.5}, "ok": True},
                           {"id": f"i{n}", "at": T + n, "kind": "tool", "name": "Grep", "summary": "Grep: x", "open": True},
                           {"id": f"i{n}", "at": T + n, "kind": "tool", "name": "Edit", "summary": "Edit: a", **self.pick({}, {"ok": False, "excerpt": "No."})}, {"id": f"i{n}", "kind": "later"})
                 for n in range(self.r.randint(1, 5), self.r.randint(4, 9))]
        tasks = [{"id": i, "kind": k, "title": self.pick("", "Look"), "started_at": T, "ended_at": T + 5000, "can_stop": self.maybe(0.8),
                  **self.pick(*({"state": s} for s in ("running", "running", "running", "done", "failed", "stopped", "later")), {}),
                  **self.pick({}, {}, {"by": "mac"}, {"by": "unsure"}), **self.pick({}, {"exit": 2}), **self.pick({}, {"agent_type": "Explore"}),
                  **self.pick({}, {"calls": self.pick(0, 7), **self.pick({}, {"tool": "Grep"})})}
                 for i, k in (("b1", "shell"), ("a1", "subagent"), ("o1", "later")) if self.maybe(0.8)]
        tasks += [{"id": i, "kind": "schedule", "state": self.pick("scheduled", "scheduled", "scheduled", "ended"), "title": "Later", "next_at": T,
                   "recurring": self.maybe(), **self.pick({}, *({"cancel": c} for c in ("together", "together", "together", "ask", "later")))}
                  for i in ("m1", "m2", "m3") if self.maybe()]
        data = {"tasks": tasks, "items": items, "state": self.pick("running", "done"), "earlier": self.maybe(), "gap": self.maybe(0.2), "text": "out",
                "launch": "l-" + self.pick("a", "b", "1"), "resume": self.maybe(0.8), "copy": self.maybe(),
                "models": [{"model": "large", "name": "Large", "efforts": ["low"], "default_effort": "low", "default": self.maybe(), "older": self.maybe(0.2)}], "permission_modes": ["manual", "plan"],
                "commands": [{"name": "review", "run": "agent"}, {"name": "compact", "kind": "builtin", "run": "daemon"}]}
        data |= {"candidates": [{"name": n, "path": "/src/" + n, "git": self.maybe(), "last_used": T} for n in ("shop", "notes", "more") if self.maybe(0.8)],
                 "conversations": [{"id": c, "title": self.pick(None, " Fix it ", "Other"), "updated_at": T, **self.mac_has()} for c in ("c1", "c2", "c3", "c4", "a", "b") if self.maybe(0.8)],
                 "defaults": self.pick({}, {"model": "large", "effort": "low", "mode": "manual"}), **({"cursor": self.pick("n1", "n2")} if self.maybe(0.3) else {})}
        self.mac(t="result", id=q, ok=True, **self.pick({}, {}, {"message": "Done, said the Mac."}), **({"data": data} if self.maybe(0.95) else {}))

    def scenario(self, length):
        # Both sessions are there from the start: a step needs the one it is of.
        self.mac(t="welcome", host={"name": "Desk", "side_chat": True, "prompt_cancel": True}, sessions=[self.summary("claude:a"), self.summary("codex:b")])
        while len(self.steps) < length:
            if self.maybe(0.03):
                self.welcome()
            elif self.maybe(0.08):
                self.mac(t="caught_up")
            elif self.maybe(self.forms):
                # It is answered more often than not.
                (self.new_session if self.maybe(0.65) else self.answer)()
            elif self.maybe(self.resumes):
                (self.resuming if self.maybe(0.65) else self.answer)()
            elif self.maybe(self.composes):
                (self.composing if self.maybe(0.7) else self.answer)()
            elif self.asks and self.maybe(0.3):
                (self.answer if self.maybe(0.6) else self.ask)()
            elif self.maybe(0.7):
                self.said()
            else:
                self.done(["claude:a", "codex:b"])
        if self.accents and self.accents.random() < 0.5:
            self.steps = self.accented(self.steps)
        return {"steps": self.steps}


# This Mac's log


def from_log(directory):
    """Each session's events as they were stored: once live, once with the first half replayed."""
    db = sqlite3.connect(f"file:{LOG}?mode=ro", uri=True)
    sessions = {}
    # Not the last hour's: the apps read the clock one after the other, and say "now" of what just was.
    old = "SELECT session_id, seq, created_at, body_json FROM events WHERE created_at < ? ORDER BY session_id, seq"
    now = time.time() * 1000
    for s, seq, at, text in db.execute(old, [now - 3600_000]):
        body = json.loads(text)
        # A notice is shown for a day: not one that gets a day old between the two apps.
        if not s and abs(now - body.get("at", at) - 24 * 3600_000) < 3600_000:
            continue
        # The stored text itself goes in, for its numbers and for keys given twice.
        head = {k: v for k, v in {"t": "event", "s": s, "seq": seq, "at": at}.items() if k not in body}
        text = json.dumps(head, ensure_ascii=False)[:-1] + ", " + text.lstrip()[1:]
        sessions.setdefault(s, []).append((body, {"mac": text}))
    db.close()
    host = sessions.pop("", [])
    caught_up = {"mac": {"t": "caught_up"}}
    about = {"name": "Mac", "side_chat": True, "prompt_cancel": True}

    def write(name, steps):
        # Read every so often: a long conversation has thousands of rows.
        (directory / f"{name}.json").write_text(json.dumps({"every": max(1, len(steps) // 150), "steps": steps}))

    for n, (s, events) in enumerate(sessions.items()):
        first = next((body for body, _ in events if body["kind"] == "session.updated"), None)
        if first is None:
            continue
        summary = {k: v for k, v in first.items() if k not in ("s", "seq", "at", "kind")} | {"turn": "idle", "rc": True, "status": "active"}
        welcome = {"mac": {"t": "welcome", "host": about, "sessions": [summary]}}
        launch = (first.get("launch") or {}).get("id")
        launches = [step for body, step in host if launch is not None and body.get("launch") == launch]
        events = [step for _, step in events]
        half = len(events) // 2
        write(f"log-live-{n:03}", [welcome, caught_up, *launches, *events])
        write(f"log-replayed-{n:03}", [welcome, *launches, *events[:half], caught_up, *events[half:]])
    write("log-host", [{"mac": {"t": "welcome", "host": about, "sessions": []}}, caught_up, *(step for _, step in host)])
    return len(sessions), len(host) + sum(map(len, sessions.values()))


# Commands


def record(args):
    with tempfile.TemporaryDirectory() as temp:
        out = Path(temp)
        play_ios(SCENARIOS, out, args.simulator)
        for file in scenarios(SCENARIOS):
            steps = [json.dumps(step, ensure_ascii=False, sort_keys=True) for step in came(out, file.name)]
            expected = "[\n" + ",\n".join(steps) + "\n]\n"
            to = file.with_name(file.stem + ".expected.json")
            if not to.exists() or to.read_text() != expected:
                to.write_text(expected)
                print(f"wrote {to.relative_to(ROOT)}")


def compare(args):
    with tempfile.TemporaryDirectory(prefix="denrei-scenarios-") as temp:
        two = players(args)
        source, *outs = (Path(temp) / name for name in ("source", *two))
        for directory in (source, *outs):
            directory.mkdir()
        seed = args.seed if args.seed is not None else random.randrange(1_000_000)
        for n in range(args.random):
            (source / f"random-{seed + n}.json").write_text(json.dumps(Random(seed + n).scenario(args.length), ensure_ascii=False))
        print(f"{args.random} random scenarios of {args.length} steps, --seed {seed}")
        if args.log:
            print("{} sessions with {} events from this Mac's log".format(*from_log(source)))
        # Two iPhone apps play one after the other: they take the same simulator.
        with ThreadPoolExecutor(1 if args.against else 2) as pool:
            for done in [pool.submit(play, source, out, args.log) for play, out in zip(two.values(), outs)]:
                done.result()
        wrong = []
        for file in scenarios(source):
            found = differences(*(came(out, file.name) for out in outs))
            if found:
                wrong.append(file)
                private = file.name.startswith("log-")
                if len(wrong) <= args.show:
                    report(file.stem, found, private, json.loads(file.read_text()).get("every", 1), list(two))
        if not wrong:
            print("Both show the same.")
            return
        random_ones = [f for f in wrong if not f.name.startswith("log-")]
        if random_ones:
            kept = Path(tempfile.mkdtemp(prefix="denrei-scenarios-that-differ-"))
            for file in random_ones:
                shutil.copy(file, kept)
            print(f"The random ones that differ are in {kept}")
        sys.exit(f"{len(wrong)} of {len(scenarios(source))} differ.")


def speed(args):
    """How long both apps take for one long conversation: what they make of it, not to draw it."""
    with tempfile.TemporaryDirectory(prefix="denrei-scenarios-") as temp:
        two = players(args, fast=True)
        source, *outs = (Path(temp) / name for name in ("source", *two))
        for directory in (source, *outs):
            directory.mkdir()
        # The same one several times: the first is slower, and the fastest says most.
        for length in args.lengths:
            text = json.dumps({"every": length, "steps": Random(1, asks=False).scenario(length)["steps"][:length]})
            for n in range(args.times):
                (source / f"long-{length}-{n}.json").write_text(text)
        # One after the other, so that neither slows the other down.
        for play, out in zip(two.values(), outs):
            play(source, out)
        for length in args.lengths:
            for out in outs:
                took = min(float((out / f"long-{length}-{n}.ms").read_text()) for n in range(args.times))
                print(f"{length:>6} steps  {out.name:<8}{took:>8.0f} ms{took * 1000 / length:>8.0f} µs a step")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--simulator", default="iPhone 17 Pro")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("record")
    c = commands.add_parser("compare")
    c.add_argument("--random", type=int, default=200, help="how many random scenarios")
    c.add_argument("--length", type=int, default=120, help="their steps")
    c.add_argument("--seed", type=int)
    c.add_argument("--log", action="store_true", help="also this Mac's own events, which stay private")
    c.add_argument("--show", type=int, default=5, help="how many that differ are described")
    s = commands.add_parser("speed")
    s.add_argument("--lengths", type=int, nargs="+", default=[1000, 4000, 16000])
    s.add_argument("--times", type=int, default=3)
    for command in (c, s):
        command.add_argument("--against", type=Path, metavar="CHECKOUT", help="compare with the iPhone's app of this checkout, not with Android's")
    args = parser.parse_args()
    {"record": record, "compare": compare, "speed": speed}[args.command](args)


if __name__ == "__main__":
    main()
