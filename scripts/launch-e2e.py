#!/usr/bin/env python3
"""End-to-end check of launching sessions from a device, with fake agents.

Runs a daemon whose `claude` and `codex` commands are fakes written by this script. The fakes
record how the daemon runs them. The Claude fake plays the daemon's own Claude Code process,
`claude -p --input-format stream-json --output-format stream-json --permission-prompt-tool
stdio`: it answers the daemon's `initialize` (its version and permission mode) and calls back
the PreToolUse hook the daemon registers there before each tool, instructions come in as user
messages and it answers with the stream's messages, asks for approvals as control requests,
takes the daemon's control requests (settings, interrupt), and writes a transcript and a
session record as Claude Code does. The Codex fake plays Codex's resident app-server, which
the daemon reaches through `codex app-server proxy`: it starts and resumes threads, runs
turns, asks for approvals, compacts, and keeps its threads across connections and a daemon
restart.

A device client (`denrei dev-client`) lists the candidates from a temporary Claude and Codex
history. It launches Claude Code with a model, effort and permission mode, and checks the
process's flags, directory, environment and first instruction; allows an approval for the
session; changes the settings in place; stops a turn; lists the session's slash commands
(from the fake's answer to the SDK's `initialize`), runs a custom command, gets `/context`,
`/usage` and `/btw` as command output (`claude -p`), and compacts the conversation in the
process. The daemon lets go of the idle process (`release_after` is 5 seconds here), and the
next instruction resumes it with `--resume`. `/release` lets go at once, after a turn, or with
an interrupt; the session shows it released, and a release then gives the command for the
Mac, only once the process has exited. A session record of another process (a terminal at
the Mac) has the daemon show the turns written to the transcript meanwhile as the PC's, and
keep instructions queued until it goes, then start its process and deliver them; it lets go
of the process when a turn under way ends. `denrei resume`
lists the conversation, hands it over during a turn only with `--interrupt`, and runs `claude
--resume` in its directory once the process has exited. Codex launches a
thread; instructions sent during a turn follow it in order; an approval is answered from the
device, and one answered at the Mac closes on it; Stop interrupts the turn; new settings go
with the next turn; it lists its skills, runs `/diff`, `/review` and `/compact`; a turn goes on
across a daemon restart and is followed again; and the thread is resumed from its history,
once refused while the Codex app has it open. Then the daemon is killed during a Claude turn:
after the restart the turn shows interrupted and the next instruction resumes the
conversation. Last, the first Claude conversation, ended, is listed with its title and resumed
under its own id.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    python3 scripts/launch-e2e.py daemon/target/debug/denrei

No real agent runs. Everything lives in a temporary directory; nothing touches your own denrei,
Claude or Codex setup.
"""

import argparse
import json
import os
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
            # The hooks the daemon registers are called back for every tool call. Sent again,
            # to ask what is under way in the idle process, it replaces them.
            hooks[:] = [i for h in req.get("hooks", {}).get("PreToolUse", [])
                        for i in h["hookCallbackIds"]]
            answer = {"claude_code_version": "2.1.354", "current_permission_mode": mode,
                      "pid": os.getpid(), "commands": [], "models": [],
                      "work_in_flight": {"background_tasks": 0, "session_crons": 0,
                                         "session_cron_list": [], "busy": False}}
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

a = sys.argv[1:]
if AGENT == "claude" and a[:1] == ["-p"] and "--permission-prompt-tool" in a:
    owned(a)
elif AGENT == "claude" and a[:1] == ["--resume"]:
    # A terminal at the Mac opens the conversation (`denrei resume`): its session record,
    # for long enough that the daemon's watcher sees it, then it is closed.
    record(argv=a, cwd=os.getcwd(), terminal=True,
           config=os.environ.get("CLAUDE_CONFIG_DIR"))
    mine = os.path.join(os.environ["CLAUDE_CONFIG_DIR"], "sessions", f"{os.getpid()}.json")
    with open(mine, "w") as f:
        json.dump({"pid": os.getpid(), "sessionId": a[1], "cwd": os.getcwd(), "kind": "interactive",
                   "entrypoint": "cli"}, f)
    time.sleep(5)
    os.remove(mine)
