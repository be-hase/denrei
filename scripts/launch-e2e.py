#!/usr/bin/env python3
"""End-to-end check of launching sessions from a device, with fake agents.

Runs a daemon whose `claude` and `codex` commands are fakes written by this script. The fakes
record how the daemon runs them and play the agents through `denrei hook`, as the plugins do:
`claude --bg` prints a short id and runs a background session whose first prompt is the one
it was given (`--resume <id>`: that session again); `claude stop` ends it; `codex exec` runs
one turn and exits; `codex exec resume --remote` runs one turn of a thread and exits; `codex
queue` runs a turn of the thread with the message; `claude agents --json --all` lists the
Claude sessions, `working` while a turn runs and `blocked` once it is over, and each session
writes a transcript that shows how its last turn ended. A device client (`denrei dev-client`) lists
the candidates from a temporary Claude and Codex history, starts a launch in each agent (the
Claude one with a model, effort and permission mode), sees it bound, checks the fake got its
first instruction, changes the settings while it is idle (Claude restarts and binds back;
Codex takes them with its next wake, with an effort level only its model catalog has, which
the fake prints for `codex debug models`) and checks an instruction sent meanwhile arrives.
It lists each session's slash commands (Claude's from the fake's answer to the SDK's
`initialize` on `claude -p`, Codex's skills from `skills/list` on `codex app-server`), sends a
custom command and a skill for the model to run, gets `/context`, `/usage` and `/btw` as command
output (`claude -p`), and Codex's `/diff` and `/review` (on `codex app-server --disable hooks`),
compacts the Codex thread over `codex app-server proxy` (a WebSocket) and sends it an
instruction afterwards, and compacts the Claude session (`claude agents` shows it parked in its `Stop`
hook, then `claude stop`, `claude -p --resume … "/compact …"`, which goes on once the test has
queued an instruction, and `claude --bg --resume`), which binds back with that instruction; Claude
Code's models come from its answer to `initialize`. Then it ends both. Then it launches another Claude session, restarts the daemon while its `Stop` hook
waits, and sends instructions to the session, which is unsynced: each is refused, and wakes it
only when it is idle. While `claude agents` shows a turn running, or the transcript ends with
a tool call and no result, nothing is stopped; once idle, it is stopped and resumed, the stopped
process's `SessionEnd` doesn't close it, it binds back, and the next instruction arrives. Last,
Claude Code retires the session while its `Stop` hook waits (the hook is killed, `claude stop`
can't confirm the stop, and the service's roster names a supervisor that is gone): the next
instruction is queued and wakes it, and is delivered. Retired again and ended, the session gets
no `SessionEnd`, and the daemon closes it itself. Each closed session is then listed among its
directory's past conversations (Codex's from `thread/list` on `codex app-server --disable hooks`,
Claude's from its transcript, with its title) and resumed: Codex through `thread/read` on the
local app-server (a thread whose rollout was written to in the last 2 minutes is refused first)
and `codex exec resume --remote`, Claude Code with `claude --bg --resume <id>`
and no flags, as a background session that keeps its options. Each binds back as the same
session and gets its first instruction.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    python3 scripts/launch-e2e.py daemon/target/debug/denrei

No real agent runs. Everything lives in a temporary directory; nothing touches your own denrei,
Claude or Codex setup.
"""

import argparse
import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, pair_dev_client, read_until, spawn

DENREI = None  # the denrei binary, set by the command line
ROLLOUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "daemon", "crates",
                       "denrei-daemon", "fixtures", "codex", "rollout.jsonl")

