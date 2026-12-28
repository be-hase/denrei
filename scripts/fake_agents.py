"""Fake `claude` and `codex` commands for the end-to-end scripts, and what the scripts ask of
them. No real agent runs, and no model is called.

The Claude fake plays the daemon's own Claude Code process (`claude -p` with stream-json in
and out). What a turn does is said by its instruction:

- `approve: <command>` runs a command that needs an approval;
- `read: <path>` reads a file with `Read`, and one that comes with images reads each of them;
- `shot: <path>` calls an MCP tool whose result holds the image at `path`;
- `feed: ...` runs until the script ends it, reading a file for each line of `Feed`;
- `slow: ...` runs until it is interrupted or the file `finish` appears in the fakes' state;
- `fail: <text>` ends its turn by an error that says `text`;
- `/compact` compacts;
- anything else is answered with `done: <instruction>`.

The Codex fake plays Codex's resident app-server, whose threads outlive a connection. As
with the real one, an interrupt ends a turn and not the command it runs (`slow: ...` runs
one), which stays among the thread's background terminals until it is terminated.
"""

import json
import os
import signal
import socket
import subprocess
import sys
import time

from e2e_support import deadline

# The fake agents. One script: the mode comes from its name and arguments. It records each
# run, and what the daemon answers it, as JSON lines in LOG.
FAKE = r'''#!PYTHON
import base64, json, os, sys, time, uuid

LOG, STATE = LOG_, STATE_
FEED = os.path.join(STATE, "feed")
ATTACHED = "[denrei] Attached images"
AGENT = "codex" if os.path.basename(sys.argv[0]) == "codex" else "claude"

def record(**kw):
    with open(LOG, "a") as f:
        f.write(json.dumps(dict(agent=AGENT, **kw)) + "\n")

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
    stream's messages."""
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
                f.write(json.dumps(dict(line, entrypoint="sdk-cli")) + "\n")
    hooks, tasks = [], []
    def list_tasks():
        say({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks,
             "session_id": sid})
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
                      "work_in_flight": {"background_tasks": len(tasks), "session_crons": 0,
                                         "session_cron_list": [], "busy": False}}
        if req.get("subtype") == "side_question":
            # Beside the conversation: nothing of it is written, and a turn goes on.
            question = req["question"]
            if question.startswith("wait: "):
                return
            if question.startswith("old: "):
                say({"type": "control_response", "response": {
                    "subtype": "error", "request_id": m["request_id"],
                    "error": "Unsupported control request subtype: side_question",
                    "error_code": "unsupported_request"}})
                return
            answer = {"response": f"beside: {question} ({len(req.get('history', []))} before)",
                      "synthetic": False}
        if req.get("subtype") == "get_settings":
            # Set up to start in `default` at a terminal too.
            permissions = {"permissions": {"defaultMode": "default"}}
            answer = {"effective": permissions,
                      "sources": [{"source": "userSettings", "settings": permissions}]}
        if req.get("subtype") == "set_permission_mode":
            mode = req["mode"]
            say({"type": "system", "subtype": "status", "permissionMode": mode, "session_id": sid})
        if req.get("subtype") == "get_task_output":
            answer = {"output": "\x1b[32mlistening\x1b[0m\n", "truncated": False}
        if req.get("subtype") == "stop_task" and any(t["task_id"] == req["task_id"] for t in tasks):
            tasks.clear()
            say({"type": "system", "subtype": "task_notification", "task_id": req["task_id"],
                 "status": "stopped", "summary": "Serve", "session_id": sid})
            list_tasks()
        say({"type": "control_response", "response": {"subtype": "success",
                                                       "request_id": m["request_id"],
                                                       "response": answer}})
        if req.get("subtype") == "initialize":
            # As Claude Code does, though nothing changed.
            list_tasks()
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
    asked = [0]
    def call(name, tool_input, result, tool_id=None, approve=None):
        """Makes a tool call as Claude Code does: the daemon's PreToolUse hook first, called
        back, then (with `approve`, the rules it suggests) the approval, then the result.
        Whether it ran; None: the input closed."""
        asked[0] += 1
        tool_id = tool_id or f"toolu_{asked[0]}"
        say({"type": "assistant", "parent_tool_use_id": None, "session_id": sid,
             "message": {"role": "assistant", "content": [
                 {"type": "tool_use", "id": tool_id, "name": name, "input": tool_input}]}})
        assert hooks, "no PreToolUse hook registered"
        pre = ask(f"hook-{asked[0]}", {"subtype": "hook_callback", "callback_id": hooks[0],
                                       "tool_use_id": tool_id, "input": {
            "session_id": sid, "transcript_path": path, "cwd": cwd, "permission_mode": mode,
            "hook_event_name": "PreToolUse", "tool_name": name, "tool_input": tool_input,
            "tool_use_id": tool_id}})
        if pre is None:
            return None
        assert pre["subtype"] == "success", pre
        out = pre.get("response") or {}
        record(pre_tool_use=out, tool=name, input=tool_input, sid=sid)
        ran = out.get("hookSpecificOutput", {}).get("permissionDecision") != "deny"
        if approve is not None:
            if ran:
                r = ask(f"ask-{asked[0]}", {
                    "subtype": "can_use_tool", "tool_name": name, "input": tool_input,
                    "tool_use_id": tool_id, "permission_suggestions": approve})
                if r is None:
                    return None
                answer = r["response"]
            else:
                answer = {"behavior": "deny"}
            record(answer=answer, sid=sid)
            ran = answer["behavior"] == "allow"
        say({"type": "user", "parent_tool_use_id": None, "session_id": sid, "message": {
            "role": "user", "content": [{"type": "tool_result", "tool_use_id": tool_id,
                                         "content": result if ran else "denied", "is_error": not ran}]}})
        return ran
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
                done = call("Bash", {"command": command}, "ok", approve=[{
                    "type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": command}],
                    "behavior": "allow", "destination": "localSettings"}])
                if done is None:
                    return
                reply(f"ran {command}" if done else "it was denied")
            elif text.startswith("read: ") or ATTACHED in text:
                paths = ([text.split(": ", 1)[1]] if text.startswith("read: ") else
                         [l[2:] for l in text.split(ATTACHED, 1)[1].splitlines() if l.startswith("- ")])
                for p in paths:
                    if call("Read", {"file_path": p}, "the file") is None:
                        return
                reply("read " + ", ".join(os.path.basename(p) for p in paths))
            elif text.startswith("shot: "):
                with open(text.split(": ", 1)[1], "rb") as f:
                    data = base64.b64encode(f.read()).decode()
                if call("mcp__browser__screenshot", {}, [{"type": "text", "text": "taken"}, {
                        "type": "image", "source": {"type": "base64", "media_type": "image/png",
                                                    "data": data}}]) is None:
                    return
                reply("took a screenshot")
            elif text.startswith("feed: "):
                fed = 0
                while True:
                    line = readline(0.02)
                    if line is None:
                        return
                    if line:
                        m = json.loads(line)
                        if m["type"] == "control_request":
                            control(m)
                        continue
                    lines = open(FEED).read().split("\n")[:-1] if os.path.exists(FEED) else []
                    if fed == len(lines):
                        continue
                    name, fed = lines[fed], fed + 1
                    if name == "end":
                        break
                    if call("Read", {"file_path": f"/tmp/e2e-{name}"}, "the file", name) is None:
                        return
                    record(fed=name)
                reply("fed")
            elif text.startswith("serve: "):
                # A command left running in the background: listed, then said to have started.
                say({"type": "assistant", "parent_tool_use_id": None, "session_id": sid,
                     "message": {"role": "assistant", "content": [
                         {"type": "tool_use", "id": "toolu_serve", "name": "Bash",
                          "input": {"command": text.split(": ", 1)[1], "run_in_background": True}}]}})
                tasks.append({"task_id": "b1", "task_type": "local_bash", "description": "Serve",
                              "start_time": int(time.time() * 1000)})
                list_tasks()
                say({"type": "system", "subtype": "task_started", "task_id": "b1", "session_id": sid,
                     "tool_use_id": "toolu_serve", "task_type": "local_bash", "is_backgrounded": True})
                reply("serving")
            elif text.startswith("fail: "):
                say({"type": "result", "subtype": "success", "is_error": True,
                     "result": text.split(": ", 1)[1], "session_id": sid})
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
    # The processes with a session record, as the real one lists them: it doesn't say what
    # started each. No background session runs.
    record(argv=a, cwd=os.getcwd())
    listed = []
    sessions = os.path.join(os.environ["CLAUDE_CONFIG_DIR"], "sessions")
    for name in os.listdir(sessions) if os.path.isdir(sessions) else []:
        try:
            with open(os.path.join(sessions, name)) as f:
                r = json.load(f)
            os.kill(r["pid"], 0)
        except (OSError, ValueError):
            continue
        listed.append({k: r[k] for k in ("pid", "sessionId", "cwd", "kind", "status") if k in r})
    print(json.dumps(listed))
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
    if "--fork-session" in a and a[-1] == "--fork-session":
        # A side question, on its input. It answers, and waits for more until that closes.
        question = json.loads(sys.stdin.readline())["message"]["content"]
        assert question.startswith("A side question"), question
        record(argv=a, cwd=os.getcwd(), question=question)
        result("It is in config.rs.")
        sys.stdin.read()
    elif "--input-format" in a:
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
    elif a[-1] == "/context":
        result("## Context Usage\n\n**Tokens:** 27.7k / 200k (14%)")
    elif a[-1] == "/usage":
        result("Current session: 12% used")
    else:
        sys.exit(2)
elif AGENT == "codex" and a[:2] == ["app-server", "-c"]:
    # The app-server of a side chat: JSON-RPC on stdio, one ephemeral fork with turns of its own
    # and nothing but commands, as its arguments limit it. It ends with its input.
    record(argv=a, cwd=os.getcwd(), side_server=os.getpid())
    off = [f for flag, f in zip(a, a[1:]) if flag == "--disable"]
    profile = "denrei-side"
    assert 'web_search="disabled"' in a and f'default_permissions="{profile}"' in a, a
    config = {"web_search": "disabled", "notify": [], "agents": {"enabled": False},
              "default_permissions": profile, "features": {f: False for f in off},
              "permissions": {profile: {
                  "filesystem": {":root": "read", "/private/var/empty/denrei-side": "deny"},
                  "network": {"enabled": False}}},
              "mcp_servers": {"toy": {"command": "toy"}}}
    note = lambda method, **params: say({"method": method, "params": params})
    fork = "fork-" + str(uuid.uuid4())
    for line in sys.stdin:
        m = json.loads(line)
        method, mid, p = m.get("method"), m.get("id"), m.get("params") or {}
        if mid is None:
            continue
        lists = {"experimentalFeature/list": [{"name": f, "enabled": False} for f in off],
                 "hooks/list": [{"cwd": "/", "hooks": []}],
                 "mcpServerStatus/list": [{"name": "toy", "runtimeStatus": "disabled"}],
                 "thread/backgroundTerminals/list": []}
        if method == "initialize":
            say({"id": mid, "result": {"userAgent": "codex_cli_rs/0.179.0 (fake)"}})
        elif method == "thread/read":
            say({"id": mid, "result": {"thread": {"id": p["threadId"], "model": "gpt-test"}}})
        elif method == "config/read":
            say({"id": mid, "result": {"config": config, "layers": []}})
        elif method == "thread/fork":
            record(fork=p)
            assert p["ephemeral"] and p["excludeTurns"] and p["approvalPolicy"] == "never", p
            assert p["config"]["mcp_servers"] == {"toy": {"enabled": False}}, p
            say({"id": mid, "result": {
                "thread": {"id": fork, "ephemeral": True}, "approvalPolicy": "never",
                "sandbox": {"type": "readOnly", "networkAccess": False},
                "activePermissionProfile": {"id": p["config"]["default_permissions"]}}})
        elif method in lists:
            say({"id": mid, "result": {"data": lists[method], "nextCursor": None}})
        elif method == "turn/start":
            record(side=p, sid=fork)
            assert p["approvalPolicy"] == "never" and p["permissions"] == profile, p
            t, said = str(uuid.uuid4()), "beside: " + p["input"][0]["text"].split("\n\n")[-1]
            say({"id": mid, "result": {"turn": {"id": t, "status": "inProgress", "items": []}}})
            note("turn/started", threadId=fork, turn={"id": t, "status": "inProgress"})
            for word in said.split(" "):
                note("item/agentMessage/delta", threadId=fork, turnId=t, itemId="m", delta=word + " ")
                time.sleep(0.15)
            note("item/completed", threadId=fork, turnId=t,
                 item={"type": "agentMessage", "id": "m", "text": said})
            note("turn/completed", threadId=fork, turn={"id": t, "status": "completed"})
        else:
            record(rpc=method, unknown=True)
            say({"id": mid, "error": {"code": -32601, "message": "unknown method"}})
    record(side_server_ended=os.getpid())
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
        elif m.get("method") == "thread/unarchive":
            t = m["params"]["threadId"]
            record(unarchive=t)
            rollout = json.load(open(os.path.join(STATE, t)))["rollout"]
            os.rename(os.path.join(os.environ["CODEX_HOME"], "archived_sessions", os.path.basename(rollout)), rollout)
            say({"id": m["id"], "result": {}})
        elif m.get("method") == "config/read":
            say({"id": m["id"], "result": {"config": {}, "layers": []}})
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
    # `slow: ...` runs a command until it is interrupted or the file `finish` appears, and
    # goes on without the connection; the command, listed in `STATE/<thread>.term`, outlives
    # an interrupt. `STATE/<thread>.desktop` makes the thread the Codex app's.
    import hashlib, queue, struct, threading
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
            with open(state(thread) + ".term", "w") as f:
                json.dump({"itemId": "c-" + t["id"], "processId": "p1", "command": "sleep",
                           "turn": t["id"]}, f)
            note("item/started", threadId=thread, turnId=t["id"], item={
                "type": "commandExecution", "id": "c-" + t["id"], "command": "sleep",
                "source": "unifiedExecStartup", "status": "inProgress"})
        elif text.startswith("serve: "):
            # A command that runs on in the background once the turn is over.
            command, item = text.split(": ", 1)[1], "c-" + t["id"]
            with open(state(thread) + ".term", "w") as f:
                json.dump({"itemId": item, "processId": "p1", "command": command, "turn": t["id"]}, f)
            note("item/started", threadId=thread, turnId=t["id"], item={
                "type": "commandExecution", "id": item, "command": command,
                "source": "unifiedExecStartup", "status": "inProgress"})
            note("item/commandExecution/outputDelta", threadId=thread, turnId=t["id"], itemId=item,
                 delta="\x1b[32mlistening\x1b[0m\r\n")
            end_turn(said="serving")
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
                if os.path.exists(state(thread) + ".term"):
                    os.remove(state(thread) + ".term")
                end_turn(said="finished")
            elif turn and turn["text"].startswith("slow: ") and not os.path.exists(state(thread) + ".turn"):
                # Interrupted over another connection.
                end_turn(status="interrupted")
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
            if p.get("ephemeral"):
                # Only asked for what a new thread runs with.
                send({"id": mid, "result": {"thread": {"id": "not-kept"}, "approvalPolicy": "on-request",
                                            "sandbox": {"type": "workspaceWrite", "writableRoots": []}}})
                continue
            thread = str(uuid.uuid4())
            day = os.path.join(os.environ["CODEX_HOME"], "sessions", "2026", "12", "22")
            os.makedirs(day, exist_ok=True)
            rollout = os.path.join(day, f"rollout-2026-12-22T00-00-00-{thread}.jsonl")
            with open(rollout, "w") as f:
                f.write(json.dumps({"type": "session_meta", "payload": {"id": thread, "cwd": p["cwd"]}}) + "\n")
            with open(state(thread), "w") as f:
                json.dump({"cwd": p["cwd"], "rollout": rollout}, f)
            send({"id": mid, "result": answer_of(thread, "idle")})
        elif method == "thread/fork":
            # A copy, of a thread another app-server has too.
            record(copied=p)
            thread = str(uuid.uuid4())
            info = json.load(open(state(p["threadId"])))
            rollout = info["rollout"].replace(p["threadId"], thread)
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
        elif method == "config/read":
            send({"id": mid, "result": {"config": {"default_permissions": None}}})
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
            ids = [turn["id"]] if turn else []
            if not ids and os.path.exists(state(p["threadId"]) + ".turn"):
                ids = [open(state(p["threadId"]) + ".turn").read()]
            running = [{"id": i, "status": "inProgress", "items": []} for i in ids]
            if not running and p.get("itemsView") == "summary":
                running = [{"id": "said", "status": "completed", "completedAt": 1, "items": [
                    {"type": "userMessage", "id": "u", "content": [{"type": "text", "text": "add a test"}]},
                    {"type": "agentMessage", "id": "a", "text": "done: add a test"}]}]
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
            elif os.path.exists(state(p["threadId"]) + ".turn"):
                os.remove(state(p["threadId"]) + ".turn")
        elif method == "thread/list":
            # Its subagents: it has none.
            assert p["ancestorThreadId"], p
            send({"id": mid, "result": {"data": [], "nextCursor": None}})
        elif method == "thread/backgroundTerminals/list":
            term = state(p["threadId"]) + ".term"
            send({"id": mid, "result": {"nextCursor": None,
                                        "data": [json.load(open(term))] if os.path.exists(term) else []}})
        elif method == "thread/backgroundTerminals/terminate":
            term = state(p["threadId"]) + ".term"
            there = os.path.exists(term)
            if there:
                ended = json.load(open(term))
                record(terminated=ended["itemId"], sid=p["threadId"])
                os.remove(term)
                note("item/completed", threadId=p["threadId"], turnId=ended["turn"], item={
                    "type": "commandExecution", "id": ended["itemId"], "command": ended["command"],
                    "status": "failed", "exitCode": -1})
            send({"id": mid, "result": {"terminated": there}})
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
            .replace("LOG_, STATE_", f"{log!r}, {state!r}"))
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


def use_fakes(work, repo, plain):
    """Writes the fakes and their histories under `work`, and has the daemons started after
    this read those histories: the `[launch]` part of a daemon's configuration, and the
    fakes' log."""
    bin_dir, log = write_fakes(work)
    os.environ["CLAUDE_CONFIG_DIR"], os.environ["CODEX_HOME"] = write_history(work, repo, plain)
    config = (f"[launch]\nclaude = {json.dumps(os.path.join(bin_dir, 'claude'))}\n"
              f"codex = {json.dumps(os.path.join(bin_dir, 'codex'))}\n")
    return config, log


def finish(work):
    """Lets the turn of a `slow: ...` instruction end."""
    open(os.path.join(work, "fake-state", "finish"), "w").close()


def write_transcript(conversation, *records, end=True, entrypoint="cli"):
    """Appends to the transcript of a Claude conversation, as Claude Code at the Mac does (as
    the Claude desktop app's process with `entrypoint="claude-desktop"`). `end=False` leaves
    the last line without its line end, as one still being written."""
    projects = os.path.join(os.environ["CLAUDE_CONFIG_DIR"], "projects")
    [path] = [p for d in os.listdir(projects)
              if os.path.exists(p := os.path.join(projects, d, f"{conversation}.jsonl"))]
    with open(path, "a") as f:
        f.write("\n".join(json.dumps(dict(r, sessionId=conversation, entrypoint=entrypoint))
                          for r in records)
                + ("\n" if end else ""))


def said_by_user(text):
    """A transcript's record of a prompt."""
    return {"type": "user", "message": {"role": "user", "content": text}}


def said(text, end=False):
    """A transcript's record of text Claude writes: its turn's last with `end`."""
    return {"type": "assistant", "message": {
        "role": "assistant", "stop_reason": "end_turn" if end else "tool_use",
        "content": [{"type": "text", "text": text}]}}


def open_at_mac(conversation, cwd, entrypoint="cli", status="idle", stubborn=False):
    """Has Claude Code at the Mac open a conversation, in a terminal or (`entrypoint`) in the
    Claude desktop app, by its session record. Returns what closes it there, once however
    often it is called; its `status` sets what it does there, and its `holder` is its process.
    A `stubborn` one doesn't end when it is asked to."""
    sessions = os.path.join(os.environ["CLAUDE_CONFIG_DIR"], "sessions")
    os.makedirs(sessions, exist_ok=True)
    # A program named as Claude Code's, in a terminal of its own.
    program = os.path.join(os.path.dirname(os.environ["CLAUDE_CONFIG_DIR"]), "terminal", "claude")
    if not os.path.exists(program):
        os.makedirs(os.path.dirname(program), exist_ok=True)
        source = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fake_terminal.c")
        subprocess.run(["cc", "-o", program, source], check=True)
    holder = subprocess.Popen([program, sessions] + ["stubborn"] * stubborn, stdout=subprocess.PIPE, text=True)
    pid = int(holder.stdout.readline())
    started = subprocess.run(["ps", "-o", "lstart=", "-p", str(pid)], capture_output=True, text=True,
                             env=dict(os.environ, TZ="UTC", LC_ALL="C")).stdout.strip()
    path = os.path.join(sessions, f"{pid}.json")
    now = int(time.time() * 1000)

    def set_status(status):
        with open(path + ".new", "w") as f:
            json.dump({"pid": pid, "sessionId": conversation, "cwd": cwd, "kind": "interactive",
                       "version": "2.1.357", "entrypoint": entrypoint, "status": status,
                       "startedAt": now, "procStart": started,
                       "statusUpdatedAt": int(time.time() * 1000)}, f)
        os.rename(path + ".new", path)

    def close():
        if os.path.exists(path):
            os.remove(path)
        if holder.poll() is None:
            os.kill(pid, signal.SIGKILL)
        holder.wait()

    close.status, close.holder = set_status, holder
    set_status(status)
    return close


class Feed:
    """A Claude session that reads files as the script says, so events stream when it wants
    them to. A local client starts it, which takes `[launch] dev_local_clients = true` and a
    build with the dev-client feature."""

    def __init__(self, daemon, work, log, path):
        self.log, self.file = log, os.path.join(work, "fake-state", "feed")
        open(self.file, "w").close()
        self.session = launch_locally(daemon, path, "feed: read what comes")
        wait_for(log, lambda r: r.get("delivered") == "feed: read what comes", "the feed's turn")

    def read(self, *names):
        """The session reads a file for each name, which is its tool call's id. Returns once
        they are read."""
        with open(self.file, "a") as f:
            f.write("".join(f"{n}\n" for n in names))
        for n in names:
            wait_for(self.log, lambda r: r.get("fed") == n, f"tool call {n}")

    def end(self):
        with open(self.file, "a") as f:
            f.write("end\n")


def launch_locally(daemon, path, prompt):
    """Starts Claude Code in `path` from the control socket, as a local client: its session."""
    now = int(time.time() * 1000)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(30)
        s.connect(daemon.socket)
        for m in ({"type": "client", "device": "e2e-local"},
                  {"t": "hello", "app": {"version": "e2e"}, "clock": now},
                  {"t": "cmd", "id": "launch", "command_id": f"e2e-{now}", "sent_at": now,
                   "op": "launch.start", "agent": "claude", "path": path, "prompt": prompt}):
            s.sendall((json.dumps(m) + "\n").encode())
        session = answered = None
        with s.makefile() as lines:
            for line in lines:
                m = json.loads(line)
                if m.get("kind") == "launch.updated" and m.get("state") == "bound":
                    session = m["session"]
                if m.get("t") == "result" and m.get("id") == "launch":
                    assert m["ok"], m
                    answered = True
                if session and answered:
                    return session
    raise SystemExit("the daemon closed the connection before the session started")
