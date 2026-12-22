#!/usr/bin/env python3
"""End-to-end check of launching sessions from a device, with fake agents.

Runs a daemon whose `claude` and `codex` commands are fakes written by this script. The fakes
record how the daemon runs them. The Claude fake plays the daemon's own Claude Code process,
`claude -p --input-format stream-json --output-format stream-json --permission-prompt-tool
stdio`: it answers the daemon's `initialize` (its version and permission mode) and calls back
the PreToolUse hook the daemon registers there before each tool, instructions come in as user
messages and it answers with the stream's messages, asks for approvals as control requests,
takes the daemon's control requests (settings, interrupt), and writes a transcript and a
session record as Claude Code does. The Codex fake plays Codex
through `denrei hook`, as the plugin does: `codex exec` runs one turn and exits; `codex exec
resume --remote` runs one turn of a thread and exits; `codex queue` runs a turn of the thread
with the message.

A device client (`denrei dev-client`) lists the candidates from a temporary Claude and Codex
history. It launches Claude Code with a model, effort and permission mode, and checks the
process's flags, directory, environment and first instruction; allows an approval for the
session; changes the settings in place; stops a turn; lists the session's slash commands
(from the fake's answer to the SDK's `initialize`), runs a custom command, gets `/context`,
`/usage` and `/btw` as command output (`claude -p`), and compacts the conversation in the
process. The daemon lets go of the idle process (`release_after` is 5 seconds here), and the
next instruction resumes it with `--resume`. `/release` lets go at once, after a turn, or with
an interrupt; each says it has, with the command for the Mac, only once the process has
exited. A session record of another process (a terminal at the Mac) makes instructions
refused until it goes, and lets go of the process when a turn under way ends. Codex launches,
takes its settings with its next wake, lists its skills, runs `/diff`, `/review` and `/compact`,
and is resumed from its history. Then the daemon is killed during a Claude turn: after the
restart the turn shows interrupted and the next instruction resumes the conversation. Last, the
first Claude conversation, ended, is listed with its title and resumed under its own id.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    python3 scripts/launch-e2e.py daemon/target/debug/denrei

No real agent runs. Everything lives in a temporary directory; nothing touches your own denrei,
Claude or Codex setup.
"""

import argparse
import json
import os
import re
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

HOOKS = []  # the hook process running

