#!/usr/bin/env python3
"""End-to-end check of launching sessions from the Swift client, with fake agents.

The same setup as launch-e2e.py (its fake `claude` and `codex`, and a temporary Claude and
Codex history), driven by `denrei-swift-dev`, the Swift client of ios/DenreiKit, instead of
`denrei dev-client`. The device lists the candidates, is refused a Worktree for a directory
outside Git and a directory that isn't a candidate, launches Claude Code (seeing the
launch's first update before the answer, the binding, the session it names and the fake
getting its first instruction), ends it (and ends it again), is refused an unknown
launch, then launches Codex in a worktree the daemon makes of the repository, and ends it.

    cargo build --manifest-path daemon/Cargo.toml
    swift build --package-path ios/DenreiKit
    python3 scripts/launch-e2e-swift.py daemon/target/debug/denrei ios/DenreiKit/.build/debug/denrei-swift-dev

No real agent runs. Everything lives in a temporary directory; nothing touches your own denrei,
Claude or Codex setup.
"""

import argparse
import importlib.util
import json
import os
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True  # no __pycache__ next to the scripts
from e2e_support import Daemon, read_until, spawn

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("launch_e2e", os.path.join(HERE, "launch-e2e.py"))
launch = importlib.util.module_from_spec(spec)
spec.loader.exec_module(launch)


