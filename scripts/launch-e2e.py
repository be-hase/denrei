#!/usr/bin/env python3
"""End-to-end check of launching sessions from a device, with fake agents.

Runs a daemon whose `claude` and `codex` commands are fakes written by this script. The fakes
record how the daemon runs them and play the agents through `rca hook`, as the plugins do:
`claude --bg` prints a short id and runs a background session whose first prompt is the one
it was given; `claude stop` ends it; `codex exec` runs one turn and exits; `codex queue`
runs a turn of the thread with the message. A device client (`rca dev-client`) lists the
candidates from a temporary Claude and Codex history, starts a launch in each agent, sees
it bound, checks the fake got its first instruction, and ends it.

    cargo build --manifest-path daemon/Cargo.toml
    python3 scripts/launch-e2e.py daemon/target/debug/rca

No real agent runs. Everything lives in a temporary directory; nothing touches your own rca,
Claude or Codex setup.
"""

import argparse
import json
import os
import re
import sys
import tempfile
import time

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, deadline, read_until, spawn

RCA = None  # the rca binary, set by the command line
ROLLOUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "daemon", "crates",
                       "rca-daemon", "fixtures", "codex", "rollout.jsonl")

# The fake agents. One script: the mode comes from its name and arguments. It records each
# run, and the hook outputs it gets, as JSON lines in LOG.
FAKE = r'''#!PYTHON
import json, os, shutil, signal, subprocess, sys, uuid

RCA, LOG, STATE, ROLLOUT = RCA_, LOG_, STATE_, ROLLOUT_
AGENT = "codex" if os.path.basename(sys.argv[0]) == "codex" else "claude"

def record(**kw):
    with open(LOG, "a") as f:
        f.write(json.dumps(dict(agent=AGENT, **kw)) + "\n")

def hook(event, data):
    r = subprocess.run([RCA, "hook", "--agent", AGENT, event], input=json.dumps(data),
                       capture_output=True, text=True)
    out = json.loads(r.stdout) if r.stdout.strip() else None
    record(hook=event, out=out)
    return out

def detach(args):
    subprocess.Popen([sys.executable, sys.argv[0]] + args, stdin=subprocess.DEVNULL,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)

def blocked(out):
    return bool(out) and out.get("decision") == "block"

def claude_session(sid, prompt, cwd):
    pid_file = os.path.join(STATE, sid[:8])
    with open(pid_file, "w") as f:
        f.write(str(os.getpid()))
    def ended(*_):
        hook("SessionEnd", {"session_id": sid, "cwd": cwd, "reason": "other"})
        os.remove(pid_file)
        sys.exit(0)
    signal.signal(signal.SIGTERM, ended)
    base = {"session_id": sid, "cwd": cwd, "permission_mode": "default",
            "transcript_path": os.path.join(STATE, sid + ".jsonl")}
    if blocked(hook("UserPromptSubmit", dict(base, prompt=prompt))):
        return
    said = "ready"
    while True:
        out = hook("Stop", dict(base, stop_hook_active=said != "ready", last_assistant_message=said))
        if not blocked(out):
            signal.pause()  # idle until `claude stop`
            return
        record(delivered=out["reason"])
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
    claude_session(a[1], a[2], a[3])
elif a[:1] == ["--turn"]:
    codex_turn(*a[1:])
elif AGENT == "claude" and a[:1] == ["--bg"]:
    record(argv=a, cwd=os.getcwd())
    sid = str(uuid.uuid4())
    print(f"backgrounded · {sid[:8]}")
    sys.stdout.flush()
    detach(["--session", sid, a[-1], os.getcwd()])
elif AGENT == "claude" and a[:1] == ["stop"]:
    record(argv=a)
    try:
        pid = int(open(os.path.join(STATE, a[1])).read())
    except (OSError, ValueError):
        print(f"no session {a[1]}", file=sys.stderr)
        sys.exit(1)
    os.kill(pid, signal.SIGTERM)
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
            .replace("RCA_, LOG_, STATE_, ROLLOUT_",
                     ", ".join(repr(x) for x in (RCA, log, state, os.path.abspath(ROLLOUT)))))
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


def pair(daemon, work, name):
    env = dict(os.environ, RCA_HOME=os.path.join(work, f"dev-{name}"),
               RCA_CONTROL_SOCK=os.path.join(work, f"dev-{name}.sock"))
    p = spawn([RCA, "pair"], daemon.env)
    link = read_until(p, lambda l: l.startswith("rca://pair"), "the link").strip()
    dev = spawn([RCA, "dev-client", "--pair", link, "--addr", daemon.addr, "--name", name], env)
    read_until(p, lambda l: l.startswith("Words:"), "the words")
    read_until(dev, lambda l: l.startswith("    "), "the device words")
    p.stdin.write("y\n")
    p.stdin.flush()
    assert p.wait(timeout=30) == 0, p.stdout.read()
    assert dev.wait(timeout=30) == 0, dev.stdout.read()
    return env


def is_marker(prompt, launch_id):
    """Whether prompt starts with a launch marker: a 32-character secret, not the launch id."""
    m = re.match(r"\[rca ([a-z2-7]{32})\] ", prompt)
    return bool(m) and launch_id not in m.group(1)


def main(work):
    work = os.path.realpath(work)
    repo, plain = os.path.join(work, "repo"), os.path.join(work, "plain")
    os.makedirs(os.path.join(repo, ".git"))
    os.makedirs(plain)
    bin_dir, log = write_fakes(work)
    claude_home, codex_home = write_history(work, repo, plain)
    # The daemon reads the histories from these; the fakes never touch them but for rollouts.
    os.environ["CLAUDE_CONFIG_DIR"] = claude_home
    os.environ["CODEX_HOME"] = codex_home
    config = (f"[launch]\nclaude = {json.dumps(os.path.join(bin_dir, 'claude'))}\n"
              f"codex = {json.dumps(os.path.join(bin_dir, 'codex'))}\n")
    daemon = Daemon(RCA, work, config)
    client = None
    try:
        print(f"daemon listening on {daemon.addr}")
        env = pair(daemon, work, "e2e-device")
        print("paired")
        client = spawn([RCA, "dev-client", "--device", "--addr", daemon.addr, "--history", "0"], env)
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
        send("/launch claude 1 write the release notes")
        # The launch's first update comes before the result of launch.start.
        line = until(lambda l: "] launch " in l and " starting: " in l, "the launch's first update")
        claude_id = line.split("] launch ", 1)[1].split()[0]
        until(lambda l: l.strip() == f"launch {claude_id} is starting", "the launch.start result", 10)
        line = until(lambda l: f"] launch {claude_id} " in l and " bound:" in l, "the Claude binding")
        assert "claude attach " in line, line
        run = wait_for(log, lambda r: r.get("argv", [None])[0] == "--bg", "claude --bg")
        assert run["cwd"] == repo and run["argv"][0] == "--bg" and len(run["argv"]) == 2, run
        # The marker carries the launch's secret, not the id devices see.
        assert is_marker(run["argv"][1], claude_id), run
        bound = wait_for(log, lambda r: r.get("hook") == "UserPromptSubmit" and r["agent"] == "claude",
                         "the bind prompt")
        assert bound["out"] is None, bound  # it runs
        got = wait_for(log, lambda r: "delivered" in r and r["agent"] == "claude", "the instruction")
        assert got["delivered"] == "[rca] write the release notes", got
        print("a Claude launch bound and got its instruction")
        send(f"/end {claude_id}")
        until(lambda l: f"] launch {claude_id} " in l and " ended:" in l, "the end")
        stop = wait_for(log, lambda r: r.get("argv", [None])[0] == "stop", "claude stop")
        short = line.rsplit("claude attach ", 1)[1].strip()
        assert stop["argv"] == ["stop", short], (stop, short)
        wait_for(log, lambda r: r.get("hook") == "SessionEnd", "the session's end")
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
        assert got["delivered"] == "[rca] add a test", got
        print("a Codex launch bound, was woken, and got its instruction")
        send("/ls")
        send(f"/use {session}")
        send("/end")
        until(lambda l: f"] launch {codex_id} " in l and " ended:" in l, "the Codex end")
        print("End ended the Codex launch")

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
    parser.add_argument("rca", help="the rca binary")
    RCA = os.path.abspath(parser.parse_args().rca)
    with tempfile.TemporaryDirectory(prefix="rca-e2e-") as work:
        main(work)