elif AGENT == "claude" and a == ["agents", "--json", "--all"]:
    # No background session runs: the conversations listed are free to resume.
    record(argv=a, cwd=os.getcwd())
    print("[]")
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
    # The resident app-server, through its proxy: a WebSocket on stdio. The threads live in
    # STATE (a file per thread, which `thread/list` reads too), so that each connection
    # (each proxy the daemon runs) sees the same ones. A turn's instruction says what it
    # does, as for the Claude fake: `approve: <command>` asks for an approval a device
    # answers; `mac-approves: <command>` asks for one a terminal at the Mac answers;
    # `slow: ...` runs until it is interrupted or the file `finish` appears, and goes on
    # without the connection. `STATE/<thread>.desktop` makes the thread the Codex app's.
    import base64, hashlib, queue, struct, threading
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
    inbox = queue.Queue()
    def reader():
        while True:
            h = rd.read(2)
            if len(h) < 2:
                break
            op, n = h[0] & 15, h[1] & 127
            if n == 126:
                n = struct.unpack(">H", rd.read(2))[0]
            elif n == 127:
                n = struct.unpack(">Q", rd.read(8))[0]
            mask = rd.read(4) if h[1] & 128 else bytes(4)
            data = bytes(b ^ mask[i % 4] for i, b in enumerate(rd.read(n)))
            if op == 8:
                break
            if op in (1, 2):
                inbox.put(json.loads(data))
        inbox.put(None)
    threading.Thread(target=reader, daemon=True).start()
    def send(v):
        data = json.dumps(v).encode()
        n = len(data)
        head = bytes([0x81, n]) if n < 126 else (bytes([0x81, 126]) + struct.pack(">H", n) if n < 65536
                                                  else bytes([0x81, 127]) + struct.pack(">Q", n))
        wr.write(head + data)
        wr.flush()
    def note(method, **params):
        send({"method": method, "params": params})
    state = lambda t: os.path.join(STATE, t)
    def answer_of(t, status):
        info = json.load(open(state(t)))
        return {"thread": {"id": t, "path": info["rollout"], "status": {"type": status},
                           "environments": [{"environmentId": "local", "cwd": info["cwd"],
                                             "runtimeWorkspaceRoots": [info["cwd"]]}]},
                "model": "gpt-test", "reasoningEffort": "low", "cwd": info["cwd"],
                "approvalPolicy": "on-request",
                "sandbox": {"type": "workspaceWrite", "writableRoots": [], "networkAccess": False}}
    thread, turn, ask_id = None, None, [1000]
    # What the thread runs with, as the last turn or settings update named it.
    current = {"model": "gpt-test", "effort": "low"}
    def end_turn(status="completed", said=None):
        global turn
        if said:
            note("item/completed", threadId=thread, turnId=turn["id"],
                 item={"type": "agentMessage", "id": "m-" + turn["id"], "text": said})
        note("turn/completed", threadId=thread, turn={"id": turn["id"], "status": status})
        if os.path.exists(state(thread) + ".turn"):
            os.remove(state(thread) + ".turn")
        turn = None
    def ask(method, **params):
        ask_id[0] += 1
        send({"id": ask_id[0], "method": method, "params": dict(threadId=thread, turnId=turn["id"], **params)})
        return ask_id[0]
    def begin(t):
        """What turn `t` does first."""
        text = t["text"]
        if text.startswith("approve: ") or text.startswith("mac-approves: "):
            command = text.split(": ", 1)[1]
            note("item/started", threadId=thread, turnId=t["id"], item={
                "type": "commandExecution", "id": "c-" + t["id"], "command": command, "status": "inProgress"})
            t["asked"] = ask("item/commandExecution/requestApproval", itemId="c-" + t["id"],
                             command=command, cwd=os.getcwd())
            if text.startswith("mac-approves: "):
                t["resolve_at"] = time.time() + 2
        elif text.startswith("slow: "):
            with open(state(thread) + ".turn", "w") as f:
                f.write(t["id"])
        else:
            end_turn(said="done: " + text)
    while True:
        try:
            m = inbox.get(timeout=0.1)
        except queue.Empty:
            m = ""
        if m is None:
            break
        if m == "":
            if turn and turn.get("resolve_at") and time.time() >= turn["resolve_at"]:
                # A terminal at the Mac answered first.
                record(resolved_elsewhere=turn["asked"])
                note("serverRequest/resolved", threadId=thread, requestId=turn["asked"])
                note("item/completed", threadId=thread, turnId=turn["id"], item={
                    "type": "commandExecution", "id": "c-" + turn["id"], "status": "completed"})
                end_turn(said="ran it, approved at the Mac")
            elif turn and turn["text"].startswith("slow: ") and os.path.exists(os.path.join(STATE, "finish")):
                os.remove(os.path.join(STATE, "finish"))
                end_turn(said="finished")
            continue
        method, mid, p = m.get("method"), m.get("id"), m.get("params") or {}
        if method is None:
            # The daemon's answer to a request of the fake's.
            if turn and mid == turn.get("asked"):
                record(answer=m.get("result"), sid=thread)
                note("serverRequest/resolved", threadId=thread, requestId=mid)
                accepted = (m.get("result") or {}).get("decision") == "accept"
                # Which answer counted is told by the item's end.
                note("item/completed", threadId=thread, turnId=turn["id"], item={
                    "type": "commandExecution", "id": "c-" + turn["id"],
                    "status": "completed" if accepted else "declined"})
                end_turn(said="ran it" if accepted else "it was declined")
            continue
        if method == "initialize":
            caps = p.get("capabilities") or {}
            record(experimental=bool(caps.get("experimentalApi")))
            send({"id": mid, "result": {"userAgent": "codex_cli_rs/0.179.0 (fake)"}})
        elif method == "initialized":
            pass
        elif method == "thread/start":
            record(thread_start=p)
            thread = str(uuid.uuid4())
            day = os.path.join(os.environ["CODEX_HOME"], "sessions", "2026", "12", "22")
            os.makedirs(day, exist_ok=True)
            rollout = os.path.join(day, f"rollout-2026-12-22T00-00-00-{thread}.jsonl")
            with open(rollout, "w") as f:
                f.write(json.dumps({"type": "session_meta", "payload": {"id": thread, "cwd": p["cwd"]}}) + "\n")
            with open(state(thread), "w") as f:
                json.dump({"cwd": p["cwd"], "rollout": rollout}, f)
            send({"id": mid, "result": answer_of(thread, "idle")})
        elif method == "thread/read":
            record(read=p)
            t = p["threadId"]
            busy = os.path.exists(state(t) + ".turn") or (t == thread and turn is not None)
            loaded = t == thread
            status = "active" if busy else ("idle" if loaded else "notLoaded")
            read = {"id": t, "status": {"type": status}, "model": current["model"],
                    "reasoningEffort": current["effort"]}
            if os.path.exists(state(t)):
                # Where the thread runs, as Codex reads it.
                cwd = json.load(open(state(t)))["cwd"]
                read["cwd"] = cwd
                read["environments"] = [{"environmentId": "local", "cwd": cwd,
                                         "runtimeWorkspaceRoots": [cwd]}]
            send({"id": mid, "result": {"thread": read}})
        elif method == "thread/resume":
            t = p["threadId"]
            record(resume=p)
            if os.path.exists(state(t) + ".desktop"):
                send({"id": mid, "error": {"code": -32600, "message": f"thread {t} already has an active writer"}})
                continue
            thread = t
            running = state(t) + ".turn"
            if os.path.exists(running):
                # A slow turn that went on without the connection.
                turn = {"id": open(running).read(), "text": "slow: (still)"}
            send({"id": mid, "result": answer_of(t, "active" if turn else "idle")})
        elif method == "thread/turns/list":
            record(turns_list=p)
            running = [{"id": turn["id"], "status": "inProgress", "items": []}] if turn else []
            send({"id": mid, "result": {"data": running, "nextCursor": None}})
        elif method == "thread/name/set":
            record(name=p)
            send({"id": mid, "result": {}})
        elif method == "turn/start":
            record(turn_start=p)
            current.update({k: p[k] for k in ("model", "effort") if p.get(k)})
            text = p["input"][0]["text"]
            record(delivered=text, sid=thread)
            turn = {"id": str(uuid.uuid4()), "text": text}
            send({"id": mid, "result": {"turn": {"id": turn["id"], "status": "inProgress", "items": []}}})
            note("turn/started", threadId=thread, turn={"id": turn["id"], "status": "inProgress"})
            begin(turn)
        elif method == "turn/interrupt":
            record(interrupt=p)
            send({"id": mid, "result": {}})
            if turn and turn["id"] == p.get("turnId"):
                end_turn(status="interrupted")
        elif method == "thread/settings/update":
            record(settings_update=p)
            current.update({k: p[k] for k in ("model", "effort") if p.get(k)})
            # Codex reports the thread's settings as they now are, then answers.
            note("thread/settings/updated", threadId=p["threadId"], threadSettings={
                k: p.get(k) for k in ("cwd", "approvalPolicy", "approvalsReviewer", "sandboxPolicy",
                                      "model", "effort", "collaborationMode", "environments")})
            send({"id": mid, "result": {}})
        elif method == "thread/compact/start":
            record(compact=p["threadId"])
            send({"id": mid, "result": {}})
            note("turn/started", threadId=thread, turn={"id": "k1", "status": "inProgress"})
            note("item/completed", threadId=thread, turnId="k1",
                 item={"type": "contextCompaction", "id": "k1-i"})
            note("turn/completed", threadId=thread, turn={"id": "k1", "status": "completed"})
        elif method == "thread/unsubscribe":
            record(unsubscribe=p["threadId"])
            send({"id": mid, "result": {"status": "unsubscribed"}})
        else:
            record(rpc=method, unknown=True)
            send({"id": mid, "error": {"code": -32601, "message": "unknown method"}})