def main(work, swift):
    work = os.path.realpath(work)
    repo, plain = os.path.join(work, "repo"), os.path.join(work, "plain")
    # A repository with a commit: the daemon makes a Codex launch's worktree of it.
    os.makedirs(repo)
    git = ["git", "-C", repo, "-c", "user.name=e2e", "-c", "user.email=e2e@example.invalid"]
    subprocess.run(git + ["init", "-q"], check=True)
    subprocess.run(git + ["commit", "-q", "--allow-empty", "-m", "init"], check=True)
    os.makedirs(plain)
    bin_dir, log = launch.write_fakes(work)
    os.environ["CLAUDE_CONFIG_DIR"], os.environ["CODEX_HOME"] = launch.write_history(work, repo, plain)
    config = (f"[launch]\nclaude = {json.dumps(os.path.join(bin_dir, 'claude'))}\n"
              f"codex = {json.dumps(os.path.join(bin_dir, 'codex'))}\n")
    daemon = Daemon(launch.DENREI, work, config)
    client = None
    try:
        home = os.path.join(work, "swift")
        env = dict(os.environ, NO_PROXY="127.0.0.1,localhost")
        p = spawn([launch.DENREI, "pair"], daemon.env)
        link = read_until(p, lambda l: l.startswith("denrei://pair"), "the link").strip()
        dev = spawn([swift, "pair", link, "--addr", daemon.addr, "--dir", home, "--name", "swift"], env)
        read_until(p, lambda l: l.startswith("Words:"), "the words")
        read_until(dev, lambda l: l.startswith("Words:"), "the device words")
        p.stdin.write("y\n")
        p.stdin.flush()
        assert p.wait(timeout=30) == 0 and dev.wait(timeout=30) == 0
        client = spawn([swift, "connect", "--dir", home, "--addr", daemon.addr], env)

        def send(line):
            client.stdin.write(line + "\n")
            client.stdin.flush()

        def message(pred, what):
            return json.loads(read_until(client, lambda l: l.startswith("{") and pred(json.loads(l)), what))

        def result(what):
            return message(lambda m: m.get("t") == "result", what)

        def update(pred, what):
            return message(lambda m: m.get("kind") == "launch.updated" and pred(m), what)

        message(lambda m: m.get("t") == "welcome", "the welcome")
        message(lambda m: m.get("t") == "caught_up", "caught_up")

        send("/candidates claude")
        r = result("the candidates")
        c = r["data"]["candidates"]
        assert r["ok"] and [x["path"] for x in c] == [repo, plain] and c[0]["git"] and not c[1]["git"], r
        send("/candidates claude PLAIN")
        r = result("the candidates for a query")
        assert [x["path"] for x in r["data"]["candidates"]] == [plain], r
        print("the candidates are listed, and searched")

        send(f"/launch --worktree claude {plain} no")
        r = result("a Worktree outside Git")
        assert not r["ok"] and r["code"] == "bad_request", r
        send(f"/launch claude {work}/nowhere hi")
        r = result("a directory that isn't a candidate")
        assert not r["ok"] and r["code"] == "not_found", r
        print("a Worktree outside Git and a directory that isn't a candidate are refused")

        # Claude: its first update comes before the answer; the binding, before or after it.
        send(f"/launch claude {repo} write the release notes")
        first = update(lambda m: m.get("agent") == "claude", "the launch's first update")
        got = {}
        def answered_and_bound(m):
            if m.get("t") == "result":
                got["result"] = m
            if m.get("kind") == "launch.updated" and m["state"] == "bound":
                got.setdefault("bound", m)
            return len(got) == 2
        message(answered_and_bound, "the launch.start result and the Claude binding")
        lid = got["result"]["data"]["launch"]
        assert first["launch"] == lid and first["state"] == "starting" and first.get("command_id"), first
        assert first["device"] == "swift", first
        ev = got["bound"]
        assert ev["launch"] == lid, ev
        sid = ev["session"]
        # No command for the Mac while the daemon's process runs the conversation.
        assert ev["s"] == "" and "attach_hint" not in ev and sid.startswith("claude:"), ev
        su = message(lambda m: m.get("kind") == "session.updated" and m.get("s") == sid and "launch" in m,
                     "the launched session")
        assert su["surface"] == "launched" and su["launch"]["id"] == lid, su
        got = launch.wait_for(log, lambda r: "delivered" in r and r["agent"] == "claude", "the instruction")
        assert got["delivered"] == "write the release notes", got
        print("a Claude launch is bound, and its session gets the first instruction")

        # End: what it causes comes before its result; again, it answers ok again.
        send(f"/end session {sid}")
        update(lambda m: m.get("launch") == lid and m["state"] == "ended", "the launch ended")
        assert result("End")["ok"]
        send(f"/end session {sid}")
        assert result("End again")["ok"]
        send("/end launch abcdefgh")
        r = result("End of an unknown launch")
        assert not r["ok"] and r["code"] == "no_session", r
        print("End ends the launch, again answers ok, and an unknown launch is refused")

        # Codex, in a worktree.
        send(f"/launch --worktree codex {repo} add a test")
        first = update(lambda m: m.get("agent") == "codex", "the Codex launch's first update")
        r = result("the Codex launch.start result")
        cid = r["data"]["launch"]
        assert first["launch"] == cid and first["state"] == "starting" and first["worktree"], first
        ev = update(lambda m: m.get("launch") == cid and m["state"] in ("bound", "failed"), "the Codex binding")
        assert ev["state"] == "bound" and ev["attach_hint"].startswith("codex resume "), ev
        # The thread runs in a worktree of the repository under Codex's home.
        started = launch.wait_for(log, lambda r: "thread_start" in r, "the Codex thread")["thread_start"]
        worktrees = os.path.realpath(os.path.join(os.environ["CODEX_HOME"], "worktrees"))
        assert started["cwd"].startswith(worktrees + "/" + cid + "/") and started["cwd"].endswith("/repo"), started
        launch.wait_for(log, lambda r: r.get("delivered") == "add a test", "the Codex instruction")
        send(f"/end launch {cid}")
        update(lambda m: m.get("launch") == cid and m["state"] in ("ended", "cancelled"), "the Codex launch ended")
        assert result("End of the Codex launch")["ok"]
        print("a Codex launch in a worktree is bound, and ended")

        send("/quit")
        assert client.wait(timeout=10) == 0
        client = None
        unknown = [r for r in launch.records(log) if r.get("unknown")]
        assert not unknown, unknown
        print("swift launch e2e: ok")
    except BaseException:
        print("fake agents:\n" + "".join(json.dumps(r) + "\n" for r in launch.records(log)), file=sys.stderr)
        print("daemon log (end):\n" + daemon.log_text()[-4000:], file=sys.stderr)
        raise
    finally:
        if client is not None:
            client.kill()
        daemon.stop()  # Claude Code's process ends with it
        launch.owned_gone()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="End-to-end check of launching from the Swift client.")
    parser.add_argument("denrei", help="the denrei binary")
    parser.add_argument("swift", help="the denrei-swift-dev binary")
    args = parser.parse_args()
    launch.DENREI = os.path.abspath(args.denrei)
    with tempfile.TemporaryDirectory(prefix="denrei-e2e-") as work:
        main(work, os.path.abspath(args.swift))
