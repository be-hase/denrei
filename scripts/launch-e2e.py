#!/usr/bin/env python3
"""End-to-end check of launching sessions from a device, with fake agents.

Runs a daemon whose `claude` and `codex` commands are fakes (fake_agents.py). The fakes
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
session; changes the settings in place; stops a turn; reads and ends a command that goes on in
the background over a stop; lists the session's slash commands
(from the fake's answer to the SDK's `initialize`), runs a custom command, gets `/context`,
`/usage` and `/btw` as command output (`/btw` from the process, or `claude -p` where it doesn't
know the request), and compacts the conversation in the process. It asks in a side chat while a
turn runs, of Claude Code in its process and of Codex on a fork. The daemon lets go of the idle process (`release_after` is 5 seconds here), and the
next instruction resumes it with `--resume`. `/release` lets go at once, after a turn, or with
an interrupt; the session shows it released, and a release then gives the command for the
Mac, only once the process has exited. A session record of another process (a terminal at
the Mac) has the daemon show the turns written to the transcript meanwhile as the PC's, and
keep instructions queued until it goes, then start its process and deliver them; it lets go
of the process when a turn under way ends. A record of the Claude desktop app's process, idle,
keeps nothing from the device; while it answers, instructions wait, and a process that missed
what was said there is replaced before the next one. A terminal that has it open is closed for
the device (`/take`), at once or when it is done, and never twice. `denrei resume`
lists the conversation, hands it over during a turn only with `--interrupt`, and runs `claude
--resume` in its directory once the process has exited. Codex launches a
thread; instructions sent during a turn follow it in order; an approval is answered from the
device, and one answered at the Mac closes on it; Stop interrupts the turn and ends the
command it ran, and so does End, also over a restart of the daemon; new settings go with the
next turn; it lists its skills, runs `/diff`, `/review` and `/compact`; a turn goes on
across a daemon restart and is followed again; and the thread is resumed from its history,
once refused while the Codex app has it open, and gone on with in a copy meanwhile. Then the daemon is killed during a Claude turn:
after the restart the turn shows interrupted and the next instruction resumes the
conversation. Last, the first Claude conversation, ended, is listed with its title and resumed
under its own id.

    cargo build --manifest-path daemon/Cargo.toml --features dev-client
    python3 scripts/launch-e2e.py daemon/target/debug/denrei

No real agent runs. Everything lives in a temporary directory; nothing touches your own denrei,
Claude or Codex setup.
"""

import argparse
import glob
import json
import os
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, pair_dev_client, read_until, spawn
from fake_agents import (finish, open_at_mac, owned_gone, records, said, said_by_user, use_fakes,
                         wait_for, write_transcript)