elif AGENT == "codex" and a[:3] == ["app-server", "daemon", "start"]:
    record(argv=a)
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

        def typed_at_mac(uuid_, prompt, answer):
            """The terminal at the Mac takes a turn: its records in the conversation's transcript."""
            projects = os.path.join(claude_home, "projects")
            [path] = [os.path.join(projects, d, f"{uuid_}.jsonl") for d in os.listdir(projects)
                      if os.path.exists(os.path.join(projects, d, f"{uuid_}.jsonl"))]
            with open(path, "a") as f:
                for rec in ({"type": "user", "sessionId": uuid_,
                             "message": {"role": "user", "content": prompt}},
                            {"type": "assistant", "sessionId": uuid_,
                             "message": {"role": "assistant", "stop_reason": "end_turn",
                                         "content": [{"type": "text", "text": answer}]}}):
                    f.write(json.dumps(rec) + "\n")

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

        # I. Release: idle, shown released once the process has exited, with no notice; then
        # nothing to let go of.
        released = f"denrei let go of the conversation; continue it at the Mac with claude --resume {uuid_}"
        let_go = f"ok: {released}"
        releasing = "ok: denrei is letting go of the conversation; continue it at the Mac once it says it has"
        send("/release")
        until(lambda l: l.strip() == releasing, "the release's result", 10)
        until(lambda l: "held: released" in l, "the release", 10)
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
        until(lambda l: "held: released" in l, "released after the turn", 10)
        exited(pid, "the process let go of after the turn")
        # With an interrupt.
        send("slow: the interrupted release")
        got = delivered("slow: the interrupted release", "the slow instruction")
        pid = got["pid"]
        interrupts = len(controls("interrupt"))
        send("/release interrupt")
        until(lambda l: l.strip() == releasing, "the interrupting release's result", 10)
        until(lambda l: "held: released" in l, "the release with an interrupt", 10)
        exited(pid, "the process let go of with an interrupt")
        assert len(controls("interrupt")) == interrupts + 1, controls("interrupt")
        print("/release let go of the conversation: at once, after the turn, or with an interrupt")

        # G. Opened at the Mac while released: its turns there show as the PC's, an instruction
        # waits, and the history says where it is. Closed there, the daemon takes it up again,
        # without showing the Mac's turn twice, and delivers what waited.
        close = at_mac(uuid_)
        until(lambda l: "held: mac" in l, "the conversation at the Mac", 10)
        typed_at_mac(uuid_, "typed at the Mac", "Answered at the Mac.")
        until_all(["you (Pc): typed at the Mac", "◆ Answered at the Mac."], "the Mac's turn shown", 10)
        send("are you there?")
        until(lambda l: l.strip() == "ok: queued; it will be delivered once the conversation is closed at the Mac",
              "the instruction queued at the Mac", 10)
        send("/history claude 1")
        line = until(lambda l: l.strip().startswith("1. "), "the Claude history")
        assert f"{uuid_} write the release notes" in line and "at the Mac" in line, line
        close()
        def once(l):
            assert not l.rstrip().endswith("you (Pc): typed at the Mac"), l
            return l.rstrip().endswith("you (Device): are you there?")
        until(once, "the instruction that waited, delivered", 10)
        got = delivered("are you there?", "the instruction that waited for the Mac")
        pid = got["pid"]
        print("a conversation opened at the Mac showed its turns there, and took what waited once closed")

        # H. Opened at the Mac during a turn: the turn ends, then the process goes.
        send("slow: the Mac")
        got = delivered("slow: the Mac", "the slow instruction")
        pid = got["pid"]
        close = at_mac(uuid_)
        until(lambda l: l.rstrip().endswith("The conversation was opened at the Mac. It goes on there once "
                                            "this turn ends; instructions from devices wait until it is closed "
                                            "there."), "the notice", 10)
        send("not now")
        until(lambda l: l.strip() == "ok: queued; it will be delivered once the conversation is closed at the Mac",
              "the instruction queued during the turn", 10)
        finish()
        exited(pid, "the process let go of after the turn at the Mac")
        until(lambda l: "held: mac" in l, "at the Mac after the turn", 10)
        close()
        got = delivered("not now", "the instruction after the Mac")
        pid = got["pid"]
        print("a conversation opened at the Mac during a turn was let go of when the turn ended")

        # J. `denrei resume` at the Mac lists the conversation; during a turn it lets go of
        # nothing unless asked to interrupt, and then runs `claude --resume` in the
        # conversation's directory once the process has exited.
        send("slow: the terminal")
        got = delivered("slow: the terminal", "the slow instruction")
        pid = got["pid"]
        r = daemon.run(["resume"])
        assert r.returncode == 0 and "write the release notes" in r.stdout \
            and "running a turn on e2e-device" in r.stdout and uuid_[:8] in r.stdout, r
        r = daemon.run(["resume", uuid_])
        assert r.returncode == 1 and "--interrupt" in r.stderr, r
        interrupts = len(controls("interrupt"))
        r = daemon.run(["resume", uuid_[:8], "--interrupt"])
        assert r.returncode == 0, r
        exited(pid, "the process let go of for the terminal")
        assert len(controls("interrupt")) == interrupts + 1, controls("interrupt")
        opened = [x for x in records(log) if x.get("terminal")]
        assert len(opened) == 1 and opened[0]["argv"] == ["--resume", uuid_] \
            and opened[0]["cwd"] == repo and opened[0]["config"] == claude_home, opened
        until(lambda l: "held: mac" in l, "the terminal's process seen", 10)
        until(lambda l: "held: released" in l, "the terminal closed", 10)
        assert "opens here" in daemon.run(["resume"]).stdout
        send("back from the terminal")
        got = delivered("back from the terminal", "the instruction after the terminal")
        pid = got["pid"]
        print("denrei resume listed the conversation, handed it over with an interrupt of its turn, and opened it")

        # K. End: the process ends.
        send(f"/end {claude_id}")
        until(lambda l: f"] launch {claude_id} " in l and " ended:" in l, "the end")
        exited(pid, "the ended process")
        print("End ended the process")

        # Codex: a thread on its resident app-server, which the daemon talks to through
        # `codex app-server proxy`. It binds once Codex has started the thread, which is named
        # after the instruction, and its turn takes the instruction as written.
        codex_runs = lambda key: [r[key] for r in records(log) if key in r and r["agent"] == "codex"]
        send("/candidates codex repo")
        until(lambda l: l.strip().startswith("1."), "the Codex candidates")
        send("/launch codex 1 add a test")
        line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the Codex launch id")
        codex_id = line.split()[1]
        line = until(lambda l: f"] launch {codex_id} " in l and " bound:" in l, "the Codex binding")
        assert "codex resume " in line, line
        session = line.split("→ ", 1)[1].split(";")[0].strip()
        thread = session.split(":", 1)[1]
        got = wait_for(log, lambda r: r.get("delivered") == "add a test" and r["agent"] == "codex",
                       "the Codex instruction")
        assert got["sid"] == thread, got
        assert codex_runs("thread_start")[-1] == {"cwd": repo, "serviceName": "denrei"}, codex_runs("thread_start")
        assert codex_runs("name")[-1] == {"threadId": thread, "name": "add a test"}
        started = codex_runs("turn_start")[-1]
        assert started["approvalPolicy"] == "on-request" and started["sandboxPolicy"]["type"] == "workspaceWrite", started
        assert started["approvalsReviewer"] == "user", started
        # It runs in the session's directory alone.
        assert (started["cwd"], started["runtimeWorkspaceRoots"]) == (repo, [repo]), started
        # Each instruction is sent once the thread is read idle.
        assert codex_runs("read")[-1] == {"threadId": thread, "includeTurns": False}
        assert codex_runs("experimental")[-1] is True
        assert [r for r in records(log) if r.get("argv") == ["app-server", "proxy"]][-1]["cwd"] == repo
        assert [r for r in records(log) if r.get("argv", [None])[:3] == ["app-server", "daemon", "start"]]
        assert not [r for r in records(log) if r.get("argv", [None])[0] in ("exec", "queue")]
        print("a Codex launch started a thread on the app-server, bound, and its turn took the instruction")
        send(f"/use {session}")
        # Instructions during a turn wait for it, and follow in order.
        send("slow: build it")
        wait_for(log, lambda r: r.get("delivered") == "slow: build it", "the slow Codex turn")
        send("then lint")
        send("then test")
        time.sleep(0.5)
        assert "then lint" not in [r.get("delivered") for r in records(log)]
        finish()
        wait_for(log, lambda r: r.get("delivered") == "then test", "the queued Codex instructions")
        order = [r["delivered"] for r in records(log) if r.get("delivered") and r["agent"] == "codex"]
        assert order[-3:] == ["slow: build it", "then lint", "then test"], order
        print("instructions sent during a Codex turn waited for it and followed in order")
        # An approval, answered from the device.
        send("approve: npm test")
        until(lambda l: "⚠ approval #" in l and "npm test" in l, "the Codex approval")
        send("/allow")
        answer = wait_for(log, lambda r: "answer" in r and r["agent"] == "codex", "the Codex approval's answer")
        assert answer["answer"] == {"decision": "accept"}, answer
        # One a terminal at the Mac answers first: closed on the device.
        send("mac-approves: make deploy")
        until(lambda l: "⚠ approval #" in l and "make deploy" in l, "the approval the Mac answers")
        until(lambda l: "approval #" in l and "by pc" in l, "the approval closed when the Mac answered", 10)
        wait_for(log, lambda r: "resolved_elsewhere" in r, "the Mac's answer")
        assert len([r for r in records(log) if "answer" in r and r["agent"] == "codex"]) == 1
        print("a Codex approval was answered from the device; one answered at the Mac closed on it")
        # Stop: the turn is interrupted.
        send("slow: a long Codex job")
        wait_for(log, lambda r: r.get("delivered") == "slow: a long Codex job", "the long Codex turn")
        send("/stop")
        interrupt = wait_for(log, lambda r: "interrupt" in r, "the Codex interrupt")["interrupt"]
        assert interrupt["threadId"] == thread, interrupt
        until(lambda l: "turn: Idle" in l, "the Codex turn over after the stop")
        print("Stop interrupted the Codex turn")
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
        # New settings go with the next turn, which names them all.
        send("/settings model=gpt-test-2 effort=persistent mode=plan")
        until(lambda l: l.strip().startswith("ok: ") and "next turn" in l, "the Codex launch.settings result", 10)
        send("run the tests")
        wait_for(log, lambda r: r.get("delivered") == "run the tests", "the instruction with the new settings")
        started = codex_runs("turn_start")[-1]
        assert (started["model"], started["effort"]) == ("gpt-test-2", "persistent"), started
        assert (started["approvalPolicy"], started["approvalsReviewer"]) == ("on-request", "user"), started
        assert started["sandboxPolicy"]["type"] == "workspaceWrite", started
        assert started["collaborationMode"] == {"mode": "plan", "settings": {
            "model": "gpt-test-2", "reasoning_effort": "persistent", "developer_instructions": None}}, started
        print("new Codex settings went with the next turn")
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
        wait_for(log, lambda r: r.get("delivered") == "$cgreet Frank", "the Codex skill delivered")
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
        # /compact: on the thread, in turn with what is queued.
        send("/cmd compact")
        until(lambda l: l.strip() == "ok: compacting", "the Codex compact result", 10)
        until(lambda l: "! Info: Compacted the conversation." in l, "the Codex compaction's notice")
        assert codex_runs("compact")[-1] == thread
        prepared = codex_runs("settings_update")[-1]
        assert prepared["threadId"] == thread and prepared["approvalsReviewer"] == "user", prepared
        assert prepared["cwd"] == codex_runs("turn_start")[-1]["cwd"] and "model" in prepared, prepared
        send("after the compaction")
        wait_for(log, lambda r: r.get("delivered") == "after the compaction",
                 "the instruction after the Codex compaction")
        print("/compact compacted the Codex thread; the next instruction followed")
        # The daemon dies during a turn: the turn goes on in Codex, and after the restart the
        # daemon follows it again until it ends.
        send("slow: across a restart")
        wait_for(log, lambda r: r.get("delivered") == "slow: across a restart", "the turn across a restart")
        client.kill()
        client = None
        daemon.proc.kill()
        daemon.proc.wait()
        resumes = len(codex_runs("resume"))
        daemon.restart()
        client = spawn([DENREI, "dev-client", "--device", "--addr", daemon.addr, "--history", "0"], env)
        read_until(client, lambda l: "/help for commands" in l, "the welcome after the restart")
        wait_for(log, lambda r: len(codex_runs("resume")) > resumes, "the thread followed again")
        assert codex_runs("resume")[-1] == {"threadId": thread, "excludeTurns": True}
        send(f"/use {session}")
        finish()
        until(lambda l: "turn: Idle" in l, "the Codex turn's end after the restart", 20)
        send("go on after the restart")
        wait_for(log, lambda r: r.get("delivered") == "go on after the restart",
                 "the Codex instruction after the restart")
        print("a Codex turn went on across a daemon restart, and the daemon followed it again")
        send("/end")
        until(lambda l: f"] launch {codex_id} " in l and " ended:" in l, "the Codex end")
        wait_for(log, lambda r: r.get("unsubscribe") == thread, "the thread let go of")
        print("End ended the Codex launch, and the daemon let go of the thread")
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
        # same session. Open in the Codex app, it is refused with what to do.
        open(os.path.join(work, "fake-state", thread + ".desktop"), "w").close()
        send("/candidates codex repo")
        until(lambda l: l.strip().startswith("1."), "the Codex candidates after the restart")
        send("/history codex 1")
        line = until(lambda l: l.strip().startswith("1. "), "the Codex history")
        assert line.strip() == f"1. {thread} add a test [{session}]", line
        listed = [r for r in records(log) if "thread_list" in r][-1]["thread_list"]
        assert listed["cwd"] == repo, listed
        send("/resume codex 1 1 more tests")
        line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the Codex resume's launch")
        refused_id = line.split()[1]
        line = until(lambda l: "instruction: Discarded" in l, "the instruction refused in the Codex app")
        assert "the thread is open in the Codex app; close it there, then send again" in line, line
        assert "more tests" not in [r.get("delivered") for r in records(log)]
        send(f"/end {refused_id}")
        until(lambda l: f"] launch {refused_id} " in l and " ended:" in l, "the refused resume's end")
        print("a Codex thread open in the Codex app wasn't resumed, and the device was told why")
        os.remove(os.path.join(work, "fake-state", thread + ".desktop"))
        for _ in range(20):
            send("/close")
            line = until(lambda l: l.strip() == "ok: closed" or "error (busy)" in l,
                         "the result of /close", 10)
            if line.strip() == "ok: closed":
                break
            time.sleep(0.5)
        send("/history codex 1")
        until(lambda l: l.strip().startswith("1. "), "the Codex history")
        send("/resume codex 1 1 more tests")
        line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the Codex resume's launch")
        resumed_id = line.split()[1]
        line = until(lambda l: f"] launch {resumed_id} " in l and " bound:" in l, "the resumed binding")
        assert f"→ {session};" in line, line
        got = wait_for(log, lambda r: r.get("delivered") == "more tests", "the resumed instruction")
        assert got["sid"] == thread, got
        assert codex_runs("read")[-1] == {"threadId": thread, "includeTurns": False}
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