def hook(event, data):
    p = subprocess.Popen([DENREI, "hook", "--agent", AGENT, event], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    HOOKS[:] = [p]
    stdout, _ = p.communicate(json.dumps(data))
    HOOKS[:] = []
    out = json.loads(stdout) if stdout.strip() else None
    record(hook=event, sid=data.get("session_id"), out=out)
    return out

def detach(args):
    subprocess.Popen([sys.executable, sys.argv[0]] + args, stdin=subprocess.DEVNULL,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)

def blocked(out):
    return bool(out) and out.get("decision") == "block"

BUF = [b""]

def readline(timeout=None):
    """The next line of the input: None at its end, "" when `timeout` passes first."""
    import select
    while b"\n" not in BUF[0]:
        ready, _, _ = select.select([0], [], [], timeout)
        if not ready:
            return ""
        chunk = os.read(0, 65536)
        if not chunk:
            return None
        BUF[0] += chunk
    line, BUF[0] = BUF[0].split(b"\n", 1)
    return line.decode()

def say(v):
    print(json.dumps(v))
    sys.stdout.flush()

def owned(a):
    """`claude -p --input-format stream-json --output-format stream-json`, as the daemon runs
    a device's conversation: instructions come in as user messages, and it answers with the
    stream's messages. `approve: <command>` runs a tool that needs an approval; `slow: ...` a
    turn that runs until it is interrupted or the file `finish` appears; `/compact` compacts."""
    resumed = "--resume" in a
    sid = a[a.index("--resume") + 1] if resumed else a[a.index("--session-id") + 1]
    mode = a[a.index("--permission-mode") + 1] if "--permission-mode" in a else "default"
    mode = "default" if mode == "manual" else mode
    cwd = os.getcwd()
    record(argv=a, cwd=cwd, pid=os.getpid(), sid=sid,
           inherited=sorted(k for k in os.environ if k == "CLAUDECODE" or k.startswith("CLAUDE_CODE_")))
    config = os.environ["CLAUDE_CONFIG_DIR"]
    project = os.path.join(config, "projects", "".join(c if c.isascii() and c.isalnum() else "-" for c in cwd))
    os.makedirs(project, exist_ok=True)
    path = os.path.join(project, sid + ".jsonl")
    if resumed:
        assert os.path.exists(path), path
    elif "--name" in a:
        with open(path, "a") as f:
            f.write(json.dumps({"type": "custom-title", "customTitle": a[a.index("--name") + 1],
                                "sessionId": sid}) + "\n")
    sessions = os.path.join(config, "sessions")
    os.makedirs(sessions, exist_ok=True)
    mine = os.path.join(sessions, f"{os.getpid()}.json")
    with open(mine, "w") as f:
        json.dump({"pid": os.getpid(), "sessionId": sid, "cwd": cwd, "kind": "interactive",
                   "entrypoint": "sdk-cli"}, f)
    def transcript(*lines):
        with open(path, "a") as f:
            for line in lines:
                f.write(json.dumps(line) + "\n")
    hooks = []
    def control(m):
        nonlocal mode
        req = m["request"]
        record(control=req, sid=sid)
        answer = {}
        if req.get("subtype") == "initialize":
            # The hooks the daemon registers are called back for every tool call.
            hooks.extend(i for h in req.get("hooks", {}).get("PreToolUse", [])
                         for i in h["hookCallbackIds"])
            answer = {"claude_code_version": "2.1.354", "current_permission_mode": mode,
                      "pid": os.getpid(), "commands": [], "models": []}
        if req.get("subtype") == "set_permission_mode":
            mode = req["mode"]
            say({"type": "system", "subtype": "status", "permissionMode": mode, "session_id": sid})
        say({"type": "control_response", "response": {"subtype": "success",
                                                       "request_id": m["request_id"],
                                                       "response": answer}})
    def ask(request_id, request):
        """Sends a control request and waits for its answer (None: the input closed)."""
        say({"type": "control_request", "request_id": request_id, "request": request})
        while True:
            line = readline()
            if line is None:
                return None
            m = json.loads(line)
            if m["type"] == "control_request":
                control(m)
            elif m["type"] == "control_response" and m["response"]["request_id"] == request_id:
                return m["response"]
    def reply(text):
        transcript({"type": "assistant", "sessionId": sid, "message": {
            "role": "assistant", "stop_reason": "end_turn", "content": [{"type": "text", "text": text}]}})
        say({"type": "assistant", "parent_tool_use_id": None, "session_id": sid,
             "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
        say({"type": "result", "subtype": "success", "is_error": False, "result": text,
             "session_id": sid})
    try:
        while True:
            line = readline()
            if line is None:
                break
            m = json.loads(line)
            if m["type"] == "control_request":
                control(m)
                continue
            if m["type"] != "user":
                continue
            text = m["message"]["content"]
            record(delivered=text, sid=sid, pid=os.getpid())
            transcript({"type": "user", "cwd": cwd, "sessionId": sid,
                        "message": {"role": "user", "content": text}})
            say({"type": "system", "subtype": "init", "cwd": cwd, "session_id": sid,
                 "permissionMode": mode})
            if text.startswith("/compact"):
                say({"type": "system", "subtype": "compact_boundary", "session_id": sid,
                     "compact_metadata": {"trigger": "manual", "pre_tokens": 27712, "post_tokens": 6840}})
                say({"type": "result", "subtype": "success", "is_error": False, "result": "",
                     "session_id": sid})
            elif text.startswith("approve: "):
                command = text.split(": ", 1)[1]
                tool = {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": command}}
                say({"type": "assistant", "parent_tool_use_id": None, "session_id": sid,
                     "message": {"role": "assistant", "content": [tool]}})
                # Its PreToolUse hook first: the daemon's, called back.
                assert hooks, "no PreToolUse hook registered"
                pre = ask("hook-1", {"subtype": "hook_callback", "callback_id": hooks[0],
                                     "tool_use_id": "toolu_1", "input": {
                    "session_id": sid, "transcript_path": path, "cwd": cwd,
                    "permission_mode": mode, "hook_event_name": "PreToolUse", "tool_name": "Bash",
                    "tool_input": tool["input"], "tool_use_id": "toolu_1"}})
                if pre is None:
                    return
                assert pre["subtype"] == "success", pre
                record(pre_tool_use=pre.get("response"), sid=sid)
                decided = (pre.get("response") or {}).get("hookSpecificOutput", {}).get("permissionDecision")
                if decided == "deny":
                    answer = {"behavior": "deny"}
                else:
                    r = ask("ask-1", {
                        "subtype": "can_use_tool", "tool_name": "Bash", "input": tool["input"],
                        "tool_use_id": "toolu_1", "permission_suggestions": [{
                            "type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": command}],
                            "behavior": "allow", "destination": "localSettings"}]})
                    if r is None:
                        return
                    answer = r["response"]
                record(answer=answer, sid=sid)
                say({"type": "user", "parent_tool_use_id": None, "session_id": sid, "message": {
                    "role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1",
                                                 "content": "ok", "is_error": answer["behavior"] != "allow"}]}})
                reply(f"ran {command}" if answer["behavior"] == "allow" else "it was denied")
            elif text.startswith("slow: "):
                finish = os.path.join(STATE, "finish")
                while True:
                    line = readline(0.1)
                    if line is None:
                        return
                    if line == "":
                        if os.path.exists(finish):
                            os.remove(finish)
                            reply("finished")
                            break
                        continue
                    m = json.loads(line)
                    if m["type"] == "control_request":
                        control(m)
                        if m["request"].get("subtype") == "interrupt":
                            say({"type": "result", "subtype": "error_during_execution",
                                 "is_error": True, "session_id": sid})
                            break
            else:
                reply("done: " + text)
    finally:
        record(exited=sid, pid=os.getpid())
        os.remove(mine)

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
if a[:1] == ["--turn"]:
    codex_turn(*a[1:])