DENREI = None  # the denrei binary, set by the command line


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
    # The daemon reads the histories the fakes write to, as the agents do: Claude Code's
    # transcripts and session records, Codex's rollouts.
    config, log = use_fakes(work, repo, plain)
    config += 'release_after = "5s"\n'
    claude_home, codex_home = os.environ["CLAUDE_CONFIG_DIR"], os.environ["CODEX_HOME"]
    daemon = Daemon(DENREI, work, config)
    client = None
    closers = []  # of the stand-ins for a terminal at the Mac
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

        def delivered(text, what):
            return wait_for(log, lambda r: r.get("delivered") == text, what)

        def typed_at_mac(uuid_, prompt, answer):
            """The terminal at the Mac takes a turn."""
            write_transcript(uuid_, said_by_user(prompt), said(answer, end=True))

        def at_mac(uuid_, **how):
            """A terminal at the Mac opens the conversation; what closes it."""
            closers.append(open_at_mac(uuid_, repo, **how))
            return closers[-1]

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

        # What runs in the background goes on over a stop, is read, and ends when asked to.
        def task_of(state):
            """The id of the background task listed first, once it is `state`: a stop is answered
            when it is over, and holds up nothing meanwhile."""
            for _ in range(50):
                send("/tasks")
                line = until(lambda l: " shell " in l, "a task", 10)
                if f" shell {state}: " in line:
                    return line.split()[0]
                time.sleep(0.2)
            raise SystemExit(f"no task is {state}: {line}")
        send("serve: npm run dev")
        until(lambda l: "serving" in l, "the reply of the turn that left a command running")
        send("slow: another long job")
        delivered("slow: another long job", "the other slow instruction")
        send("/stop")
        until(lambda l: "turn: Idle" in l, "the turn over after the other stop")
        task = task_of("running")
        send(f"/output {task}")
        until(lambda l: l.strip() == "| listening", "what the command wrote", 10)
        send(f"/stop-task {task}")
        assert task_of("stopped") == task
        assert controls("stop_task")[-1]["task_id"] == "b1"
        print("a command left running went on over a stop, was read, and ended when asked to")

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
        send("/cmd btw where is it?")
        until_all(["] /btw where is it?:", "beside: where is it? (0 before)"], "the /btw output")
        # An older Claude Code, which can't be asked in its process: a fork answers.
        send("/cmd btw old: where is the config?")
        until_all(["] /btw old: where is the config?:", "It is in config.rs."], "the fork's output")
        btw = p_runs()[-1]
        assert btw["cwd"] == repo and "--tools=" in btw["argv"], btw
        assert btw["argv"][-3:] == ["--resume", uuid_, "--fork-session"], btw
        # Asked on its input: other processes can read its arguments.
        assert btw["question"].endswith("\n\nold: where is the config?"), btw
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

        # E2. A side chat during a turn: asked in the process, with what was asked before; the
        # turn goes on, and the conversation has nothing of it.
        send("slow: beside")
        delivered("slow: beside", "the turn a side chat runs beside")
        send("/side what runs?")
        until_all(["ok: asking beside the conversation", "side Asking: what runs?",
                   "side Answered: beside: what runs? (0 before)"], "the side question", 10)
        send("/side and then?")
        until(lambda l: "side Answered: beside: and then? (1 before)" in l, "the second side question", 10)
        send("/side wait: for nothing")
        wait_for(log, lambda r: r.get("control", {}).get("question") == "wait: for nothing", "the long side question")
        send("/side too soon")
        until(lambda l: "error (busy): an earlier side question is still being answered" in l, "one at a time", 10)
        send("/side-cancel")
        until(lambda l: "side Cancelled" in l, "the side question given up", 10)
        finish(work)
        until(lambda l: "turn: Idle" in l, "the turn's own end", 10)
        [kept] = glob.glob(os.path.join(claude_home, "projects", "*", uuid_ + ".jsonl"))
        with open(kept) as f:
            written = f.read()
        assert "slow: beside" in written and "what runs?" not in written, written
        send("/side-clear")
        until(lambda l: "side Cleared" in l, "the side chat cleared", 10)
        assert len(owned_runs()) == 1, owned_runs()
        print("a side chat ran beside a turn, and the conversation has nothing of it")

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
        finish(work)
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
        finish(work)
        exited(pid, "the process let go of after the turn at the Mac")
        until(lambda l: "held: mac" in l, "at the Mac after the turn", 10)
        close()
        got = delivered("not now", "the instruction after the Mac")
        pid = got["pid"]
        print("a conversation opened at the Mac during a turn was let go of when the turn ended")

        # I. Shown in the Claude desktop app, whose process is there, idle: the phone's
        # instructions run as if it weren't, and the history doesn't show the conversation as
        # in use. While the app answers, they wait; done, its turn shows and they go on, in a
        # process that knows of it.
        close = at_mac(uuid_, entrypoint="claude-desktop")
        time.sleep(2.5)  # a look of the watcher
        send("beside the app")
        assert delivered("beside the app", "the instruction beside the idle app")["pid"] == pid
        until(lambda l: l.rstrip().endswith("◆ done: beside the app"), "its answer", 10)
        send("/history claude 1")
        line = until(lambda l: l.strip().startswith("1. "), "the Claude history")
        assert uuid_ in line and "at the Mac" not in line, line
        close.status("busy")
        until(lambda l: "held: mac (claude_app, busy)" in l, "the app's turn seen", 10)
        exited(pid, "the process that doesn't know of the app's turn")
        send("after the app")
        until(lambda l: l.strip() == "ok: queued; it will be delivered once the Claude app at the Mac is done",
              "the instruction that waits for the app", 10)
        send("/history claude 1")
        line = until(lambda l: l.strip().startswith("1. "), "the Claude history")
        assert uuid_ in line and "at the Mac: claude_app, busy" in line, line
        write_transcript(uuid_, said_by_user("typed in the app"), said("Answered in the app.", end=True),
                         entrypoint="claude-desktop")
        close.status("idle")
        until_all(["you (Pc): typed in the app", "◆ Answered in the app."], "the app's turn shown", 10)
        pid = delivered("after the app", "the instruction after the app's turn")["pid"]
        until(lambda l: l.rstrip().endswith("◆ done: after the app"), "its answer", 10)
        # A turn there too short for the watcher: the process is found not to know of it as the
        # next instruction is to be written.
        write_transcript(uuid_, said_by_user("a quick one"), said("A quick answer.", end=True),
                         entrypoint="claude-desktop")
        send("and on")
        got = delivered("and on", "the instruction after the quick turn")
        assert got["pid"] != pid, got
        until_all(["you (Pc): a quick one", "◆ A quick answer."], "the quick turn shown", 10)
        exited(pid, "the process that missed the quick turn")
        pid = got["pid"]
        close()
        print("an idle Claude app held nothing; its turns were waited for, shown, and known afterwards")

        # Q. Open in a terminal at the Mac, and gone on with from the device: the terminal's
        # Claude Code is closed, and what waited is delivered. While it works, only once it is
        # done, or with what runs there stopped.
        close = at_mac(uuid_)
        until(lambda l: "held: mac (terminal, idle)" in l, "the terminal seen", 10)
        send("take it here")
        until(lambda l: "delivered once the conversation is closed" in l, "the instruction queued", 10)
        send("/take")
        until(lambda l: l.strip() == "ok: closing the session at the Mac to continue here", "the take-over", 10)
        assert close.holder.wait(timeout=10) == 143
        pid = delivered("take it here", "the instruction once the terminal was closed")["pid"]
        until(lambda l: l.rstrip().endswith("◆ done: take it here"), "its answer", 10)
        told = daemon.control({"type": "app", "cmd": "status", "args": {}})["output"]["continued"]
        assert [c["device"] for c in told] == ["e2e-device"] and "release notes" in told[0]["title"], told
        time.sleep(10)  # opened again sooner, it would be told as coming back
        close = at_mac(uuid_, status="busy")
        until(lambda l: "held: mac (terminal, busy)" in l, "the terminal at work", 10)
        send("once it is done")
        send("/take")
        until(lambda l: "the session at the Mac is working" in l, "the refusal", 10)
        send("/take idle")
        until(lambda l: l.strip() == "ok: it continues here once the Mac is done", "the wait for it", 10)
        time.sleep(2.5)
        assert close.holder.poll() is None
        close.status("idle")
        assert close.holder.wait(timeout=10) == 143
        pid = delivered("once it is done", "the instruction once the terminal was done")["pid"]
        until(lambda l: l.rstrip().endswith("◆ done: once it is done"), "its answer", 10)
        # One that a wrapper starts again is told, and not closed twice; one that doesn't end is
        # left as it is.
        close = at_mac(uuid_)
        until(lambda l: "held: mac (terminal, idle)" in l, "the terminal seen", 10)
        send("/take")
        assert close.holder.wait(timeout=10) == 143
        close = at_mac(uuid_, stubborn=True)
        until(lambda l: l.rstrip().endswith("It was opened at the Mac again."), "it came back", 10)
        time.sleep(1)  # the session names the new terminal by now, not the one that was closed
        send("/take interrupt")
        until(lambda l: l.rstrip().endswith("the session at the Mac didn't close; close it there"),
              "one that doesn't end", 10)
        assert close.holder.poll() is None
        close()
        until(lambda l: "held: released" in l, "closed there after all", 10)
        send("free again")
        pid = delivered("free again", "the instruction after the stubborn one")["pid"]
        print("a conversation open in a terminal was taken over: idle, once done; one that stayed was left")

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
        finish(work)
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
        # Stop: the turn is interrupted, and then the command it was waiting for ends.
        send("slow: a long Codex job")
        wait_for(log, lambda r: r.get("delivered") == "slow: a long Codex job", "the long Codex turn")
        send("/stop")
        interrupt = wait_for(log, lambda r: "interrupt" in r, "the Codex interrupt")["interrupt"]
        assert interrupt["threadId"] == thread, interrupt
        until(lambda l: "turn: Idle" in l, "the Codex turn over after the stop")
        wait_for(log, lambda r: r.get("terminated") and r.get("sid") == thread, "the command ended after the stop")
        print("Stop interrupted the Codex turn and ended the command it waited for")
        send("serve: npm run dev")
        until(lambda l: "serving" in l, "the reply of the Codex turn that left a command running")
        task = task_of("running")
        send(f"/output {task}")
        until(lambda l: l.strip() == "| listening", "what the Codex command wrote", 10)
        send(f"/stop-task {task}")
        assert task_of("stopped") == task
        print("a command Codex left running was read, and ended when asked to")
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
        finish(work)
        until(lambda l: "turn: Idle" in l, "the Codex turn's end after the restart", 20)
        send("go on after the restart")
        wait_for(log, lambda r: r.get("delivered") == "go on after the restart",
                 "the Codex instruction after the restart")
        print("a Codex turn went on across a daemon restart, and the daemon followed it again")
        # A side chat of it, during a turn: an ephemeral fork answers, as it is written.
        send("slow: beside")
        wait_for(log, lambda r: r.get("delivered") == "slow: beside", "the turn a side chat runs beside")
        send("/side what runs?")
        until(lambda l: "(side so far: beside:" in l, "part of the answer", 10)
        until(lambda l: "side Answered: beside: what runs?" in l, "the side question", 10)
        assert codex_runs("fork")[-1]["threadId"] == thread, codex_runs("fork")
        assert os.path.exists(os.path.join(work, "fake-state", thread + ".turn")), "the turn was ended"
        send("/side-clear")
        wait_for(log, lambda r: r.get("side_server_ended"), "the side chat's app-server ended")
        finish(work)
        until(lambda l: "turn: Idle" in l, "the turn's own end", 10)
        print("a Codex side chat ran on a fork of its own, beside a turn")
        # End during a turn: the turn and its command are over before the launch is.
        ran_on = os.path.join(work, "fake-state", thread + ".term")
        send("slow: until the end")
        wait_for(log, lambda r: r.get("delivered") == "slow: until the end", "the turn End ends")
        until(lambda l: "Bash: sleep" in l, "its command")
        assert os.path.exists(ran_on)
        send("/end")
        until(lambda l: f"] launch {codex_id} " in l and " ended:" in l, "the Codex end")
        assert not os.path.exists(ran_on), "End left the command running"
        wait_for(log, lambda r: r.get("unsubscribe") == thread, "the thread let go of")
        print("End ended the Codex launch's turn and command, and the daemon let go of the thread")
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
        assert "open in another app at the Mac; quit that app there, or continue in a copy" in line, line
        assert "more tests" not in [r.get("delivered") for r in records(log)]
        send(f"/end {refused_id}")
        until(lambda l: f"] launch {refused_id} " in l and " ended:" in l, "the refused resume's end")
        print("a Codex thread open in the Codex app wasn't resumed, and the device was told why")

        # The app has the thread's lock file open: known before anything is sent, and the thread
        # goes on in a copy, a session of its own.
        locks = os.path.join(codex_home, "thread-writer-locks")
        os.makedirs(locks)
        with open(os.path.join(locks, thread + ".lock"), "w") as lock:
            send("/history codex 1")
            line = until(lambda l: l.strip().startswith("1. "), "the Codex history with the app's lock")
            # `codex_app` where this script's Python is an app's.
            assert "[running, at the Mac: codex" in line and ", unknown, " in line, line
            # Without a copy it opens to be read: Codex isn't asked for it, and what was sent comes
            # back.
            resumes = len(codex_runs("resume"))
            send("/resume codex 1 1 not this one")
            until(lambda l: "instruction: Discarded" in l and "continue in a copy" in l, "its instruction given back")
            line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the launch that reads it")
            read_id = line.split()[1]
            assert len(codex_runs("resume")) == resumes, "a thread the app has was resumed"
            send(f"/end {read_id}")
            until(lambda l: f"] launch {read_id} " in l and " ended:" in l, "the end of the reading")
            send("/history codex 1")
            until(lambda l: l.strip().startswith("1. "), "the Codex history again")
            send("/resume codex 1 1 copy=yes on in the copy")
            line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the copy's launch")
            copy_id = line.split()[1]
            line = until(lambda l: f"] launch {copy_id} " in l and " bound:" in l, "the copy's binding")
            assert f"→ {session};" not in line, line
            got = wait_for(log, lambda r: r.get("delivered") == "on in the copy", "the copy's instruction")
            assert got["sid"] != thread, got
            made = codex_runs("copied")[-1]
            assert (made["threadId"], made["cwd"], made["approvalPolicy"], made["sandbox"]) == \
                (thread, repo, "on-request", "workspace-write"), made
            assert codex_runs("name")[-1] == {"threadId": got["sid"], "name": "Copy: add a test"}
            assert "not this one" not in [r.get("delivered") for r in records(log)]
            send(f"/end {copy_id}")
            until(lambda l: f"] launch {copy_id} " in l and " ended:" in l, "the copy's end")
            assert os.path.exists(lock.name), "the lock file was removed"
        # Left behind by an app that crashed, the file holds nothing.
        send("/close")
        until(lambda l: l.strip() == "ok: closed" or "error (busy)" in l, "the result of /close", 10)
        # The original, as the copy was made from it, is listed as free (its place among the two varies).
        os.remove(os.path.join(work, "fake-state", got["sid"]))
        send("/history codex 1")
        line = until(lambda l: l.strip().startswith("1. "), "the Codex history once the app is gone")
        assert line.strip() == f"1. {thread} add a test [{session}]", line
        print("a Codex thread another app has open went on in a copy, and the original stayed as it was")
        send(f"/use {session}")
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

        # Archived at the Mac once the daemon let go of it: the session says so, takes nothing, and
        # goes on when the device takes it out of the archive.
        time.sleep(6)
        rollout = json.load(open(os.path.join(work, "fake-state", thread)))["rollout"]
        away = os.path.join(codex_home, "archived_sessions")
        os.makedirs(away, exist_ok=True)
        os.rename(rollout, os.path.join(away, os.path.basename(rollout)))
        until(lambda l: "held: archived" in l, "the session said to be archived")
        send("into the archive")
        until(lambda l: "error (busy)" in l and "archived in Codex" in l, "the instruction refused")
        send("/unarchive")
        until(lambda l: f"] launch {resumed_id} " in l and "at the PC: codex resume" in l,
              "the conversation out of the archive")
        assert os.path.exists(rollout) and [r for r in records(log) if r.get("unarchive") == thread]
        send("back again")
        wait_for(log, lambda r: r.get("delivered") == "back again", "the instruction after the archive")
        assert "into the archive" not in [r.get("delivered") for r in records(log)]
        print("an archived Codex session said so, and went on once taken out of the archive")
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
        # A terminal at the Mac opened it since: it is resumed by closing it there.
        close = at_mac(uuid_)
        send("/history claude 1")
        until(lambda l: uuid_ in l and "at the Mac: terminal, idle" in l, "it open at the Mac")
        send(f"/resume claude 1 {n} pick it up")
        until(lambda l: "the conversation is open elsewhere" in l, "the refusal of a resume that doesn't ask")
        send(f"/resume claude 1 {n} take=now pick it up")
        line = until(lambda l: l.startswith("  launch ") and "is starting" in l, "the Claude resume's launch")
        resumed_id = line.split()[1]
        line = until(lambda l: f"] launch {resumed_id} " in l and " bound:" in l, "the Claude resume binding")
        assert f"→ {claude_session}" in line, line
        got = delivered("pick it up", "the resumed Claude instruction")
        run = owned_runs()[-1]
        assert run["argv"][8:] == ["--resume", uuid_, "--permission-mode", "default"] and run["sid"] == uuid_, run
        send(f"/end {resumed_id}")
        until(lambda l: f"] launch {resumed_id} " in l and " ended:" in l, "the resumed Claude launch's end")
        assert close.holder.wait(timeout=10) == 143
        print("a closed Claude conversation, open in a terminal since, was resumed by closing it there")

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
        for close in closers:
            close()
        daemon.stop()
        owned_gone()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of launching from a device.")
    parser.add_argument("denrei", help="the denrei binary")
    DENREI = os.path.abspath(parser.parse_args().denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-e2e-") as work:
        main(work)