# The fake agents. One script: the mode comes from its name and arguments. It records each
# run, and the hook outputs it gets, as JSON lines in LOG.
FAKE = r'''#!PYTHON
import json, os, shutil, signal, subprocess, sys, time, uuid

DENREI, LOG, STATE, ROLLOUT = DENREI_, LOG_, STATE_, ROLLOUT_
AGENT = "codex" if os.path.basename(sys.argv[0]) == "codex" else "claude"

def record(**kw):
    with open(LOG, "a") as f:
        f.write(json.dumps(dict(agent=AGENT, **kw)) + "\n")

HOOKS, RETIRED = [], []  # the hook process running; whether Claude Code retired the session

def hook(event, data):
    p = subprocess.Popen([DENREI, "hook", "--agent", AGENT, event], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    HOOKS[:] = [p]
    stdout, _ = p.communicate(json.dumps(data))
    HOOKS[:] = []
    out = json.loads(stdout) if stdout.strip() else None
    record(hook=event, sid=data.get("session_id"), out=out)
    return out

def agent_state(sid, state):
    """What `claude agents` shows of a background session; a file `<sid>.override` wins."""
    with open(os.path.join(STATE, sid + ".agent"), "w") as f:
        json.dump({"id": sid[:8], "kind": "background", "sessionId": sid, "state": state}, f)

def transcript(base, *lines):
    with open(base["transcript_path"], "a") as f:
        for line in lines:
            f.write(json.dumps(line) + "\n")

def said_line(text):
    return {"type": "assistant", "message": {"role": "assistant", "stop_reason": "end_turn",
                                             "content": [{"type": "text", "text": text}]}}

def detach(args):
    subprocess.Popen([sys.executable, sys.argv[0]] + args, stdin=subprocess.DEVNULL,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)

def blocked(out):
    return bool(out) and out.get("decision") == "block"

def claude_session(sid, prompt, cwd, mode, resumed):
    pid_file = os.path.join(STATE, sid[:8])
    with open(pid_file, "w") as f:
        f.write(str(os.getpid()))
    def ended(*_):
        hook("SessionEnd", {"session_id": sid, "cwd": cwd, "reason": "other"})
        agent_state(sid, "stopped")
        os.remove(pid_file)
        sys.exit(0)
    signal.signal(signal.SIGTERM, ended)
    # SIGUSR1: Claude Code retires the idle session (as it does after an hour): the hook that
    # waits is killed, the process ends with no SessionEnd, `claude agents` still says
    # blocked, and `claude stop` can't confirm the stop.
    def retire(*_):
        RETIRED.append(True)
        for p in HOOKS:
            p.kill()
    signal.signal(signal.SIGUSR1, retire)
    def retired():
        open(os.path.join(STATE, sid[:8] + ".retired"), "w").close()
        os.remove(pid_file)
        record(retired=sid)
        sys.exit(0)
    base = {"session_id": sid, "cwd": cwd, "permission_mode": mode,
            "transcript_path": os.path.join(STATE, sid + ".jsonl")}
    agent_state(sid, "working")
    if resumed == "1":
        time.sleep(1)  # time for the device to queue an instruction while it restarts
    transcript(base, {"type": "user", "message": {"role": "user", "content": prompt}})
    if blocked(hook("UserPromptSubmit", dict(base, prompt=prompt))):
        return
    said = "ready"
    while True:
        # The turn's last message comes before its Stop hooks run.
        transcript(base, said_line(said))
        out = hook("Stop", dict(base, stop_hook_active=said != "ready", last_assistant_message=said))
        if not blocked(out):
            # The turn is over: Claude Code records it, and `claude agents` shows the
            # session blocked (its last turn asked the user something) until `claude stop`.
            transcript(base, {"type": "system", "subtype": "stop_hook_summary"},
                       {"type": "system", "subtype": "turn_duration", "durationMs": 1000})
            agent_state(sid, "blocked")
            while not RETIRED:
                signal.pause()
            retired()
        record(delivered=out["reason"], sid=sid)
        transcript(base, {"type": "user", "message": {"role": "user", "content": out["reason"]}})
        said = "done"

def codex_turn(thread, turn, prompt, cwd, rollout):
    base = {"session_id": thread, "turn_id": turn, "transcript_path": rollout, "cwd": cwd,
            "model": "gpt-test", "permission_mode": "default"}
    if blocked(hook("UserPromptSubmit", dict(base, hook_event_name="UserPromptSubmit", prompt=prompt))):
        return
    said, active = "ready", False
    while True:
        out = hook("Stop", dict(base, hook_event_name="Stop", stop_hook_active=active,
                                last_assistant_message=said))
        if not blocked(out):
            return
        record(delivered=out["reason"])
        said, active = "done", True

a = sys.argv[1:]
if a[:1] == ["--session"]:
    claude_session(*a[1:])
elif a[:1] == ["--turn"]:
    codex_turn(*a[1:])
elif AGENT == "claude" and a[:1] == ["--bg"]:
    record(argv=a, cwd=os.getcwd())
    resumed = "--resume" in a
    sid = a[a.index("--resume") + 1] if resumed else str(uuid.uuid4())
    if os.path.exists(os.path.join(STATE, sid[:8] + ".retired")):
        os.remove(os.path.join(STATE, sid[:8] + ".retired"))
    mode = a[a.index("--permission-mode") + 1] if "--permission-mode" in a else "default"
    print(f"backgrounded · {sid[:8]}")
    sys.stdout.flush()
    detach(["--session", sid, a[-1], os.getcwd(), mode, "1" if resumed else "0"])
elif AGENT == "claude" and a == ["agents", "--json", "--all"]:
    record(argv=a, cwd=os.getcwd())
    listed = []
    for name in sorted(os.listdir(STATE)):
        if name.endswith(".agent"):
            entry = json.load(open(os.path.join(STATE, name)))
            override = os.path.join(STATE, entry["sessionId"] + ".override")
            if os.path.exists(override):
                entry["state"] = open(override).read().strip()
            listed.append(entry)
    print(json.dumps(listed))
elif AGENT == "claude" and a[:1] == ["stop"]:
    record(argv=a)
    if os.path.exists(os.path.join(STATE, a[1] + ".retired")):
        print(f"couldn't confirm {a[1]} was stopped — the background service may be restarting. "
              "Try again in a moment.", file=sys.stderr)
        sys.exit(1)
    try:
        pid = int(open(os.path.join(STATE, a[1])).read())
    except (OSError, ValueError):
        print(f"no session {a[1]}", file=sys.stderr)
        sys.exit(1)
    os.kill(pid, signal.SIGTERM)
    for _ in range(100):  # until it has ended, as `claude stop` returns
        try:
            os.kill(pid, 0)
        except OSError:
            break
        time.sleep(0.1)
elif AGENT == "codex" and a[:4] == ["exec", "resume", "--remote", "unix://"]:
    # One turn of the app-server's thread; the thread's session doesn't end with it.
    record(argv=a, cwd=os.getcwd())
    thread = a[-2]
    t = json.load(open(os.path.join(STATE, thread)))
    codex_turn(thread, str(uuid.uuid4()), a[-1], t["cwd"], t["rollout"])
elif AGENT == "codex" and a[:1] == ["exec"]:
    record(argv=a, cwd=os.getcwd())
    cwd = a[a.index("-C") + 1]
    thread = str(uuid.uuid4())
    rollout = os.path.join(STATE, f"rollout-{thread}.jsonl")
    shutil.copy(ROLLOUT, rollout)
    with open(os.path.join(STATE, thread), "w") as f:
        json.dump({"cwd": cwd, "rollout": rollout}, f)
    codex_turn(thread, str(uuid.uuid4()), a[-1], cwd, rollout)
    # exec ends its session as it exits; the thread stays.
    hook("SessionEnd", {"session_id": thread, "transcript_path": rollout, "cwd": cwd,
                        "hook_event_name": "SessionEnd", "model": "gpt-test",
                        "permission_mode": "default", "reason": "other"})
elif AGENT == "codex" and a == ["debug", "models"]:
    # The catalog, shaped as Codex prints it: levels as objects, a hidden model.
    record(argv=a, cwd=os.getcwd())
    level = lambda e: {"effort": e, "description": e}
    print(json.dumps({"models": [
        {"slug": "gpt-test-2", "display_name": "GPT-Test-2", "visibility": "list", "priority": 2,
         "default_reasoning_level": "high",
         "supported_reasoning_levels": [level("low"), level("high"), level("persistent")],
         "base_instructions": "x" * 100000},
        {"slug": "gpt-hidden", "display_name": "Hidden", "visibility": "hide", "priority": 0,
         "supported_reasoning_levels": ["low"]},
        {"slug": "gpt-test", "display_name": "GPT-Test", "visibility": "list", "priority": 1,
         "default_reasoning_level": "low", "supported_reasoning_levels": ["low", "medium"]},
    ]}))
elif AGENT == "claude" and a[:1] == ["-p"]:
    record(argv=a, cwd=os.getcwd())
    say = lambda v: (print(json.dumps(v)), sys.stdout.flush())
    result = lambda text: say({"type": "result", "subtype": "success", "is_error": False,
                               "result": text})
    if "--input-format" in a:
        # The SDK's initialize: the commands and models, then the input stays open.
        req = json.loads(sys.stdin.readline())
        cmd = lambda name, description, **kw: dict(name=name, description=description,
                                                   argumentHint=kw.pop("hint", ""), **kw)
        say({"type": "control_response", "response": {
            "subtype": "success", "request_id": req["request_id"], "response": {
                "commands": [
                    cmd("compact", "Free up context by summarizing the conversation so far",
                        hint="<optional custom summarization instructions>", builtin=True),
                    cmd("denrei:on", "(denrei) Connect this session to your devices"),
                    cmd("clear", "Start a new session with empty context", builtin=True,
                        aliases=["reset", "new"]),
                    cmd("goal", "Set a goal", builtin=True),
                    cmd("usage", "Show session cost and plan usage", builtin=True),
                    cmd("code-review", "Review the current diff for correctness bugs, at length",
                        builtin=True, menuDescription="Review code for bugs"),
                    cmd("context", "Show current context usage", builtin=True),
                    cmd("deep-research", "Deep research", builtin=True, source="workflow"),
                    cmd("model", "Set the AI model for Claude Code", hint="<model>", builtin=True),
                    cmd("hello", "Say hello to someone", hint="<name>", source="project"),
                    cmd("sub:deep", "A deep command", source="project"),
                    cmd("tools:fmt", "(tools) Format the code"),
                    cmd("pdf", "Work with PDF files (claude.ai sync)", source="synced",
                        descriptionEnding=" (claude.ai sync)"),
                ],
                "models": [
                    {"value": "default", "resolvedModel": "claude-opus-5-5",
                     "displayName": "Default (recommended)",
                     "supportedEffortLevels": ["low", "high"]},
                    {"value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus 5.5",
                     "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]},
                    {"value": "sonnet", "resolvedModel": "claude-sonnet-5-5",
                     "displayName": "Sonnet 5.5", "supportedEffortLevels": ["low", "medium", "high"]},
                    {"value": "claude-opus-4-8", "resolvedModel": "claude-opus-4-8",
                     "displayName": "Opus 4.8", "overflow": True},
                ]}}})
        sys.stdin.read()
    elif a[-1].startswith("/compact"):
        say({"type": "system", "subtype": "init"})
        say({"type": "system", "subtype": "status", "status": "compacting"})
        # It goes on once the test says so (the file `compact.go`), so that the test can
        # queue an instruction while it runs.
        go = os.path.join(STATE, "compact.go")
        for _ in range(300):
            if os.path.exists(go):
                break
            time.sleep(0.1)
        os.remove(go)
        say({"type": "system", "subtype": "compact_boundary",
             "compact_metadata": {"trigger": "manual", "pre_tokens": 27712, "post_tokens": 6840}})
        say({"type": "result", "subtype": "success", "is_error": False, "result": "",
             "session_id": a[a.index("--resume") + 1]})
    elif a[-1].startswith("A side question"):
        result("It is in config.rs.")
    elif a[-1] == "/context":
        result("## Context Usage\n\n**Tokens:** 27.7k / 200k (14%)")
    elif a[-1] == "/usage":
        result("Current session: 12% used")
    else:
        sys.exit(2)
elif AGENT == "codex" and a == ["app-server"]:
    # JSON-RPC on stdio: initialize, then skills/list.
    record(argv=a, cwd=os.getcwd())
    for line in sys.stdin:
        m = json.loads(line)
        if m.get("method") == "initialize":
            print(json.dumps({"id": m["id"], "result": {"userAgent": "fake"}}))
        elif m.get("method") == "skills/list":
            skill = lambda name, **kw: {"name": name, "description": name + " skill",
                                        "enabled": True, "path": "/x/SKILL.md", **kw}
            print(json.dumps({"id": m["id"], "result": {"data": [{"cwd": m["params"]["cwds"][0], "skills": [
                skill("cgreet", scope="repo", interface={"shortDescription": "Greet someone"}),
                skill("denrei:on", scope="user", pluginId="denrei@denrei"),
                skill("off-skill", scope="user", enabled=False),
                skill("browse", scope="user", pluginId="browser@openai-bundled"),
            ], "errors": []}]}}))
        sys.stdout.flush()
elif AGENT == "codex" and a == ["app-server", "--disable", "hooks"]:
    # /review: JSON-RPC on stdio, on a thread of the daemon's own.
    record(argv=a, cwd=os.getcwd())
    for line in sys.stdin:
        m = json.loads(line)
        say = lambda v: (print(json.dumps(v)), sys.stdout.flush())
        if m.get("method") == "initialize":
            say({"id": m["id"], "result": {"userAgent": "fake"}})
        elif m.get("method") == "thread/list":
            # launch.history: the threads Codex's index has for the directory.
            record(thread_list=m["params"])
            threads = [json.load(open(os.path.join(STATE, n))) | {"id": n} for n in os.listdir(STATE)
                       if len(n) == 36 and n.count("-") == 4]
            # A path, or a list of them (the directory and its agents' worktrees).
            dirs = m["params"]["cwd"]
            dirs = dirs if isinstance(dirs, list) else [dirs]
            say({"id": m["id"], "result": {"data": [
                {"id": t["id"], "name": None, "preview": "add a test", "updatedAt": 1797898867,
                 "cwd": t["cwd"], "ephemeral": False} for t in threads if t["cwd"] in dirs],
                "nextCursor": None}})
        elif m.get("method") == "thread/start":
            record(review_thread=m["params"])
            say({"id": m["id"], "result": {"thread": {"id": "review-thread"}}})
        elif m.get("method") == "review/start":
            record(review=m["params"])
            say({"id": m["id"], "result": {"turn": {"id": "t1"}, "reviewThreadId": "review-thread"}})
            say({"method": "item/completed", "params": {"threadId": "review-thread", "turnId": "t1",
                 "item": {"type": "exitedReviewMode", "id": "i1", "review": "No issues found."}}})
elif AGENT == "codex" and a == ["app-server", "proxy"]:
    # The local app-server's control socket: a WebSocket on stdio. /compact of a thread.
    import base64, hashlib, struct
    record(argv=a, cwd=os.getcwd())
    rd, wr = sys.stdin.buffer, sys.stdout.buffer
    key = ""
    while True:
        line = rd.readline()
        if line in (b"", b"\r\n", b"\n"):
            break
        k, _, v = line.decode().partition(":")
        if k.strip().lower() == "sec-websocket-key":
            key = v.strip()
    accept = base64.b64encode(hashlib.sha1(
        (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
    wr.write(("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
              "Sec-WebSocket-Accept: " + accept + "\r\n\r\n").encode())
    wr.flush()
    def recv():
        while True:
            h = rd.read(2)
            if len(h) < 2:
                return None
            op, n = h[0] & 15, h[1] & 127
            if n == 126:
                n = struct.unpack(">H", rd.read(2))[0]
            elif n == 127:
                n = struct.unpack(">Q", rd.read(8))[0]
            mask = rd.read(4) if h[1] & 128 else bytes(4)
            data = bytes(b ^ mask[i % 4] for i, b in enumerate(rd.read(n)))
            if op == 8:
                return None
            if op in (1, 2):
                return json.loads(data)
    def send(v):
        data = json.dumps(v).encode()
        n = len(data)
        head = bytes([0x81, n]) if n < 126 else bytes([0x81, 126]) + struct.pack(">H", n)
        wr.write(head + data)
        wr.flush()
    while True:
        m = recv()
        if m is None:
            break
        method = m.get("method")
        if method == "initialize":
            caps = m["params"].get("capabilities") or {}
            record(experimental=bool(caps.get("experimentalApi")))
            send({"id": m["id"], "result": {"userAgent": "fake"}})
        elif method == "thread/resume":
            record(resume=m["params"])
            send({"id": m["id"], "result": {"model": "gpt-test", "reasoningEffort": "low",
                                            "thread": {"id": m["params"]["threadId"],
                                                       "status": {"type": "idle"}}}})
        elif method == "thread/read":
            record(read=m["params"])
            # Its rollout, as Codex gives it (`path`): the daemon checks when it was written.
            thread = m["params"]["threadId"]
            sessions = os.path.join(os.environ.get("CODEX_HOME", ""), "sessions")
            path = None
            for root, _, files in os.walk(sessions):
                for name in files:
                    if name.endswith(f"-{thread}.jsonl"):
                        path = os.path.join(root, name)
            send({"id": m["id"], "result": {"thread": {"id": thread, "path": path,
                                                       "status": {"type": "notLoaded"}}}})
        elif method == "thread/settings/update":
            record(settings_update=m["params"])
            send({"id": m["id"], "result": {}})
        elif method == "thread/compact/start":
            thread = m["params"]["threadId"]
            record(compact=thread)
            send({"id": m["id"], "result": {}})
            # A turn that ended before completes late: none of the compaction's.
            send({"method": "turn/completed", "params": {"threadId": thread,
                  "turn": {"id": "t0", "status": "completed"}}})
            send({"method": "turn/started", "params": {"threadId": thread,
                  "turn": {"id": "c1", "status": "inProgress"}}})
            send({"method": "item/completed", "params": {"threadId": thread, "turnId": "c1",
                  "item": {"type": "contextCompaction", "id": "i1"}}})
            send({"method": "turn/completed", "params": {"threadId": thread,
                  "turn": {"id": "c1", "status": "completed"}}})
elif AGENT == "codex" and a[:3] == ["app-server", "daemon", "start"]:
    record(argv=a)
elif AGENT == "codex" and a[:1] == ["queue"]:
    record(argv=a, cwd=os.getcwd())
    thread, message = a[a.index("--thread") + 1], a[a.index("--message") + 1]
    t = json.load(open(os.path.join(STATE, thread)))
    detach(["--turn", thread, str(uuid.uuid4()), message, t["cwd"], t["rollout"]])
else:
    record(argv=a, unknown=True)
    sys.exit(2)
'''