elif AGENT == "claude" and a[:1] == ["-p"] and "--permission-prompt-tool" in a:
    owned(a)
elif AGENT == "claude" and a == ["agents", "--json", "--all"]:
    # No background session runs: the conversations listed are free to resume.
    record(argv=a, cwd=os.getcwd())
    print("[]")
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


def owned_gone(seconds=10):
    """Waits for the fake Claude Code processes to exit (each removes its session record), as
    they do once the daemon closed their input, so the temporary directory can go."""
    sessions = os.path.join(os.environ["CLAUDE_CONFIG_DIR"], "sessions")
    end = time.time() + seconds
    while time.time() < end:
        live = []
        for name in os.listdir(sessions) if os.path.isdir(sessions) else []:
            try:
                os.kill(int(name.split(".")[0]), 0)
                live.append(name)
            except (OSError, ValueError):
                pass
        if not live:
            return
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
    # The daemon reads the histories from these. The fakes write to them as the agents do:
    # Claude Code's transcripts and session records, Codex's rollouts.
    os.environ["CLAUDE_CONFIG_DIR"] = claude_home
    os.environ["CODEX_HOME"] = codex_home
    config = (f"[launch]\nclaude = {json.dumps(os.path.join(bin_dir, 'claude'))}\n"
              f"codex = {json.dumps(os.path.join(bin_dir, 'codex'))}\n"
              'release_after = "5s"\n')
    daemon = Daemon(DENREI, work, config)
    client = None
    holders = []  # the processes that stand in for a terminal at the Mac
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

        # Claude: Claude Code runs as the daemon's own stream-json process.
        def until_all(lines, what, seconds=30):
            want = set(lines)
            def seen(l):
                want.difference_update({w for w in want if l.rstrip().endswith(w)})
                return not want
            until(seen, what, seconds)
        owned_runs = lambda: [r for r in records(log) if "--permission-prompt-tool" in r.get("argv", [])]
        p_runs = lambda: [r for r in records(log) if r.get("argv", [None])[0] == "-p"
                          and "--permission-prompt-tool" not in r["argv"]]
        controls = lambda sub: [r["control"] for r in records(log)
                                if r.get("control", {}).get("subtype") == sub]
        sessions_dir = os.path.join(claude_home, "sessions")

        def exited(pid, what):
            wait_for(log, lambda r: r.get("exited") and r.get("pid") == pid, what)

        def finish():
            open(os.path.join(work, "fake-state", "finish"), "w").close()

        def delivered(text, what):
            return wait_for(log, lambda r: r.get("delivered") == text, what)

        def at_mac(uuid_):
            """A terminal at the Mac opens the conversation: its session record."""
            holder = subprocess.Popen(["/bin/sleep", "600"])
            holders.append(holder)
            path = os.path.join(sessions_dir, f"{holder.pid}.json")
            with open(path, "w") as f:
                json.dump({"pid": holder.pid, "sessionId": uuid_, "cwd": repo, "kind": "interactive",
                           "entrypoint": "cli"}, f)
            def close():
                os.remove(path)
                holder.kill()
                holder.wait()
            return close

        # A. Start: the process runs in the directory with the settings and a name, under a
        # conversation id of its own, and gets the first instruction as it was written.
        send("/launch claude 1 model=opus effort=high mode=plan write the release notes")
        # The launch's first update comes before the result of launch.start.
        line = until(lambda l: "] launch " in l and " starting: " in l, "the launch's first update")
        claude_id = line.split("] launch ", 1)[1].split()[0]
        # Its result and its binding, in either order.
        got = {}
        def bound_and_started(l):
            if l.strip() == f"launch {claude_id} is starting":
                got["started"] = l
            if f"] launch {claude_id} " in l and " bound:" in l:
                got.setdefault("bound", l)
            return len(got) == 2
        until(bound_and_started, "the launch.start result and the Claude binding")
        line = got["bound"]
        session = line.split("→ ", 1)[1].split(";")[0].strip()
        uuid_ = session.split(":", 1)[1]
        claude_session = session
        # No command to open it at the Mac while the daemon runs it.
        assert "at the PC:" not in line, line
        assert "settings: model=opus effort=high mode=plan" in line, line
        run = wait_for(log, lambda r: "--permission-prompt-tool" in r.get("argv", []), "the Claude process")
        assert run["cwd"] == repo and run["sid"] == uuid_, run
        assert run["argv"] == ["-p", "--input-format", "stream-json", "--output-format", "stream-json",
                               "--verbose", "--permission-prompt-tool", "stdio", "--session-id", uuid_,
                               "--name", "write the release notes", "--model", "opus", "--effort",
                               "high", "--permission-mode", "plan"], run
        assert run["inherited"] == [], run
        pid = run["pid"]
        got = delivered("write the release notes", "the first instruction")
        assert got["pid"] == pid, got
        send(f"/use {session}")
        send("/ls")
        until(lambda l: uuid_[:8] in l and "held=daemon" in l, "the conversation held by the daemon", 10)
        print("a Claude launch ran its own process with the settings and got its instruction")

        # B. An approval, allowed for the session: the rule Claude Code suggested goes back.
        # The tool call went through the daemon's PreToolUse hook first, which let it ask.
        send("approve: npm test")
        until(lambda l: "⚠ approval #" in l, "the approval")
        pre = wait_for(log, lambda r: "pre_tool_use" in r, "the PreToolUse hook's answer")["pre_tool_use"]
        assert "permissionDecision" not in pre.get("hookSpecificOutput", {}), pre
        send("/allow-session")
        answer = wait_for(log, lambda r: "answer" in r, "the approval's answer")["answer"]
        assert answer["behavior"] == "allow" and answer["updatedInput"] == {"command": "npm test"}, answer
        assert answer["updatedPermissions"][0]["rules"] == [{"toolName": "Bash", "ruleContent": "npm test"}], answer
        delivered("approve: npm test", "the approved instruction")
        print("an approval was allowed for the session, with the rule Claude Code suggested")

        # C. New settings apply in place, to the running process.
        send("/settings model=sonnet effort=low mode=acceptEdits")
        # Its result, the notice and the session's new settings, in any order.
        until_all(["ok: Claude Code runs with the new settings.",
                   "! Info: Claude Code runs with the new settings.",
                   "] settings: model=sonnet effort=low mode=acceptEdits"], "the new settings", 10)
        wait_for(log, lambda r: r.get("control", {}).get("subtype") == "set_permission_mode", "the mode")
        assert controls("set_model") == [{"subtype": "set_model", "model": "sonnet"}], controls("set_model")
        assert controls("apply_flag_settings") == [{"subtype": "apply_flag_settings",
                                                    "settings": {"effortLevel": "low"}}]
        assert controls("set_permission_mode") == [{"subtype": "set_permission_mode",
                                                    "mode": "acceptEdits"}]
        assert len(owned_runs()) == 1, owned_runs()
        print("new settings applied in place, without a restart")

        # D. Stop: the turn is interrupted; the process stays.
        send("slow: a long job")
        delivered("slow: a long job", "the slow instruction")
        send("/stop")
        wait_for(log, lambda r: r.get("control", {}).get("subtype") == "interrupt", "the interrupt")
        until(lambda l: "turn: Idle" in l, "the turn over after the stop")
        assert len(owned_runs()) == 1 and not [r for r in records(log) if r.get("exited")]
        print("Stop interrupted the turn")

        # E. Slash commands: the list from Claude Code's answer to initialize, run in the
        # session's directory, with the built-ins devices are offered and how each runs.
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
        delivered("/hello Carol", "the command delivered")
        send("/run sub:deep")
        until(lambda l: "error (bad_command): the agent can't run this command from a device" in l,
              "a command only the user may run refused", 10)
        print("a custom command went to the model; one it can't run was refused")
        send("/cmd context")
        until(lambda l: l.strip() == "ok: running; what it says follows in the session", "the context result", 10)
        until(lambda l: l.strip() == "**Tokens:** 27.7k / 200k (14%)", "the context output")
        ctx = p_runs()[-1]
        assert ctx["cwd"] == repo and ctx["argv"][-4:] == ["--resume", uuid_, "--fork-session", "/context"], ctx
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
        assert btw["argv"][-4:-1] == ["--resume", uuid_, "--fork-session"], btw
        assert btw["argv"][-1].endswith("\n\nwhere is the config?"), btw
        assert "--no-session-persistence" in btw["argv"], btw
        print("/context, /usage and /btw came back as command output")
        # /compact: the process runs it as its next input.
        send("/cmd compact keep the API decisions")
        until(lambda l: l.strip() == "ok: compacting", "the compact result", 10)
        until(lambda l: l.rstrip().endswith("! Info: Compacted the conversation: 27.7k → 6.8k tokens."),
              "the compaction's notice")
        delivered("/compact keep the API decisions", "the compaction")
        send("what changed?")
        delivered("what changed?", "the instruction after the compaction")
        assert len(owned_runs()) == 1, owned_runs()
        print("/compact ran in the process; the next instruction followed")

        # F. Idle: the daemon lets go of the process; the next instruction starts it again,
        # with --resume and the settings the launch has.
        until(lambda l: "held: released" in l, "the idle release", 30)
        exited(pid, "the process let go of when idle")
        send("are you back?")
        until_all(["ok: queued; starting Claude Code to deliver it", "held: daemon"], "the restart's result", 10)
        got = delivered("are you back?", "the instruction after the release")
        run = owned_runs()[-1]
        assert got["pid"] == run["pid"] != pid, (got, run)
        assert run["argv"][8:] == ["--resume", uuid_, "--model", "sonnet", "--effort", "low",
                                   "--permission-mode", "acceptEdits"], run
        pid = run["pid"]
        print("an idle process was let go of, and the next instruction resumed the conversation")

        # I. Release: idle, once the process has exited (said by a notice); then nothing to let
        # go of.
        released = f"denrei let go of the conversation; continue it at the Mac with claude --resume {uuid_}"
        let_go = f"ok: {released}"
        releasing = "ok: denrei is letting go of the conversation; continue it at the Mac once it says it has"
        # The notice says it without the command, which would go stale in the timeline.
        said = "! Info: denrei let go of the conversation; you can continue it at the Mac"
        send("/release")
        until(lambda l: l.strip() == releasing, "the release's result", 10)
        until_all([said, "held: released"], "the release", 10)
        exited(pid, "the released process")
        send("/release")
        until(lambda l: l.strip() == let_go, "the release of a released conversation", 10)
        # During a turn: after it; instructions meanwhile are refused.
        send("slow: the release")
        got = delivered("slow: the release", "the slow instruction")
        pid = got["pid"]
        send("/release")
        until(lambda l: l.strip() == "ok: denrei lets go of the conversation when this turn ends; continue it at "
              "the Mac once it says it has", "the release after the turn", 10)
        send("one more")
        until(lambda l: "error (busy): denrei lets go of this conversation when its turn ends" in l,
              "the instruction refused while letting go", 10)
        finish()
        until_all([said, "held: released"], "released after the turn", 10)
        exited(pid, "the process let go of after the turn")
        # With an interrupt.
        send("slow: the interrupted release")
        got = delivered("slow: the interrupted release", "the slow instruction")
        pid = got["pid"]
        interrupts = len(controls("interrupt"))
        send("/release interrupt")
        until(lambda l: l.strip() == releasing, "the interrupting release's result", 10)
        until_all([said, "held: released"], "the release with an interrupt", 10)
        exited(pid, "the process let go of with an interrupt")
        assert len(controls("interrupt")) == interrupts + 1, controls("interrupt")
        print("/release let go of the conversation: at once, after the turn, or with an interrupt")

        # G. Opened at the Mac while released: instructions are refused, and the history
        # says where it is.
        close = at_mac(uuid_)
        until(lambda l: "held: mac" in l, "the conversation at the Mac", 10)
        send("are you there?")
        until(lambda l: "error (at_mac): the conversation is open at the Mac; close it there, then send again" in l,
              "the instruction refused at the Mac", 10)
        send("/history claude 1")
        line = until(lambda l: l.strip().startswith("1. "), "the Claude history")
        assert f"{uuid_} write the release notes" in line and "at the Mac" in line, line
        close()
        until(lambda l: "held: released" in l, "the conversation closed at the Mac", 10)
        print("a conversation opened at the Mac refused instructions until it was closed there")

        # H. Opened at the Mac during a turn: the turn ends, then the process goes.
        send("slow: the Mac")
        got = delivered("slow: the Mac", "the slow instruction")
        pid = got["pid"]
        close = at_mac(uuid_)
        until(lambda l: l.rstrip().endswith("The conversation was opened at the Mac. denrei lets go of it when "
                                            "this turn ends, and refuses instructions from devices until it is "
                                            "closed there."), "the notice", 10)
        send("not now")
        until(lambda l: "error (at_mac)" in l, "the instruction refused during the turn", 10)
        finish()
        exited(pid, "the process let go of after the turn at the Mac")
        until(lambda l: "held: mac" in l, "at the Mac after the turn", 10)
        close()
        until(lambda l: "held: released" in l, "closed at the Mac", 10)
        send("back on the phone")
        got = delivered("back on the phone", "the instruction after the Mac")
        pid = got["pid"]
        print("a conversation opened at the Mac during a turn was let go of when the turn ended")

        # K. End: the process ends.
        send(f"/end {claude_id}")
        until(lambda l: f"] launch {claude_id} " in l and " ended:" in l, "the end")
        exited(pid, "the ended process")
        print("End ended the process")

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

        # J. The daemon dies during a turn: the process ends with it; after the restart the
        # turn shows interrupted, and the next instruction resumes the conversation.
        send("/candidates claude")
        until(lambda l: l.strip().startswith("1."), "the Claude candidates again")
        send("/launch claude 1 slow: say hello")
        line = until(lambda l: "] launch " in l and " starting: " in l, "the second Claude launch")
        crash_id = line.split("] launch ", 1)[1].split()[0]
        line = until(lambda l: f"] launch {crash_id} " in l and " bound:" in l, "its binding")
        session2 = line.split("→ ", 1)[1].split(";")[0].strip()
        uuid2 = session2.split(":", 1)[1]
        got = delivered("slow: say hello", "its first instruction")
        client.kill()
        client = None
        daemon.proc.kill()
        daemon.proc.wait()
        exited(got["pid"], "the process ended with the daemon")
        daemon.restart()
        client = spawn([DENREI, "dev-client", "--device", "--addr", daemon.addr, "--history", "20"], env)
        # The notice, among the events the client is sent as it connects.
        until(lambda l: l.rstrip().endswith("The turn was interrupted: the denrei daemon restarted."),
              "the interrupted turn's notice")
        # Shown free only once the watcher has looked for the conversation since the restart.
        until(lambda l: uuid2[:8] in l and "held: released" in l, "the first look after the restart", 10)
        send(f"/use {session2}")
        send("/ls")
        until(lambda l: uuid2[:8] in l and "turn=Idle" in l and "held=released" in l, "the turn over after the restart", 10)
        send("after the restart")
        until(lambda l: "ok: queued; starting Claude Code to deliver it" in l, "the instruction's result", 10)
        got = delivered("after the restart", "the instruction after the restart")
        run = owned_runs()[-1]
        assert run["argv"][8:10] == ["--resume", uuid2] and got["pid"] == run["pid"], run
        send(f"/end {crash_id}")
        until(lambda l: f"] launch {crash_id} " in l and " ended:" in l, "the second launch's end")
        exited(run["pid"], "the second launch's process")
        print("after the daemon died mid-turn, the turn showed interrupted and the conversation resumed")

        # L. Resume the first conversation, closed: listed with its title, continued under
        # its own id with --resume and, of its settings, only the permission mode, which every
        # start names.
        send("/candidates claude")
        until(lambda l: l.strip().startswith("1."), "the Claude candidates again")
        send("/history claude 1")
        line = until(lambda l: f" {uuid_} " in l, "the first conversation in the history")
        n = line.strip().split(".", 1)[0]
        assert "write the release notes" in line and "running" not in line and "at the Mac" not in line, line
        send(f"/resume claude 1 {n} pick it up")
        line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the Claude resume's launch")
        resumed_id = line.split()[1]
        line = until(lambda l: f"] launch {resumed_id} " in l and " bound:" in l, "the Claude resume binding")
        assert line.rstrip().endswith(f"→ {claude_session}"), line
        got = delivered("pick it up", "the resumed Claude instruction")
        run = owned_runs()[-1]
        assert run["argv"][8:] == ["--resume", uuid_, "--permission-mode", "default"] and run["sid"] == uuid_, run
        send(f"/end {resumed_id}")
        until(lambda l: f"] launch {resumed_id} " in l and " ended:" in l, "the resumed Claude launch's end")
        print("a closed Claude conversation was listed with its title and resumed, and got its instruction")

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
        # Claude Code's processes end with the daemon, as their input closes.
        for holder in holders:
            holder.kill()
            holder.wait()
        daemon.stop()
        owned_gone()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of launching from a device.")
    parser.add_argument("denrei", help="the denrei binary")
    DENREI = os.path.abspath(parser.parse_args().denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-e2e-") as work:
        main(work)