def write_fakes(work):
    bin_dir = os.path.join(work, "bin")
    state = os.path.join(work, "fake-state")
    os.makedirs(bin_dir)
    os.makedirs(state)
    log = os.path.join(work, "fake.log")
    text = (FAKE.replace("#!PYTHON", "#!" + sys.executable)
            .replace("DENREI_, LOG_, STATE_, ROLLOUT_",
                     ", ".join(repr(x) for x in (DENREI, log, state, os.path.abspath(ROLLOUT)))))
    for name in ("claude", "codex"):
        path = os.path.join(bin_dir, name)
        with open(path, "w") as f:
            f.write(text)
        os.chmod(path, 0o755)
    return bin_dir, log


def write_history(work, repo, plain):
    """A Claude and a Codex history naming `repo` (newest) and `plain`."""
    claude, codex = os.path.join(work, "claude-config"), os.path.join(work, "codex-home")
    now = time.time()
    for i, d in enumerate([plain, repo]):
        for path, line in (
            (os.path.join(claude, "projects", f"p{i}", f"{i}.jsonl"), {"type": "user", "cwd": d}),
            (os.path.join(codex, "sessions", "2026", "12", "15", f"rollout-{i}.jsonl"),
             {"type": "session_meta", "payload": {"cwd": d}}),
        ):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as f:
                f.write(json.dumps(line) + "\n")
            os.utime(path, (now - 100 + i, now - 100 + i))
    return claude, codex


def records(log):
    if not os.path.exists(log):
        return []
    with open(log) as f:
        return [json.loads(l) for l in f if l.strip()]


def wait_for(log, pred, what, seconds=30):
    with deadline(seconds, what):
        while True:
            for r in records(log):
                if pred(r):
                    return r
            time.sleep(0.1)


def is_marker(prompt, launch_id):
    """Whether prompt starts with a launch marker: a 32-character secret, not the launch id."""
    m = re.match(r"\[denrei ([a-z2-7]{32})\] ", prompt)
    return bool(m) and launch_id not in m.group(1)


def main(work):
    work = os.path.realpath(work)
    repo, plain = os.path.join(work, "repo"), os.path.join(work, "plain")
    os.makedirs(os.path.join(repo, ".git"))
    os.makedirs(plain)
    # Project commands: one the model may run, one only the user may.
    commands = os.path.join(repo, ".claude", "commands")
    os.makedirs(os.path.join(commands, "sub"))
    with open(os.path.join(commands, "hello.md"), "w") as f:
        f.write("---\ndescription: Say hello to someone\n---\nSay hello to $ARGUMENTS.\n")
    with open(os.path.join(commands, "sub", "deep.md"), "w") as f:
        f.write("---\ndisable-model-invocation: true\n---\nGo deep.\n")
    bin_dir, log = write_fakes(work)
    claude_home, codex_home = write_history(work, repo, plain)
    # The daemon reads the histories from these; the fakes never touch them but for rollouts.
    os.environ["CLAUDE_CONFIG_DIR"] = claude_home
    os.environ["CODEX_HOME"] = codex_home
    config = (f"[launch]\nclaude = {json.dumps(os.path.join(bin_dir, 'claude'))}\n"
              f"codex = {json.dumps(os.path.join(bin_dir, 'codex'))}\n")
    daemon = Daemon(DENREI, work, config)
    client = None
    try:
        print(f"daemon listening on {daemon.addr}")
        env = pair_dev_client(DENREI, daemon, work, "e2e-device")
        print("paired")
        client = spawn([DENREI, "dev-client", "--device", "--addr", daemon.addr, "--history", "0"], env)
        read_until(client, lambda l: "/help for commands" in l, "the welcome")

        def send(line):
            client.stdin.write(line + "\n")
            client.stdin.flush()

        def until(pred, what, seconds=30):
            return read_until(client, pred, what, seconds)

        # Candidates: newest first, with Git detection.
        send("/candidates claude")
        first = until(lambda l: l.strip().startswith("1."), "the candidates")
        second = until(lambda l: l.strip().startswith("2."), "the second candidate")
        assert first.split("1.", 1)[1].strip() == f"{repo} (git)", first
        assert second.split("2.", 1)[1].strip() == plain, second
        print("candidates listed, newest first, with Git detection")

        # Claude: start, bind, the instruction, End.
        send("/launch claude 1 model=opus effort=high mode=plan write the release notes")
        # The launch's first update comes before the result of launch.start.
        line = until(lambda l: "] launch " in l and " starting: " in l, "the launch's first update")
        claude_id = line.split("] launch ", 1)[1].split()[0]
        until(lambda l: l.strip() == f"launch {claude_id} is starting", "the launch.start result", 10)
        line = until(lambda l: f"] launch {claude_id} " in l and " bound:" in l, "the Claude binding")
        assert "claude attach " in line and "settings: model=opus effort=high mode=plan" in line, line
        run = wait_for(log, lambda r: r.get("argv", [None])[0] == "--bg", "claude --bg")
        assert run["cwd"] == repo, run
        assert run["argv"][:-1] == ["--bg", "--model", "opus", "--effort", "high",
                                    "--permission-mode", "plan", "--name",
                                    "write the release notes"], run
        # The marker carries the launch's secret, not the id devices see.
        assert is_marker(run["argv"][-1], claude_id), run
        bound = wait_for(log, lambda r: r.get("hook") == "UserPromptSubmit" and r["agent"] == "claude",
                         "the bind prompt")
        assert bound["out"] is None, bound  # it runs
        got = wait_for(log, lambda r: "delivered" in r and r["agent"] == "claude", "the instruction")
        assert got["delivered"] == "[denrei] write the release notes", got
        print("a Claude launch with settings bound and got its instruction")

        # New settings: claude stop, then claude --bg --resume with the new flags; an
        # instruction sent meanwhile waits and arrives once it has bound back.
        short = line.rsplit("claude attach ", 1)[1].split(";")[0].strip()
        session = line.split("→ ", 1)[1].split(";")[0].strip()
        send(f"/use {session}")
        send("/settings model=sonnet effort=low mode=acceptEdits")
        until(lambda l: l.strip() == "ok: restarting", "the launch.settings result", 10)
        send("check the build")
        until(lambda l: "queued; it will be delivered once the session has restarted" in l,
              "the instruction queued during the restart", 10)
        # The notice and the session's new settings, in either order.
        want = {"Claude Code restarted with the new settings.",
                "settings: model=sonnet effort=low mode=acceptEdits"}
        def seen(l):
            want.difference_update({w for w in want if l.rstrip().endswith(w)})
            return not want
        until(seen, "the restart notice and the new settings")
        argvs = [r["argv"] for r in records(log) if r.get("agent") == "claude" and "argv" in r]
        assert argvs[1] == ["stop", short], argvs
        resume = argvs[2]
        assert resume[:-1] == ["--bg", "--resume", session.split(":", 1)[1], "--model", "sonnet", "--effort",
                               "low", "--permission-mode", "acceptEdits"], resume
        assert is_marker(resume[-1], claude_id) and resume[-1] != run["argv"][-1], resume
        got = wait_for(log, lambda r: r.get("delivered") == "[denrei] check the build",
                       "the instruction queued during the restart")
        assert got["agent"] == "claude", got
        send("/ls")
        until(lambda l: short in l and "rc=on" in l, "rc still on", 10)
        print("new settings restarted the Claude session, which bound back and got the instruction")

        # Slash commands: the list comes from Claude Code's answer to initialize, run in the
        # session's directory, with the built-ins devices are offered and how each runs.
        def until_all(lines, what, seconds=30):
            want = set(lines)
            def seen(l):
                want.difference_update({w for w in want if l.rstrip().endswith(w)})
                return not want
            until(seen, what, seconds)
        p_runs = lambda: [r for r in records(log) if r.get("argv", [None])[0] == "-p"]
        send("/commands")
        until_all([
            "/compact [daemon] <optional custom summarization instructions> - Free up context by summarizing the conversation so far",
            "/context [daemon] - Show current context usage",
            "/usage [daemon] - Show session cost and plan usage",
            "/model [settings] <model> - Set the AI model for Claude Code",
            "/effort [settings] <low|medium|high|xhigh|max> - Set the model's effort level",
            "/diff [daemon] - Show the uncommitted changes in the session's repository",
            "/btw [daemon] <question> - Ask a side question without adding it to the conversation",
            "/plan [settings] - Switch to plan mode: Claude plans before it changes anything",
            "/clear [new_session] - Start a new session with empty context",
            "/code-review [agent] - Review code for bugs",
            "/hello [agent] (project) <name> - Say hello to someone",
            "/sub:deep [none: user_only] (project) - A deep command",
            "/tools:fmt [agent] (plugin:tools) - Format the code",
            "/pdf [agent] (synced) - Work with PDF files",
        ], "the session's commands")
        init = p_runs()[-1]
        assert init["cwd"] == repo and "--input-format" in init["argv"], init
        assert init["argv"][-2:] == ["--settings", '{"disableAllHooks":true}'], init
        print("the session's slash commands were listed, with how each runs")
        send("/run hello Carol")
        until(lambda l: "you (Device): /hello Carol [command hello]" in l, "the command mirrored")
        got = wait_for(log, lambda r: r.get("delivered") == "[denrei] /hello Carol",
                       "the command delivered")
        assert got["agent"] == "claude", got
        send("/run sub:deep")
        until(lambda l: "error (bad_command): the agent can't run this command from a device" in l,
              "a command only the user may run refused", 10)
        print("a custom command went to the model; one it can't run was refused")
        time.sleep(1)  # its next Stop hook waits: the session is idle for /compact
        send("/cmd context")
        until(lambda l: l.strip() == "ok: running; what it says follows in the session", "the context result", 10)
        until(lambda l: l.strip() == "**Tokens:** 27.7k / 200k (14%)", "the context output")
        ctx = p_runs()[-1]
        assert ctx["cwd"] == repo and ctx["argv"][-4:] == [
            "--resume", session.split(":", 1)[1], "--fork-session", "/context"], ctx
        assert "--no-session-persistence" in ctx["argv"], ctx
        send("/cmd usage")
        until(lambda l: l.strip() == "Current session: 12% used", "the usage output")
        assert p_runs()[-1]["cwd"] == "/" and p_runs()[-1]["argv"][-1] == "/usage", p_runs()[-1]
        send("/cmd btw")
        until(lambda l: "error (bad_request): say what to ask after the command" in l,
              "/btw without a question refused", 10)
        send("/cmd btw where is the config?")
        until_all(["] /btw where is the config?:", "It is in config.rs."], "the /btw output")
        btw = p_runs()[-1]
        assert btw["cwd"] == repo and "--tools=" in btw["argv"], btw
        assert btw["argv"][-4:-1] == ["--resume", session.split(":", 1)[1], "--fork-session"], btw
        assert btw["argv"][-1].endswith("\n\nwhere is the config?"), btw
        assert "--no-session-persistence" in btw["argv"], btw
        print("/context, /usage and /btw came back as command output")
        stops_before = len([r for r in records(log) if r.get("argv", [None])[0] == "stop"])
        send("/cmd compact keep the API decisions")
        # Its result, and the session shown restarting to compact, in either order.
        until_all(["ok: compacting",
                   "settings: model=sonnet effort=low mode=acceptEdits (restarting: compact)"],
                  "the compact result", 10)
        send("what changed?")
        until(lambda l: "queued; it will be delivered once the session has restarted" in l,
              "the instruction queued during the compaction", 10)
        open(os.path.join(work, "fake-state", "compact.go"), "w").close()
        until(lambda l: l.rstrip().endswith(
            "! Info: Compacted the conversation: 27.7k → 6.8k tokens."), "the compaction's notice")
        argvs = [r["argv"] for r in records(log) if r.get("agent") == "claude" and "argv" in r]
        compact = [a for a in argvs if a[:1] == ["-p"] and a[-1].startswith("/compact")][-1]
        assert compact == ["-p", "--resume", session.split(":", 1)[1], "--output-format",
                           "stream-json", "--verbose", "--strict-mcp-config", "--model",
                           "sonnet", "--effort", "low",
                           "--permission-mode", "acceptEdits", "--settings",
                           '{"disableAllHooks":true}', "/compact keep the API decisions"], compact
        i = argvs.index(compact)
        # Right before its stop, `claude agents` showed it parked in its `Stop` hook.
        assert argvs[i - 2:i] == [["agents", "--json", "--all"], ["stop", short]], argvs
        got = wait_for(log, lambda r: r.get("delivered") == "[denrei] what changed?",
                       "the instruction queued during the compaction")
        argvs = [r["argv"] for r in records(log) if r.get("agent") == "claude" and "argv" in r]
        assert argvs[i + 1][:3] == ["--bg", "--resume", session.split(":", 1)[1]], argvs
        send("/ls")
        until(lambda l: short in l and "rc=on" in l, "rc still on after the compaction", 10)
        print("/compact stopped the session, compacted it, and resumed it; it got the instruction")

        stops_before = len([r for r in records(log) if r.get("argv", [None])[0] == "stop"])
        ends_before = len([r for r in records(log) if r.get("hook") == "SessionEnd"])
        send(f"/end {claude_id}")
        until(lambda l: f"] launch {claude_id} " in l and " ended:" in l, "the end")
        with deadline(30, "End's claude stop"):
            while len([r for r in records(log) if r.get("argv", [None])[0] == "stop"]) <= stops_before:
                time.sleep(0.1)
        stop = [r for r in records(log) if r.get("argv", [None])[0] == "stop"][-1]
        assert stop["argv"] == ["stop", short], (stop, short)
        with deadline(30, "the session's end"):
            while len([r for r in records(log) if r.get("hook") == "SessionEnd"]) <= ends_before:
                time.sleep(0.1)
        assert not os.path.exists(os.path.join(work, "fake-state", short))
        print("End stopped it with claude stop")

        # Codex: exec binds and exits, a wake delivers the instruction, End.
        send("/candidates codex repo")
        until(lambda l: l.strip().startswith("1."), "the Codex candidates")
        send("/launch codex 1 add a test")
        line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the Codex launch id")
        codex_id = line.split()[1]
        line = until(lambda l: f"] launch {codex_id} " in l and " bound:" in l, "the Codex binding")
        assert "codex resume " in line, line
        session = line.split("→ ", 1)[1].split(";")[0].strip()
        run = wait_for(log, lambda r: r.get("argv", [None])[0] == "exec", "codex exec")
        assert is_marker(run["argv"][-1], codex_id) and "-C" in run["argv"], run
        queued = wait_for(log, lambda r: r.get("argv", [None])[0] == "queue", "codex queue")
        assert queued["cwd"] == repo and "--resume" in queued["argv"], queued
        got = wait_for(log, lambda r: "delivered" in r and r["agent"] == "codex", "the Codex instruction")
        assert got["delivered"] == "[denrei] add a test", got
        print("a Codex launch bound, was woken, and got its instruction")
        send("/ls")
        send(f"/use {session}")
        # The models of Codex's catalog, read with `codex debug models`; then an effort only
        # the catalog has for the model is taken.
        send("/models codex")
        until(lambda l: l.strip() == "gpt-test (GPT-Test): low* medium", "the first model", 10)
        until(lambda l: l.strip() == "gpt-test-2 (GPT-Test-2): low high* persistent", "the second model", 10)
        until(lambda l: l.strip() == "permission modes: manual plan auto", "Codex's permission modes", 10)
        listed = [r for r in records(log) if r.get("argv") == ["debug", "models"]]
        assert len(listed) == 1 and listed[0]["cwd"] == "/", listed
        print("the Codex models came from its catalog")
        send("/models claude")
        # Its `default` entry marks the model it resolves to.
        until(lambda l: l.strip() == "claude-opus-5-5 (Opus 5.5) default: low medium high xhigh max",
              "Claude Code's first model", 10)
        line = until(lambda l: l.strip().startswith("claude-"), "Claude Code's second model", 10)
        assert line.strip() == "claude-sonnet-5-5 (Sonnet 5.5): low medium high", line
        init = [r for r in records(log) if r.get("argv", [None])[0] == "-p"][-1]
        assert init["cwd"] == "/" and "--input-format" in init["argv"], init
        print("Claude Code's models came from its answer to initialize")
        # New settings: the next wake sets the permission mode on the thread through the
        # local app-server, then runs a turn of `codex exec resume --remote` with the model
        # and effort; then `codex queue` delivers the instruction.
        send("/settings model=gpt-test-2 effort=persistent mode=plan")
        until(lambda l: l.strip() == "ok: applies from the next turn", "the Codex launch.settings result", 10)
        send("run the tests")
        resumed = wait_for(log, lambda r: r.get("argv", [None])[:2] == ["exec", "resume"],
                           "codex exec resume")
        a = resumed["argv"]
        assert a[:-2] == ["exec", "resume", "--remote", "unix://", "--skip-git-repo-check",
                          "-m", "gpt-test-2", "-c", 'model_reasoning_effort="persistent"'], a
        assert a[-1].startswith("[denrei-wake "), a
        update = [r for r in records(log) if "settings_update" in r][-1]["settings_update"]
        assert update == {"threadId": session.split(":", 1)[1], "approvalPolicy": "on-request",
                          "approvalsReviewer": "user", "model": "gpt-test-2", "effort": "persistent",
                          "collaborationMode": {"mode": "plan", "settings": {
                              "model": "gpt-test-2", "reasoning_effort": "persistent",
                              "developer_instructions": None}}}, update
        assert [r for r in records(log) if "experimental" in r][-1]["experimental"] is True
        got = wait_for(log, lambda r: r.get("delivered") == "[denrei] run the tests",
                       "the instruction after the settings wake")
        assert got["agent"] == "codex", got
        queues = [r for r in records(log) if r.get("argv", [None])[0] == "queue"]
        assert len(queues) == 2, queues
        print("new Codex settings went with its next wake, then the instruction")
        send("/commands")
        until_all(["/model [settings] - Choose what model and reasoning effort to use",
                   "/compact [daemon] - Summarize the conversation to free up context",
                   "/review [daemon] <optional instructions> - Review the uncommitted changes and list what to fix",
                   "/diff [daemon] - Show the uncommitted changes in the session's repository",
                   "/new [new_session] - Start a new chat in the same place",
                   "/cgreet [agent] (repo) - Greet someone",
                   "/browse [agent] (plugin:browser) - browse skill"], "the Codex skills")
        server = [r for r in records(log) if r.get("argv") == ["app-server"]]
        assert len(server) == 1, server
        send("/run cgreet Frank")
        got = wait_for(log, lambda r: r.get("delivered") == "[denrei] $cgreet Frank",
                       "the Codex skill delivered")
        assert got["agent"] == "codex", got
        send("/cmd context")
        until(lambda l: "error (bad_command): this session doesn't offer this command" in l,
              "a built-in Codex sessions don't offer refused", 10)
        print("the Codex skills were listed, and one went to the model")
        # /diff: git in the session's directory, whose `.git` is no repository.
        send("/cmd diff")
        until(lambda l: l.strip() == "Not a Git repository.", "the Codex /diff output")
        # /review: on the fake's own app-server with hooks off, on a thread that isn't written.
        send("/cmd review look at the tests")
        until(lambda l: l.strip() == "No issues found.", "the Codex /review output")
        started = [r for r in records(log) if "review_thread" in r][-1]["review_thread"]
        assert started == {"cwd": repo, "ephemeral": True, "sandbox": "read-only",
                           "approvalPolicy": "never"}, started
        asked = [r for r in records(log) if "review" in r][-1]["review"]
        assert asked["target"] == {"type": "custom", "instructions": "look at the tests"}, asked
        assert [r for r in records(log) if r.get("argv") == ["app-server", "--disable", "hooks"]][-1]["cwd"] == repo
        print("/diff and /review came back as command output")
        # /compact: on the local app-server, through its proxy; the Stop hook that waited is let
        # go, and the next instruction goes by a wake as ever.
        thread = session.split(":", 1)[1]
        send("/cmd compact")
        until_all(["ok: compacting", "(restarting: compact)"], "the Codex compact result", 10)
        until(lambda l: "! Info: Compacted the conversation." in l, "the Codex compaction's notice")
        assert [r for r in records(log) if r.get("compact")][-1]["compact"] == thread
        assert [r for r in records(log) if r.get("resume")][-1]["resume"] == {
            "threadId": thread, "excludeTurns": True}
        assert [r for r in records(log) if r.get("argv") == ["app-server", "proxy"]][-1]["cwd"] == repo
        send("after the compaction")
        wait_for(log, lambda r: r.get("delivered") == "[denrei] after the compaction",
                 "the instruction after the Codex compaction")
        print("/compact compacted the Codex thread on its app-server; the next instruction went by a wake")
        send("/end")
        until(lambda l: f"] launch {codex_id} " in l and " ended:" in l, "the Codex end")
        print("End ended the Codex launch")
        # Its launch ended, the session stays disconnected until the device takes it off the
        # list; a stop still under way refuses that for a moment.
        for _ in range(20):
            send("/close")
            line = until(lambda l: l.strip() == "ok: closed" or "error (busy)" in l,
                         "the result of /close", 10)
            if line.strip() == "ok: closed":
                break
            time.sleep(0.5)
        else:
            raise SystemExit("/close was refused as busy throughout")
        print("/close took the ended Codex session off the list")

        # Resume: the thread is listed in its directory, and a launch continues it, as the
        # same session.
        thread = session.split(":", 1)[1]
        rollout = os.path.join(codex_home, "sessions", "2026", "12", "22",
                               f"rollout-2026-12-22T00-00-00-{thread}.jsonl")
        os.makedirs(os.path.dirname(rollout), exist_ok=True)
        with open(rollout, "w") as f:
            f.write(json.dumps({"type": "session_meta", "payload": {"id": thread, "cwd": repo}}) + "\n")
        # Written to just now, it might be open elsewhere: the resume fails, and the launch
        # says why.
        send("/history codex 1")
        until(lambda l: l.strip().startswith("1. "), "the Codex history")
        send("/resume codex 1 1 more tests")
        line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the Codex resume's launch")
        recent_id = line.split()[1]
        line = until(lambda l: f"launch {recent_id} (codex) failed" in l, "the refused Codex resume")
        assert "last 2 minutes" in line, line
        print("a Codex thread written to in the last 2 minutes wasn't resumed")
        # Last written a while ago.
        old = time.time() - 10 * 60
        os.utime(rollout, (old, old))
        send("/history codex 1")
        line = until(lambda l: l.strip().startswith("1. "), "the Codex history")
        assert line.strip() == f"1. {thread} add a test [{session}]", line
        listed = [r for r in records(log) if "thread_list" in r][-1]["thread_list"]
        assert listed["cwd"] == repo and "exec" in listed["sourceKinds"], listed
        send("/resume codex 1 1 more tests")
        line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the Codex resume's launch")
        resumed_id = line.split()[1]
        line = until(lambda l: f"] launch {resumed_id} " in l and " bound:" in l, "the resumed binding")
        assert f"→ {session};" in line, line
        run = wait_for(log, lambda r: r.get("argv", [None])[:2] == ["exec", "resume"] and
                       is_marker(r["argv"][-1], resumed_id), "codex exec resume of the launch")
        assert run["argv"][:-1] == ["exec", "resume", "--remote", "unix://", "--skip-git-repo-check",
                                    thread], run
        assert run["cwd"] == repo, run
        assert [r for r in records(log) if r.get("read") == {"threadId": thread, "includeTurns": False}]
        got = wait_for(log, lambda r: r.get("delivered") == "[denrei] more tests", "the resumed instruction")
        assert got["agent"] == "codex", got
        send(f"/end {resumed_id}")
        until(lambda l: f"] launch {resumed_id} " in l and " ended:" in l, "the resumed launch's end")
        print("a closed Codex session was listed and resumed as the same session, and got its instruction")

        # A restart of the daemon: the Stop hook that waited returns, and the session is
        # idle, unsynced, with no hook to come. An instruction wakes it: `claude agents` shows
        # it blocked, its transcript shows the turn ended, so it is stopped and resumed, binds
        # back, and the next instruction is delivered.
        send("/candidates claude")
        until(lambda l: l.strip().startswith("1."), "the Claude candidates again")
        send("/launch claude 1 say hello")
        line = until(lambda l: "] launch " in l and " starting: " in l, "the second Claude launch")
        woken_id = line.split("] launch ", 1)[1].split()[0]
        line = until(lambda l: f"] launch {woken_id} " in l and " bound:" in l, "its binding")
        short = line.rsplit("claude attach ", 1)[1].split(";")[0].strip()
        session = line.split("→ ", 1)[1].split(";")[0].strip()
        sid = session.split(":", 1)[1]
        wait_for(log, lambda r: r.get("delivered") == "[denrei] say hello" and r.get("sid") == sid,
                 "its first instruction")
        time.sleep(1)  # its next Stop hook waits
        stops = len([r for r in records(log) if r.get("hook") == "Stop" and r.get("sid") == sid])
        client.kill()
        client = None
        daemon.restart()
        with deadline(30, "the waiting Stop hook to return"):
            while len([r for r in records(log) if r.get("hook") == "Stop" and r.get("sid") == sid]) <= stops:
                time.sleep(0.1)
        client = spawn([DENREI, "dev-client", "--device", "--addr", daemon.addr, "--history", "0"], env)
        until(lambda l: "/help for commands" in l, "the welcome after the restart")
        send(f"/use {session}")
        state = os.path.join(work, "fake-state")

        def claude_runs(name):
            return [r for r in records(log) if r.get("agent") == "claude" and r.get("argv", [None])[0] == name]

        def refused_wake(text, why):
            checks = len(claude_runs("agents"))
            send(text)
            until(lambda l: "error (unsynced): resuming the Claude session if it is idle" in l,
                  "the instruction refused while the session is unsynced", 10)
            until(lambda l: f"denrei didn't resume Claude Code ({why})" in l, "the wake's notice")
            assert len(claude_runs("agents")) == checks + 1, claude_runs("agents")
            assert not [r for r in claude_runs("stop") if r["argv"] == ["stop", short]], "stopped"

        # Not idle: a turn runs (as if one began at the Mac meanwhile). Nothing is stopped.
        with open(os.path.join(state, sid + ".override"), "w") as f:
            f.write("working")
        refused_wake("are you there", "a turn is running in it")
        os.remove(os.path.join(state, sid + ".override"))
        print("after a restart of the daemon, a Claude session with a turn running isn't woken")

        # Blocked, but its transcript ends with a tool call and no result: it may wait at a
        # permission prompt. Nothing is stopped.
        path = os.path.join(state, sid + ".jsonl")
        with open(path) as f:
            ended = f.read()
        with open(path, "a") as f:
            f.write(json.dumps({"type": "assistant", "message": {
                "role": "assistant", "stop_reason": "tool_use",
                "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}]}}) + "\n")
        refused_wake("are you there", "it may be waiting at the Mac for a permission or an answer")
        with open(path, "w") as f:
            f.write(ended)
        print("nor one whose transcript shows a tool call left unanswered")

        # Idle: stopped and resumed with a new marker, bound back.
        send("are you there")
        until(lambda l: "error (unsynced): resuming the Claude session if it is idle" in l,
              "the instruction that wakes the session", 10)
        wait_for(log, lambda r: r.get("argv") == ["stop", short], "claude stop for the wake")
        resume = wait_for(log, lambda r: r.get("argv", [None])[:3] == ["--bg", "--resume", sid],
                          "claude --bg --resume for the wake")["argv"]
        assert is_marker(resume[-1], woken_id), resume
        assert resume[-1].endswith("denrei launch check. Do not use tools; reply only 'ready'."), resume
        wait_for(log, lambda r: r.get("hook") == "UserPromptSubmit" and r.get("sid") == sid
                 and len([x for x in records(log) if x.get("hook") == "UserPromptSubmit"
                          and x.get("sid") == sid]) == 2, "the resumed session's marked prompt")
        # The stopped process's SessionEnd didn't close it.
        wait_for(log, lambda r: r.get("hook") == "SessionEnd" and r.get("sid") == sid,
                 "the stopped process's SessionEnd")
        send("are you there now")
        got = wait_for(log, lambda r: r.get("delivered") == "[denrei] are you there now",
                       "the instruction after the wake")
        assert got["sid"] == sid, got
        # One `claude agents` came before the compaction's stop, and one after End's stop, to
        # tell whether its session could close.
        assert len(claude_runs("stop")) == 4 and len(claude_runs("agents")) == 5, records(log)
        send("/ls")
        until(lambda l: short in l and "rc=on" in l, "rc on after the wake", 10)
        print("after a restart of the daemon, an instruction woke the idle Claude session, "
              "which bound back and got the next one")

        # Claude Code retires the idle session while its Stop hook waits, and its background
        # service exits: `claude stop` fails, but the roster names a supervisor that is gone,
        # so the session is resumed all the same.
        time.sleep(1)  # its next Stop hook waits
        os.kill(int(open(os.path.join(state, short)).read()), signal.SIGUSR1)
        wait_for(log, lambda r: r.get("retired") == sid, "the session's retirement")
        gone = subprocess.Popen(["/usr/bin/true"])
        gone.wait()
        os.makedirs(os.path.join(claude_home, "daemon"), exist_ok=True)
        with open(os.path.join(claude_home, "daemon", "roster.json"), "w") as f:
            json.dump({"proto": 1, "supervisorPid": gone.pid, "updatedAt": 1, "workers": {}}, f)
        send("anything new?")
        until(lambda l: "queued; resuming the Claude session to deliver it if it is idle" in l,
              "the instruction queued for the retired session", 10)
        with deadline(30, "the second wake's resume"):
            while len([r for r in claude_runs("--bg") if "--resume" in r["argv"]]) < 2:
                time.sleep(0.1)
        assert claude_runs("stop")[-1]["argv"] == ["stop", short], claude_runs("stop")
        got = wait_for(log, lambda r: r.get("delivered") == "[denrei] anything new?",
                       "the instruction after the retired session was woken")
        assert got["sid"] == sid, got
        print("a Claude session its background service retired was woken, and got the instruction")
        # Retired again, then ended: `claude stop` fails, no SessionEnd comes, and with the
        # service gone the daemon closes the session itself after a grace period.
        time.sleep(1)  # its next Stop hook waits
        os.kill(int(open(os.path.join(state, short)).read()), signal.SIGUSR1)
        with deadline(30, "the second retirement"):
            while len([r for r in records(log) if r.get("retired") == sid]) < 2:
                time.sleep(0.1)
        send(f"/end {woken_id}")
        until(lambda l: f"] launch {woken_id} " in l and " ended:" in l, "the woken launch's end")
        with deadline(30, "the ended launch's session closed"):
            while "closing the session of an ended launch" not in daemon.log_text():
                time.sleep(0.2)
        print("the session of a retired launch was closed once it was ended")

        # Resume the closed Claude session: listed with its title, continued under its own
        # id with the options Claude Code keeps for it (no flags).
        uuid_ = sid.split(":", 1)[1] if ":" in sid else sid
        with open(os.path.join(state, uuid_ + ".override"), "w") as f:
            f.write("stopped")
        transcript = os.path.join(claude_home, "projects", "p1", f"{uuid_}.jsonl")
        with open(transcript, "w") as f:
            f.write(json.dumps({"type": "user", "cwd": repo, "message": {"content": "first"}}) + "\n")
            f.write(json.dumps({"type": "custom-title", "customTitle": "Release work"}) + "\n")
        send("/candidates claude")
        until(lambda l: l.strip().startswith("1."), "the Claude candidates again")
        send("/history claude 1")
        line = until(lambda l: l.strip().startswith("1. "), "the Claude history")
        assert line.strip() == f"1. {uuid_} Release work [claude:{uuid_}]", line
        send("/resume claude 1 1 pick it up")
        line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the Claude resume's launch")
        resumed_id = line.split()[1]
        line = until(lambda l: f"] launch {resumed_id} " in l and " bound:" in l, "the Claude resume binding")
        run = [r for r in claude_runs("--bg") if is_marker(r["argv"][-1], resumed_id)][-1]
        assert run["argv"][:-1] == ["--bg", "--resume", uuid_], run
        got = wait_for(log, lambda r: r.get("delivered") == "[denrei] pick it up", "the resumed Claude instruction")
        assert got["sid"] == uuid_, got
        send(f"/end {resumed_id}")
        until(lambda l: f"] launch {resumed_id} " in l and " ended:" in l, "the resumed Claude launch's end")
        print("a closed Claude session was listed with its title and resumed, and got its instruction")

        send("/end abcdefgh")
        until(lambda l: "error (no_session)" in l, "an unknown launch refused")
        send("/quit")
        assert client.wait(timeout=10) == 0
        client = None
        unknown = [r for r in records(log) if r.get("unknown")]
        assert not unknown, unknown
        print("launch e2e: ok")
    except BaseException:
        print("fake agents:\n" + "".join(json.dumps(r) + "\n" for r in records(log)), file=sys.stderr)
        print("daemon log (end):\n" + daemon.log_text()[-4000:], file=sys.stderr)
        raise
    finally:
        if client is not None:
            client.kill()
        daemon.stop()
        # Fake sessions still running (each removes its file when it ends).
        for name in os.listdir(os.path.join(work, "fake-state")):
            p = os.path.join(work, "fake-state", name)
            if len(name) == 8:
                try:
                    os.kill(int(open(p).read()), 15)
                except (OSError, ValueError):
                    pass


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of launching from a device.")
    parser.add_argument("denrei", help="the denrei binary")
    DENREI = os.path.abspath(parser.parse_args().denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-e2e-") as work:
        main(work)
