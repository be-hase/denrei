// -*- mode: Bluespec; -*-
//
// Session lifecycle of the denrei daemon, as specified in
// docs/spec/03-session-lifecycle.md, with the parts of 02-agent-adapters
// (hooks, launching, the daemon's Claude processes, launch settings) and
// 05-protocol (commands, approvals, sealed messages) that the lifecycle
// depends on.
//
// The model follows the spec text, not the implementation. State and action
// names match the ones 03 uses (Active, Idle, Running, AwaitingApproval,
// Stopping, rcOn, rcOff, handle(Prompt), launchBind, ...). Every invariant
// listed in 03 under "Invariants (checked by the model)" is a named `val`
// below; so are eleven of launched sessions (02, Where a Claude Code
// conversation is; Settings), and `allInvariants` is the conjunction of them
// all.
//
// One state record `st` holds the daemon's view and the ghost history the
// invariants need. Hooks are the agent's side: any hook the spec allows in a
// state may arrive at any time. Time is a logical clock that `tick` advances;
// timeouts are actions that may happen at any time. README.md lists what is
// left out.
module lifecycle {

  // ---------------------------------------------------------------------------
  // Parameters
  // ---------------------------------------------------------------------------

  pure val SESSIONS: Set[str] = Set("s1", "s2")
  // Session ids the PC turns on first. s2 is first made by a launch (it can be
  // turned on at the PC after that), so that launches have an id to bind to.
  pure val PC_SESSIONS: Set[str] = Set("s1")
  // d1 and d2 are paired; dx never is (a stranger, who can only try sealed
  // messages through the relay, since a channel needs a paired key).
  pure val DEVICES: Set[str] = Set("d1", "d2", "dx")
  pure val PAIRED: Set[str] = Set("d1", "d2")
  pure val REVOCABLE: Set[str] = Set("d2")  // d1 stays paired, so runs keep a device
  pure val LAUNCHES: Set[int] = Set(1, 2, 3)
  pure val MAX_LAUNCHED: int = 2   // maxLaunched
  pure val QUEUE_LIMIT: int = 2    // queueLimit
  pure val STALE: int = 3          // staleThreshold, in ticks
  pure val RESULT_TTL: int = 5     // how long command results are kept (05: 7 days, more than staleThreshold)
  pure val MAX_CMDS: int = 12      // commands created in one run
  pure val MAX_TIME: int = 20      // keeps the clock finite
  pure val MAX_RESTARTS: int = 2   // daemon restarts in one run
  // A launch's settings (model, effort, permission mode) are one value, 0 to
  // 2; a launch starts with 0.

  // ---------------------------------------------------------------------------
  // Types
  // ---------------------------------------------------------------------------

  type Status = NoSession | Active | Closed
  type Turn = Idle | Running | AwaitingApproval | Stopping
  type ApprState = Pending | Allowed | Denied | Expired | DecidedAtPc
  // Held: the prompt of a Codex launch, kept with it until it is bound.
  type InstrState = Held | Queued | Delivered | Discarded | Unknown
  type LaunchState = Unused | Starting | Bound | Failed | Cancelled | Ended
  type Op = Prompt | Stop | Decide | RcOff | End | Close | LaunchStart | Settings | Release
  // Where a launched Claude conversation is (its launch's `held`): in the
  // daemon's process; being let go of (the process is told to go, and hasn't
  // exited yet); let go of (no process runs it); open at the Mac; or held by
  // a process left from before a restart that the daemon couldn't end, or
  // couldn't tell is that process.
  type Holder = Daemon | Releasing | Released | Mac | Leftover

  type Session = {
    status: Status,
    incarnation: int,    // how many times a session was made with this id
    rc: bool,
    epoch: int,          // rc_epoch
    epochStart: int,     // when the current epoch began
    synced: bool,
    turn: Turn,
    gen: int,            // turn_gen
    stopWaiting: bool,   // the Stop hook waits for a device
    stopRequested: bool, // stop_requested: waits for the PC's decision, then for the next tool
    queue: List[int],    // instruction ids (= command ids), in arrival order
    appr: int,           // the latest approval of the session, 0 for none
    launch: int,         // the launch the session is bound to, 0 for none
    pcTurnAt: int,       // when the latest turn started at the PC
    connectedBy: str,    // "pc" or "launch": how the current rc on came about
    // A session the daemon runs: the driver of its process hands an
    // instruction to the process in two steps, an offer (the waiter is marked
    // as delivering it) and a claim (it is taken off the queue).
    offered: int,        // the instruction offered and not yet claimed, 0 for none
    offerRun: int,       // the run of the process it was offered to
    rewaitRun: int,      // the run whose driver is to wait again (its claim failed), 0 for none
  }

  type Approval = {
    session: str,
    gen: int,
    state: ApprState,
    deviceOpen: bool,    // device_open
    digest: int,
    by: str,             // a device, "pc" or "stop"
    byAuthorized: bool,  // the device was paired and not revoked when it decided
    answer: str,         // what the waiting PermissionRequest hook returned: "", "allow", "deny"
    decisions: int,      // ghost: how many times it was decided
    ran: bool,           // ghost: the tool ran (seen as its PostToolUse)
  }

  type Instr = {
    session: str,
    epoch: int,
    state: InstrState,
    device: str,
    devSeq: int,         // ghost: the device's own send order
    devAt: int,          // sent_at on the device's own clock
    reply: bool,         // carries after_seq: a reply to what the device saw
    viaSealed: bool,     // its command arrived as a sealed message
    launch: int,         // the launch whose prompt this is, 0 for none
    gen: int,            // the turn it started, once delivered
    acked: bool,         // a hook of that turn arrived
    revokedBefore: bool, // ghost: its device was revoked before it was delivered
    openStops: Set[int], // ghost: the stops whose window was open when it was queued
    process: int,        // ghost: the daemon's Claude process it was delivered to (1 for the first), 0 for none
  }

  type Launch = {
    state: LaunchState,
    session: str,
    device: str,
    requestOk: bool,     // asked for by a paired, non-revoked device
    everBound: bool,
    boundEpoch: int,
    prompt: int,         // the instruction id of its prompt
    claude: bool,        // the agent: Claude Code, or else Codex
    // Codex: bound to a session the daemon didn't know, which stands for a new
    // thread here, and the session's turn generation then: with no turn
    // since, Codex has no rollout of the thread and can't open it again.
    fresh: bool,
    bindGen: int,
    // Codex: End was asked for, and what the thread runs isn't known to have
    // ended yet (`codexEnds`, `codexEndFails`): the launch is still bound.
    ending: bool,
    // launch.settings (02, Settings)
    settings: int,       // the settings stored with the launch and shown
    taken: int,          // ghost: the settings the agent last took (the process's, the thread's)
    // Claude Code: the daemon's process (02, Where a Claude Code conversation is)
    owned: bool,         // run in a process of the daemon's (false: a background session of an earlier version)
    held: Holder,        // where the conversation is
    macOpen: bool,       // opened at the Mac during a turn: let go of when the turn ends
    releaseAfterTurn: bool, // session.release during a turn: let go of when the turn ends
    releasingTo: Holder, // while `releasing`: where the conversation goes once the process is gone
    latestRun: int,      // the number of its latest process (numbered across launches), 0 for none
    firstRun: int,       // the number of its first process: from it to `latestRun` they are its own
    starting: bool,      // its latest process is still to start (once the one before it has exited)
    // The driver has done what comes before the start (the catch-up of what
    // was written at the Mac, which takes a while): the start itself checks
    // again (`ownedStarts`).
    observed: bool,
    // A process the daemon ran for it before a restart (known by its pid and
    // start time, which stay stored), which may have outlived a daemon that
    // was killed: `leftover` until it is known to be gone; `leftoverDue`
    // while the driver is still to deal with it (`leftoverDone`).
    leftover: bool,
    leftoverDue: bool,
    // Not looked at by the watcher since a restart: what the daemon knows of
    // the terminal is gone with the restart. Held `released`, devices see it
    // `releasing`, with no command for the Mac, until the watcher has read
    // the session records (`ownedScan`) or a process of it has started.
    unscanned: bool,
    runs: int,           // the processes started for it
    changes: List[(int, int)], // settings changes sent to the process, not yet answered: (new, the ones before)
    midTurn: bool,       // ghost: the process took new settings during a turn
  }

  // A device command. -1 marks an optional field left out.
  type Cmd = {
    id: int,             // command_id
    device: str,
    devSeq: int,         // ghost: the device's own send order
    devAt: int,          // sent_at on the device's own clock
    op: Op,
    session: str,
    launch: int,         // session.end by launch; 0: by session
    sentAt: int,         // sent_at corrected by the clock offset: the daemon's time
    sealed: bool,
    epoch: int,          // prompt.send epoch (required when sealed)
    afterAt: int,        // prompt.send after_seq, as the time of that event
    gen: int,            // turn.stop gen (required when sealed)
    n: int,              // approval.decide n
    digest: int,         // approval.decide digest (required when sealed)
    allow: bool,
    claude: bool,        // launch.start: the agent
    settings: int,       // launch.settings: the full new set
    interrupt: bool,     // session.release: interrupt the turn under way
  }

  type State = {
    now: int,
    sessions: str -> Session,
    approvals: int -> Approval,
    nextAppr: int,
    instrs: int -> Instr,
    launches: int -> Launch,
    revoked: Set[str],
    nextCmd: int,
    devSeq: str -> int,
    devClock: str -> int,        // each device's own clock
    outbox: str -> List[Cmd],    // unconfirmed commands, in send order
    channel: str -> List[Cmd],   // in flight on the device's channel
    onChannel: str -> Set[int],  // sent on the current connection
    sealedInFlight: Set[Cmd],    // sealed commands in flight through the relay (unordered)
    seen: int -> int,            // commands_seen: command_id -> when it was handled, kept RESULT_TTL
    // For each session, the stops the daemon took whose window is still open:
    // (sender, sent_at on the sender's clock, command_id). Each stop has its
    // own window (the longer of staleThreshold and 11 minutes after it was
    // received); stopWindowEnds ends them.
    stopWindows: str -> Set[(str, int, int)],
    // For each session and sender, the latest stop by sent_at: (sent_at,
    // command_id), (-1, 0) for none, told by its command_id 0 (a device's
    // clock may be set back to -1 or below). Stored: after a restart it is
    // compared again, for a window counted from the daemon's start.
    stopRecords: str -> (str -> (int, int)),
    restarts: int,
    // Ghost history for the invariants.
    stoppedRefusals: int,        // instructions refused only for `stopped`
    // The stops whose window is open, as the spec defines it: (command_id,
    // when the window began). Windows are as long as each other, so they end
    // in the order they began; after a restart all of them begin again.
    windows: Set[(int, int)],
    effects: int -> int,
    effectAuth: int -> bool,
    queuedCount: int -> int,
    deliverCount: int -> int,
    launchStartCounts: Set[int],
    // Stops the daemon took (that recorded their sent_at): (device, devSeq,
    // came sealed, epoch, the instructions queued in the session when it
    // arrived, sent_at on the device's clock, whether it took effect: false
    // for one that changed nothing, the turn already stopping; command_id).
    stopsApplied: str -> Set[(str, int, bool, int, Set[int], int, bool, int)],
    notices: Set[(str, str)],         // ghost: notices to devices of the daemon's Claude processes (session, kind)
    // ghost: how the daemon let go of its Claude processes: "idle", "release",
    // "afterTurn" (release during a turn), "interrupt", "mac" (opened there
    // while idle), "macAfterTurn", "macAtWrite" (found there right before an
    // instruction was written), "missed" (it missed what was said there), "exit" (it ended by itself), "restart" (a
    // turn under way at a daemon restart), "handoff" (handed to a terminal at
    // the Mac while idle)
    letGoBy: Set[str],
    // The daemon's Claude processes. Numbered as they are asked for (`run`);
    // the daemon runs one process of a conversation at a time: the next one
    // starts once the one before it has exited.
    lastRun: int,
    live: str -> int,            // the run of the process that runs the session's conversation, 0 for none
    // The world: the conversation is open in a terminal at the Mac (a Claude
    // Code process that isn't the daemon's). The daemon learns of it only by
    // looking (`macOpens`, `macCloses`, and right before a start).
    // An idle process of the Claude desktop app isn't one: it holds nothing
    // (02, Who has it at the Mac), and is left out but for the turns it takes
    // (`macAnswers`).
    terminal: str -> bool,
    // The world: a turn, or a command it started, runs in that terminal.
    terminalWorks: str -> bool,
    // A device asked to go on with the conversation once that terminal is idle
    // (`session.take_over` `when_idle`): that device, or none (""). Kept in
    // memory only.
    closeWhenIdle: str -> str,
    // ghost: each terminal closed for a device: (whether it worked then,
    // whether that device, or none, asked to stop what runs in it).
    closed: Set[(bool, bool)],
    // The world: something was said at the Mac that the daemon's process of the
    // conversation doesn't know of, having started before. The daemon learns of
    // it only by reading the transcript, right before it writes an instruction.
    missed: str -> bool,
    // The world: Claude Code's session records for the conversation can't be
    // read right now. Every read of them fails closed.
    unreadable: str -> bool,
    // A hand-off to a terminal at the Mac (`resume.release` from the Mac,
    // `handOff`): the daemon keeps the conversation for it, 0 for none, 1
    // while the process that asked for it lives (`denrei resume`, known by its
    // pid and start time, which the agent it runs in its place keeps), 2 for a
    // time (that process couldn't be told). Kept in memory only.
    reserved: str -> int,
    // The world: what that hand-off's process is at. 0 none (gone), 1
    // `denrei resume` waits for the conversation to be free, 2 it runs the
    // agent in its place, whose session record isn't written yet (it may
    // write the conversation; the daemon can't see it), 3 that record is
    // written (it is open at the Mac, `openElsewhere`).
    handTerm: str -> int,
    // ghost: how the daemon kept the latest hand-off (1, 2 as `reserved`),
    // and the daemon restarts there had been when it was asked for.
    handKind: str -> int,
    handAt: str -> int,
    // ghost: what the daemon last saw of it, by the watcher or the check
    // right before a start: open there. A restart keeps it: what was seen
    // open before is not known closed until someone looks again.
    seenOpen: str -> bool,
    // ghost: the daemon has read the session records for the conversation
    // (the watcher, or the check right before a start) since its last
    // restart.
    looked: str -> bool,
    // ghost: each time devices were told the conversation is free for the
    // Mac (a release's `released` result; the command that continues it there is the session's attach hint,
    // shown while it is `released`): (session, whether it was free then, as
    // `toldFree` has it).
    freeTold: Set[(str, bool)],
    // ghost: what happened to the daemon's processes ("startWhileReleasing",
    // "releasingExit", "releasedToMac", "staleExit", "openElsewhere",
    // "endedExit", "endedFree", "restartReleasing", "leftover",
    // "leftoverGone", "leftoverStays", "leftoverGoneLater", "queuedForLeftover",
    // "startAfterLeftover", "claimFailed", "rewaited", "releaseUnscanned",
    // "scanned", "scanReleased", "unreadable", "foundOpen", "startUnreadable",
    // "claimAtMac", "deliveredAtMac", "handedOff", "handedRegistered",
    // "deliveredMissing", "split", "tookOver", "queuedForHandoff", "handoffTakenUp", "startRefused", "handoffTaken")
    events: Set[str],
  }

  var st: State

  // ---------------------------------------------------------------------------
  // Helpers
  // ---------------------------------------------------------------------------

  pure def getOr(m: a -> b, k: a, d: b): b =
    if (m.keys().contains(k)) m.get(k) else d

  pure def inc(m: int -> int, k: int): int -> int = m.put(k, getOr(m, k, 0) + 1)

  pure def digestOf(n: int): int = n * 10 + 7

  pure val NO_SESSION: Session = {
    status: NoSession, incarnation: 0, rc: false, epoch: 0, epochStart: 0, synced: true,
    turn: Idle, gen: 0, stopWaiting: false, stopRequested: false,
    queue: List(), appr: 0, launch: 0, pcTurnAt: 0,
    connectedBy: "none", offered: 0, offerRun: 0, rewaitRun: 0,
  }

  pure val UNUSED_LAUNCH: Launch = {
    state: Unused, session: "", device: "", requestOk: false,
    everBound: false, boundEpoch: 0, prompt: 0,
    claude: true, fresh: false, bindGen: 0, ending: false, settings: 0, taken: 0,
    owned: false, held: Released, macOpen: false, releaseAfterTurn: false,
    releasingTo: Released, latestRun: 0, firstRun: 0, starting: false, observed: false, leftover: false, leftoverDue: false, unscanned: false, runs: 0,
    changes: List(), midTurn: false,
  }

  pure def sess(st: State, s: str): Session = st.sessions.get(s)

  pure def setS(st: State, s: str, ss: Session): State =
    { ...st, sessions: st.sessions.set(s, ss) }

  pure def authorized(st: State, d: str): bool =
    PAIRED.contains(d) and not(st.revoked.contains(d))

  pure def pendingAppr(st: State, s: str): bool = {
    val n = sess(st, s).appr
    n > 0 and st.approvals.get(n).state == Pending and st.approvals.get(n).session == s
  }

  pure def openOnDevices(st: State, s: str): bool =
    pendingAppr(st, s) and st.approvals.get(sess(st, s).appr).deviceOpen

  // Devices' instructions, stops and decisions are taken only from a synced
  // session.
  pure def ready(ss: Session): bool = ss.synced

  pure def setInstr(st: State, id: int, f: Instr => Instr): State =
    { ...st, instrs: st.instrs.set(id, f(st.instrs.get(id))) }

  // Queued instructions are dropped and devices told why.
  pure def discardQueue(st: State, s: str): State = {
    val q = sess(st, s).queue
    val instrs2 = q.foldl(st.instrs, (m, id) => m.set(id, { ...m.get(id), state: Discarded }))
    setS({ ...st, instrs: instrs2 }, s, { ...sess(st, s), queue: List() })
  }

  // Delivered instructions no hook has shown: "may not have arrived".
  pure def markUnknown(st: State, s: str): State =
    { ...st, instrs: st.instrs.keys().mapBy(id => {
        val i = st.instrs.get(id)
        if (i.session == s and i.state == Delivered and not(i.acked)) { ...i, state: Unknown } else i
      }) }

  // A hook of the current turn shows a delivered instruction arrived.
  pure def ackTurn(st: State, s: str): State = {
    val g = sess(st, s).gen
    { ...st, instrs: st.instrs.keys().mapBy(id => {
        val i = st.instrs.get(id)
        if (i.session == s and i.state == Delivered and i.gen == g) { ...i, acked: true } else i
      }) }
  }

  pure def mapApprovals(st: State, s: str, f: Approval => Approval): State =
    { ...st, approvals: st.approvals.keys().mapBy(n => {
        val a = st.approvals.get(n)
        if (a.session == s) f(a) else a
      }) }

  pure def expireApprovals(st: State, s: str): State =
    mapApprovals(st, s, a =>
      if (a.state == Pending) { ...a, state: Expired, deviceOpen: false } else a)

  pure def closeOnDevices(st: State, s: str): State =
    mapApprovals(st, s, a => { ...a, deviceOpen: false })

  pure def recordEffect(st: State, c: Cmd): State =
    { ...st,
      effects: inc(st.effects, c.id),
      effectAuth: st.effectAuth.put(c.id, getOr(st.effectAuth, c.id, true) and authorized(st, c.device)) }

  // Launches that count toward maxLaunched: starting, and bound whose session
  // is active with rc on.
  pure def countingLaunches(st: State): int =
    LAUNCHES.filter(l => {
      val L = st.launches.get(l)
      L.state == Starting or
        (L.state == Bound and sess(st, L.session).status == Active and sess(st, L.session).rc)
    }).size()

  // A session that had a stopping turn or a stop waiting for the PC.
  pure def stopInFlight(ss: Session): bool = ss.turn == Stopping or ss.stopRequested

  // The launch session s is bound to, 0 for none.
  pure def launchOf(st: State, s: str): int = {
    val l = sess(st, s).launch
    if (l > 0 and st.launches.get(l).session == s) l else 0
  }

  pure def setL(st: State, l: int, L: Launch): State =
    { ...st, launches: st.launches.set(l, L) }

  // The bound launch of session s whose conversation the daemon runs in a
  // process of its own (Claude Code), 0 for none.
  pure def ownedOf(st: State, s: str): int = {
    val l = launchOf(st, s)
    if (l > 0 and st.launches.get(l).state == Bound and st.launches.get(l).owned) l else 0
  }

  pure def isOwned(st: State, s: str): bool = ownedOf(st, s) > 0

  // The launch, bound or since ended, whose conversation session s still
  // shows (its current launch), 0 for none: where its conversation is is
  // followed for as long as devices may be shown it.
  pure def placeOf(st: State, s: str): int = {
    val l = sess(st, s).launch
    if (l > 0 and st.launches.get(l).session == s and st.launches.get(l).owned
        and (st.launches.get(l).state == Bound or st.launches.get(l).state == Ended)) l else 0
  }

  // The daemon holds session s's conversation (held `daemon`) and its latest
  // process runs (it has started and not exited).
  pure def daemonRuns(st: State, s: str): bool =
    isOwned(st, s) and {
      val L = st.launches.get(ownedOf(st, s))
      L.held == Daemon and st.live.get(s) == L.latestRun
    }

  // Who sends session s's hooks: for a session the daemon runs, a process of
  // the daemon's for it, while it runs (one being let go of included; the
  // hooks of a process at the Mac with the conversation open are ignored);
  // for any other, the agent's.
  pure def agentHook(st: State, s: str): bool = not(isOwned(st, s)) or st.live.get(s) > 0

  // The instruction offered to session s's current process is still to be
  // claimed, and the offer still stands: the waiter is the one it was offered
  // to, and the instruction is still first in the queue (a stop, or anything
  // else that drops what is queued, withdraws it).
  pure def offerOpen(st: State, s: str): bool = {
    val ss = sess(st, s)
    ss.offered > 0 and ss.offerRun == st.live.get(s) and ss.stopWaiting
      and ss.queue.length() > 0 and ss.queue.head() == ss.offered
  }

  // The driver of session s's current process is still to claim an offer, or
  // to wait again after a claim failed.
  pure def claimDue(st: State, s: str): bool = {
    val ss = sess(st, s)
    ss.offered > 0 and ss.offerRun > 0 and ss.offerRun == st.live.get(s)
  }
  pure def rewaitDue(st: State, s: str): bool = {
    val ss = sess(st, s)
    ss.rewaitRun > 0 and ss.rewaitRun == st.live.get(s)
  }

  // The daemon's current process is busy: a turn of its own is under way (not
  // one of a process it is letting go of, while the next one is still to
  // start), or an instruction is being handed to it.
  pure def ownedBusy(st: State, s: str): bool =
    daemonRuns(st, s) and (sess(st, s).turn != Idle or offerOpen(st, s))

  // A process of the daemon's left from before a restart, which may run
  // session s's conversation, isn't known to be gone; the driver is still to
  // deal with it; the driver couldn't end it (it runs on as a process that
  // isn't the daemon's).
  pure def leftoverOf(st: State, s: str): bool =
    LAUNCHES.exists(k => st.launches.get(k).session == s and st.launches.get(k).leftover)
  pure def leftoverDueOf(st: State, s: str): bool =
    LAUNCHES.exists(k => st.launches.get(k).session == s and st.launches.get(k).leftoverDue)
  pure def leftoverStuck(st: State, s: str): bool =
    LAUNCHES.exists(k => st.launches.get(k).session == s and st.launches.get(k).leftover
                         and not(st.launches.get(k).leftoverDue))

  // A process that isn't the daemon's has the conversation open: a terminal
  // at the Mac, or a leftover the driver couldn't end (its session record).
  pure def openElsewhere(st: State, s: str): bool =
    st.terminal.get(s) or st.handTerm.get(s) == 3 or leftoverStuck(st, s)

  // No process of the daemon's runs session s's conversation, is still to
  // start for it, or is left from before a restart.
  pure def noProcess(st: State, s: str): bool =
    st.live.get(s) == 0 and not(leftoverOf(st, s))
      and LAUNCHES.forall(k => not(st.launches.get(k).session == s and st.launches.get(k).starting))

  // A process of the daemon's for launch l runs or is still to start; or one
  // of its own runs, is still to start, or is left from before a restart.
  pure def ownDaemonProcess(st: State, l: int): bool = {
    val L = st.launches.get(l)
    val r = getOr(st.live, L.session, 0)
    L.starting or (r > 0 and L.firstRun > 0 and L.firstRun <= r and r <= L.latestRun)
  }
  pure def ownProcess(st: State, l: int): bool = ownDaemonProcess(st, l) or st.launches.get(l).leftover

  // The conversation of session s is free for the Mac: let go of, and no
  // process of the daemon's runs it, is still to start or is left from
  // before a restart. (Open at the Mac already, it isn't offered again:
  // opening it a second time would fork it.)
  pure def freeNow(st: State, s: str): bool = {
    val l = ownedOf(st, s)
    l > 0 and st.launches.get(l).held == Released and not(st.launches.get(l).unscanned) and noProcess(st, s)
  }

  // What is true of a conversation whenever devices see the command for the
  // Mac: free now, and the daemon has looked at the session records since
  // its last restart and last saw nothing open there.
  pure def freeKnown(st: State, s: str): bool =
    freeNow(st, s) and st.looked.get(s) and not(st.seenOpen.get(s))

  // When devices are told it is free, no other process has it open either
  // (`openElsewhere`): each of those reads the records right before. (A
  // terminal may open it any time after.)
  pure def toldFree(st: State, s: str): bool = freeKnown(st, s) and not(openElsewhere(st, s))

  // The watcher can tell the daemon's process of launch l from others: it
  // knows its pid, which it doesn't for one still to start with no process
  // of the launch's before it running.
  pure def watched(st: State, l: int): bool = {
    val L = st.launches.get(l)
    val r = st.live.get(L.session)
    (L.state == Bound or L.state == Ended) and L.owned and L.held != Leftover
      and not(L.held == Daemon and not(r > 0 and L.firstRun <= r and r <= L.latestRun))
  }

  // Whether launch l may bind session s: one the daemon doesn't know, or (a
  // launch that resumes a conversation) its session while it is closed or rc
  // off with no other launch of it starting or bound, and none that ended
  // still holding it (a process of its being let go of, or left from before
  // a restart).
  pure def resumable(st: State, l: int, s: str): bool = {
    val ss = sess(st, s)
    val otherLaunch = st.launches.keys().exists(k =>
      k != l and st.launches.get(k).session == s
        and (st.launches.get(k).state == Starting or st.launches.get(k).state == Bound))
    val stillHeld = st.launches.keys().exists(k => {
      val K = st.launches.get(k)
      k != l and K.session == s and K.owned and (K.held == Releasing or K.held == Leftover or K.leftover)
    })
    (ss.status == NoSession or ss.status == Closed or (ss.status == Active and not(ss.rc)))
      and not(otherLaunch) and not(stillHeld)
  }

  // Whether a Stop hook of session s waits for a device. In a session the
  // daemon runs, its current process waits after a turn; one it is letting go
  // of waits for nothing (what is queued goes to the next one).
  pure def stopWaits(st: State, s: str): bool =
    sess(st, s).rc and (not(isOwned(st, s)) or daemonRuns(st, s))

  // Approvals closed by a new turn: one handed back to the terminal counts as
  // decided at the PC (denied there); one still open on devices expires.
  pure def closeAtPc(st: State, s: str): State =
    mapApprovals(st, s, a =>
      if (a.state == Pending and not(a.deviceOpen))
        { ...a, state: DecidedAtPc, by: "pc", byAuthorized: true, decisions: a.decisions + 1 }
      else if (a.state == Pending) { ...a, state: Expired, deviceOpen: false }
      else a)

  // A session made anew from no session: the next incarnation, its counters
  // above what any earlier one with the id reached (they are never reset).
  pure def created(ss: Session): Session =
    if (ss.status == NoSession) { ...ss, incarnation: ss.incarnation + 1 } else ss

  // ---------------------------------------------------------------------------
  // Shared effects
  // ---------------------------------------------------------------------------

  // An approval of a session the daemon runs that ends unanswered (its wait
  // ran out, rc off) is denied: there is no terminal to hand it to. The turn
  // goes on.
  pure def denyPending(st: State, s: str): State = {
    val ss = sess(st, s)
    if (not(pendingAppr(st, s))) st
    else {
      val a = st.approvals.get(ss.appr)
      setS({ ...st, approvals: st.approvals.set(ss.appr,
               { ...a, state: Denied, deviceOpen: false, by: "daemon", byAuthorized: true,
                 answer: "deny", decisions: a.decisions + 1 }) },
           s, { ...ss, turn: Running })
    }
  }

  // The daemon lets go of session s's Claude process (held `daemon`): its
  // input closes, so it waits for no instruction, and settings changes sent
  // to it are answered no more. The conversation is `releasing` until the
  // process has exited (`ownedExited`), and then goes to `where`: `released`,
  // or `mac` with the conversation open there. A process still to start
  // starts and goes at once, or doesn't start (`ownedStarts`). `why`: ghost,
  // how it came about.
  pure def letGo(st: State, s: str, where: Holder, why: str): State = {
    val l = ownedOf(st, s)
    val L = st.launches.get(l)
    // A conversation known to be open at the Mac stays the Mac's, whatever
    // the reason to let go.
    val dest = if (L.macOpen) Mac else where
    val st1 = setL(st, l, { ...L, held: Releasing, releasingTo: dest, macOpen: false,
                            releaseAfterTurn: false, changes: List() })
    { ...setS(st1, s, { ...sess(st1, s), stopWaiting: false }), letGoBy: st.letGoBy.union(Set(why)) }
  }

  // Session s's conversation goes to `where` with no process left to wait
  // for (its process ended by itself, or didn't start).
  pure def gone(st: State, s: str, where: Holder): State = {
    val l = ownedOf(st, s)
    val st1 = setL(st, l, { ...st.launches.get(l), held: where, macOpen: false, releaseAfterTurn: false,
                            changes: List() })
    setS(st1, s, { ...sess(st1, s), stopWaiting: false })
  }

  // Right before launch l's conversation, held `released`, is shown so, the
  // daemon reads the session records (fail-closed): another process has it
  // open, it is the Mac's; they
  // can't be read, it stays shown `releasing` (`unscanned`) until the
  // watcher's next look; else it is `released`, looked at.
  pure def readRecords(st: State, l: int): State = {
    val L = st.launches.get(l)
    val s = L.session
    if (st.unreadable.get(s))
      { ...setL(st, l, { ...L, unscanned: true }), events: st.events.union(Set("unreadable")) }
    else if (openElsewhere(st, s))
      { ...setL(st, l, { ...L, held: Mac }),
        seenOpen: st.seenOpen.set(s, true), looked: st.looked.set(s, true),
        events: st.events.union(Set("foundOpen")) }
    else { ...setL(st, l, { ...L, unscanned: false }),
           seenOpen: st.seenOpen.set(s, false), looked: st.looked.set(s, true) }
  }

  // The process of launch l, `releasing`, is gone (or didn't start): the
  // conversation is where it was to go, `released` only after the records
  // are read (`readRecords`). Devices aren't told: the session shows where it
  // is. What was queued while it went to the Mac waits there.
  pure def arrive(st: State, l: int, where: Holder): State = {
    val st0 = setL(st, l, { ...st.launches.get(l), held: where })
    val st1 = if (where == Released) readRecords(st0, l) else st0
    { ...st1, events: st1.events.union(Set(if (where == Mac) "releasedToMac" else "releasingExit")) }
  }

  // Instructions wait for session s's conversation, open at the Mac until
  // now: closed there, they start the daemon's process, as an instruction for
  // a conversation let go of does (`handlePrompt`), unless a process left
  // from before a restart is still to be dealt with, or it is kept for a
  // terminal it was handed to (`reserved`), whose end takes them up.
  pure def takeUpQueued(st: State, s: str): State =
    if (sess(st, s).queue.length() == 0 or ownedOf(st, s) == 0 or leftoverDueOf(st, s)
        or st.reserved.get(s) > 0) st
    else {
      val st1 = startProcess(st, s)
      { ...st1, events: st1.events.union(Set("startAfterMac")) }
    }

  // Session s's Claude process is gone with its turn: a turn under way is
  // over and its approvals close; an instruction it was given that nothing of
  // it showed may not have arrived.
  pure def processGone(st: State, s: str): State = {
    val st1 = expireApprovals(markUnknown(st, s), s)
    setS(st1, s, { ...sess(st1, s), turn: Idle, stopRequested: false, stopWaiting: false })
  }

  // A turn of session s ended (Stop): a Claude process the daemon is to let
  // go of goes now, to the Mac (the conversation was opened there during the
  // turn, and is open there still) or released (session.release during the turn), and what is queued
  // is dropped. Otherwise it waits for the next instruction. The Stop of a
  // process the daemon is letting go of changes nothing more.
  pure def turnOver(st: State, s: str): State = {
    val l = ownedOf(st, s)
    if (l == 0 or not(daemonRuns(st, s))) st
    else {
      val L = st.launches.get(l)
      // The records are read again: closed at the Mac since, the daemon keeps it.
      val kept = L.macOpen and not(st.unreadable.get(s)) and not(openElsewhere(st, s))
      val st0 = if (kept) { ...setL(st, l, { ...L, macOpen: false }),
                            seenOpen: st.seenOpen.set(s, false), looked: st.looked.set(s, true),
                            events: st.events.union(Set("keptAfterMac")) }
                else st
      if (st0.launches.get(l).macOpen) letGo(st0, s, Mac, "macAfterTurn")
      else if (L.releaseAfterTurn) letGo(discardQueue(st0, s), s, Released, "afterTurn")
      else st0
    }
  }

  // rcOff: discard queued instructions, close approvals on devices (they stay
  // pending at the PC), release a waiting Stop hook.
  // A conversation the daemon runs: its approval is denied, and its launch
  // ends. Its process is let go of (it exits later; one still to start
  // starts only to go, or doesn't start): held, the conversation is
  // `releasing` until the process has exited (`ownedExited`), and then
  // `released`, or `mac` if it was opened there during the turn. Otherwise
  // where it is stays as it is: one open at the Mac stays the Mac's until
  // the watcher sees it closed there.
  pure def doRcOff(st: State, s: str): State = {
    val l = ownedOf(st, s)
    val st0 = if (l > 0) denyPending(st, s) else st
    val st1 = closeOnDevices(discardQueue(st0, s), s)
    val L1 = getOr(st1.launches, l, UNUSED_LAUNCH)
    val st2 = if (l > 0)
        setL(st1, l, { ...L1, state: Ended,
                       held: if (L1.held == Daemon) Releasing else L1.held,
                       releasingTo: if (L1.held == Daemon) (if (L1.macOpen) Mac else Released)
                                    else L1.releasingTo,
                       macOpen: false, releaseAfterTurn: false, changes: List() })
      else if (launchOf(st1, s) > 0)
        setL(st1, launchOf(st1, s), { ...st1.launches.get(launchOf(st1, s)), ending: false })
      else st1
    setS(st2, s, { ...sess(st2, s), rc: false, stopWaiting: false })
  }

  // Whether a stop from a device would change the turn: not while one is
  // stopping or a stop waits for the PC.
  pure def stopApplies(st: State, s: str): bool = {
    val ss = sess(st, s)
    (ss.turn == Running or ss.turn == AwaitingApproval) and not(ss.stopRequested)
  }

  // The device side of a stop: Running or AwaitingApproval (still open on
  // devices: the waiting PermissionRequest returns deny) becomes Stopping.
  // An approval already handed back can't be revoked: stop_requested.
  // Queued instructions are discarded.
  pure def applyStop(st: State, s: str): State = {
    val ss = sess(st, s)
    if (not(stopApplies(st, s))) st
    else if (ss.turn == Running)
      discardQueue(setS(st, s, { ...ss, turn: Stopping }), s)
    else if (openOnDevices(st, s)) {
      val a = st.approvals.get(ss.appr)
      val st1 = { ...st, approvals: st.approvals.set(ss.appr,
        { ...a, state: Denied, deviceOpen: false, by: "stop", byAuthorized: true,
          answer: "deny", decisions: a.decisions + 1 }) }
      discardQueue(setS(st1, s, { ...ss, turn: Stopping }), s)
    } else
      discardQueue(setS(st, s, { ...ss, stopRequested: true }), s)
  }

  // The daemon asks for a Claude process for session s (from launch.start,
  // or `--resume` for an instruction once it let go of one, or while it lets
  // go of one), with the launch's settings: the next run, held `daemon` from
  // now on. It starts once no process of the conversation runs (one being let
  // go of is waited for), and the session records say the conversation isn't
  // open at the Mac (`ownedStarts`); it then waits for the next instruction,
  // and takes what is queued (`deliver`).
  pure def startProcess(st: State, s: str): State = {
    val l = ownedOf(st, s)
    val L = st.launches.get(l)
    val r = st.lastRun + 1
    val ev = st.events.union(if (L.held == Releasing) Set("startWhileReleasing") else Set())
    val st1 = setL({ ...st, lastRun: r, events: ev },
                   l, { ...L, held: Daemon, latestRun: r, firstRun: if (L.firstRun == 0) r else L.firstRun,
                        starting: true, observed: false, runs: L.runs + 1, changes: List(),
                        macOpen: false, releaseAfterTurn: false })
    setS(st1, s, { ...sess(st1, s), stopWaiting: false })
  }

  // ---------------------------------------------------------------------------
  // Device commands, as the daemon handles them (handle(...))
  // ---------------------------------------------------------------------------

  // Commands created on a device before the current epoch began are rejected.
  pure def inEpoch(ss: Session, c: Cmd): bool = c.sentAt >= ss.epochStart

  pure def handlePrompt(st: State, c: Cmd, viaSealed: bool): State = {
    val ss = sess(st, c.session)
    val otherwiseOk = ss.status == Active and ss.rc and ready(ss) and inEpoch(ss, c)
      // epoch and after_seq (required when sealed): old_epoch, newer_turn, and
      // an after_seq with no event yet is bad_request
      and (c.epoch == -1 or c.epoch == ss.epoch)
      and (c.afterAt == -1 or (c.afterAt >= ss.pcTurnAt and c.afterAt <= c.sentAt))
    // stopped: sent before a stop the same device sent and the daemon took,
    // while that stop's window is open (checked after the other reasons)
    val stopped = st.stopWindows.get(c.session).exists(w => w._1 == c.device and c.devAt < w._2)
    // A conversation the daemon runs: refused while it is being let go of
    // after its turn, or held by a leftover (`busy`). Open at the Mac (also
    // while a turn under way when it was opened there ends, and while it goes
    // there once its process has exited), it is queued and waits until it is
    // closed there (`macCloses`); kept for a terminal it was handed to, until
    // that hand-off ends (`handoffEnds`). A Codex session being ended takes
    // none (`busy`).
    val l = ownedOf(st, c.session)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    val away = (l > 0 and (L.held == Leftover or L.releaseAfterTurn))
      or getOr(st.launches, launchOf(st, c.session), UNUSED_LAUNCH).ending
    val atMac = l > 0 and (L.held == Mac or L.macOpen or (L.held == Releasing and L.releasingTo == Mac)
                           or st.reserved.get(c.session) > 0)
    if (otherwiseOk and stopped) { ...st, stoppedRefusals: st.stoppedRefusals + 1 }
    else if (not(otherwiseOk and not(away) and ss.queue.length() < QUEUE_LIMIT)) st
    else {
      val i: Instr = {
        session: c.session, epoch: ss.epoch, state: Queued, device: c.device,
        devSeq: c.devSeq, devAt: c.devAt, reply: c.afterAt != -1, viaSealed: viaSealed, launch: 0, gen: 0,
        acked: false, revokedBefore: false,
        openStops: st.windows.fold(Set(), (acc, w) => acc.union(Set(w._1))), process: 0,
      }
      val st1 = { ...st, instrs: st.instrs.put(c.id, i), queuedCount: inc(st.queuedCount, c.id) }
      val st2 = recordEffect(setS(st1, c.session, { ...ss, queue: ss.queue.append(c.id) }), c)
      // Let go of, or being let go of: the instruction starts its process
      // again (after the one being let go of has exited). While a process
      // left from before a restart is still to be dealt with, it only waits
      // for that (`leftoverDone`).
      if (atMac) { ...st2, events: st2.events.union(Set(if (st.reserved.get(c.session) > 0) "queuedForHandoff" else "queuedAtMac")) }
      else if (l > 0 and (L.held == Released or L.held == Releasing) and leftoverDueOf(st, c.session))
        { ...st2, events: st2.events.union(Set("queuedForLeftover")) }
      else if (l > 0 and (L.held == Released or L.held == Releasing)) startProcess(st2, c.session)
      else st2
    }
  }

  // With `gen`, only for that turn while it is the current one and not ended
  // (a stop for a turn that has ended, or an older one, takes nothing back and
  // records nothing). Without it, a stop while idle still discards what is
  // queued. A stop while one is in flight changes nothing. Every stop that gets
  // this far records its sent_at for its sender (the latest of them is kept).
  pure def handleStop(st: State, c: Cmd, viaSealed: bool): State = {
    val ss = sess(st, c.session)
    val ok = ss.status == Active and ss.rc and ready(ss) and inEpoch(ss, c)
      and (c.gen == -1 or (c.gen == ss.gen and ss.turn != Idle))
    val rec = st.stopRecords.get(c.session).get(c.device)
    val noted = { ...st,
      stopWindows: st.stopWindows.set(c.session, st.stopWindows.get(c.session).union(Set((c.device, c.devAt, c.id)))),
      stopRecords: if (rec._2 == 0 or c.devAt > rec._1) st.stopRecords.set(c.session, st.stopRecords.get(c.session).set(c.device, (c.devAt, c.id)))
                   else st.stopRecords,
      windows: st.windows.union(Set((c.id, st.now))) }
    val queued = ss.queue.foldl(Set(), (acc, id) => acc.union(Set(id)))
    val effective = not(stopInFlight(ss))
    val st1 = if (not(effective)) noted
      else if (stopApplies(noted, c.session)) applyStop(noted, c.session)
      else discardQueue(noted, c.session)
    val st2 = { ...st1, stopsApplied: st1.stopsApplied.set(c.session,
      st1.stopsApplied.get(c.session).union(Set((c.device, c.devSeq, viaSealed, ss.epoch, queued, c.devAt, effective, c.id)))) }
    if (not(ok)) st else recordEffect(st2, c)
  }

  // A decision for the latest approval, while pending and open on devices,
  // with its digest. An allow is applied only if the daemon's last check
  // right before it (the files of an edit, a Codex session's sandbox) passes
  // (`checkOk`); otherwise the request is handed back to the PC, or denied in
  // a session the daemon runs, which has no terminal to hand it to.
  pure def handleDecide(st: State, c: Cmd, checkOk: bool): State = {
    val ss = sess(st, c.session)
    val ok = ss.status == Active and ss.rc and ready(ss) and inEpoch(ss, c)
      and c.n > 0 and c.n == ss.appr
      and openOnDevices(st, c.session)
      and (c.digest == st.approvals.get(c.n).digest or (c.digest == -1 and not(c.sealed)))
    val a = st.approvals.get(c.n)
    if (not(ok)) st
    else if (c.allow and not(checkOk))
      recordEffect(if (isOwned(st, c.session)) denyPending(st, c.session)
                   else { ...st, approvals: st.approvals.set(c.n, { ...a, deviceOpen: false }) }, c)
    else {
      val a2 = { ...a,
        state: if (c.allow) Allowed else Denied, deviceOpen: false,
        by: c.device, byAuthorized: authorized(st, c.device),
        answer: if (c.allow) "allow" else "deny", decisions: a.decisions + 1 }
      val st1 = setS({ ...st, approvals: st.approvals.set(c.n, a2) }, c.session, { ...ss, turn: Running })
      recordEffect(ackTurn(st1, c.session), c)
    }
  }

  // On a Codex session it is End's, below.
  pure def handleRcOff(st: State, c: Cmd): State = {
    val ss = sess(st, c.session)
    val l = codexOf(st, c.session)
    if (not(ss.status == Active and ss.rc and inEpoch(ss, c))) st
    else if (l > 0) recordEffect(codexEnd(st, l), c)
    else recordEffect(doRcOff(st, c.session), c)
  }

  // The bound Codex launch of session s, with rc on, 0 for none.
  pure def codexOf(st: State, s: str): int = {
    val l = launchOf(st, s)
    if (l > 0 and st.launches.get(l).state == Bound and not(st.launches.get(l).claude)
        and sess(st, s).status == Active and sess(st, s).rc) l else 0
  }

  // End of Codex launch l: its thread is on the resident app-server, where
  // what it runs outlives the daemon's connection, so the session ends only
  // once that is known to have ended (`codexEnds`). Until then the launch is
  // `ending`: what is queued is dropped, approvals close, and a turn under way
  // is stopping. Asked again meanwhile, it changes nothing.
  pure def codexEnd(st: State, l: int): State = {
    val s = st.launches.get(l).session
    if (st.launches.get(l).ending) st
    else {
      val st1 = expireApprovals(discardQueue(setL(st, l, { ...st.launches.get(l), ending: true }), s), s)
      val ss = sess(st1, s)
      setS(st1, s, { ...ss, stopRequested: false, turn: if (ss.turn == Idle) Idle else Stopping })
    }
  }

  // End (session.end): launched sessions only, by launch or by session. A
  // starting launch is cancelled. A bound one is stopped, set rc off, and its
  // agent process stopped (which later shows as SessionEnd or a confirmed
  // stop; a Claude process of the daemon's is interrupted and its input
  // closed, and its own hooks then go on as any agent's). A Codex one is
  // ended in two steps (`codexEnd`).
  pure def handleEnd(st: State, c: Cmd): State = {
    val bySession = c.launch == 0
    val l = if (bySession) sess(st, c.session).launch else c.launch
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    if (l == 0 or (L.state == Bound and not(inEpoch(sess(st, L.session), c)))) st
    else if (L.state == Starting) {
      val st1 = { ...st, launches: st.launches.set(l, { ...L, state: Cancelled }) }
      recordEffect(setInstr(st1, L.prompt, i => { ...i, state: Discarded }), c)
    } else if (L.state == Bound and codexOf(st, L.session) == l) {
      recordEffect(codexEnd(st, l), c)
    } else if (L.state == Bound) {
      val s = L.session
      val st1 = if (sess(st, s).status == Active) doRcOff(applyStop(st, s), s) else st
      recordEffect({ ...st1, launches: st1.launches.set(l, { ...st1.launches.get(l), state: Ended }) }, c)
    } else st
  }

  // Close (session.close): a disconnected session (rc off) whose launch, if any,
  // no longer runs, and with no stop of denrei's under way, is closed as its
  // SessionEnd closes it (localSessionEnd): a turn it still shows counts as
  // ended, and its approvals expire. Nothing is stopped. A close sent before the
  // session's epoch began (a retry from before it was opened again) is refused.
  pure def handleClose(st: State, c: Cmd): State = {
    val s = c.session
    val ss = sess(st, s)
    val L = getOr(st.launches, ss.launch, UNUSED_LAUNCH)
    if (ss.status == Active and not(ss.rc) and inEpoch(ss, c) and ss.turn != Stopping
        and not(ss.stopRequested) and not(ss.launch > 0 and Set(Starting, Bound).contains(L.state))) {
      val st1 = expireApprovals(markUnknown(discardQueue(st, s), s), s)
      recordEffect(setS(st1, s, { ...sess(st1, s),
        status: Closed, turn: Idle, stopWaiting: false }), c)
    } else st
  }

  // launch.start: fewer than maxLaunched launches counting. A Codex launch
  // starts, and holds its prompt until it binds (launchBind). A Claude launch
  // binds at once: the session of its conversation (a new one, or the one it
  // resumes: closed or rc off, with no other launch of it starting or bound,
  // else it is refused) is created or opened again as by rc on, rc on in a
  // new epoch; the launch's prompt is queued as its first
  // instruction, and the daemon's process starts.
  pure def handleLaunchStart(st: State, c: Cmd): State = {
    val count = countingLaunches(st)
    val free = LAUNCHES.filter(l => st.launches.get(l).state == Unused)
    val l = free.fold(100, (m, x) => if (x < m) x else m)
    val s = c.session
    if (count >= MAX_LAUNCHED or free.size() == 0 or (c.claude and not(resumable(st, l, s)))) st
    else {
      val L: Launch = {
        ...UNUSED_LAUNCH, state: Starting, device: c.device,
        requestOk: authorized(st, c.device), prompt: c.id, claude: c.claude,
      }
      val i: Instr = {
        session: "", epoch: 0, state: Held, device: c.device, devSeq: c.devSeq, devAt: c.devAt,
        reply: false, viaSealed: false, launch: l, gen: 0, acked: false, revokedBefore: false,
        openStops: Set(), process: 0,
      }
      val st1 = recordEffect({ ...st,
        launches: st.launches.set(l, L),
        instrs: st.instrs.put(c.id, i),
        launchStartCounts: st.launchStartCounts.union(Set(count)) }, c)
      if (not(c.claude)) st1
      else {
        val ss = sess(st1, s)
        val t = st1.now + 1
        val e = ss.epoch + 1
        val st2 = expireApprovals(markUnknown(st1, s), s)
        val st3 = setInstr({ ...st2, now: t, queuedCount: inc(st2.queuedCount, c.id) }, c.id,
                           i => { ...i, session: s, epoch: e, state: Queued })
        val st4 = setS(setL(st3, l, { ...L, state: Bound, session: s, everBound: true, boundEpoch: e, owned: true }), s,
          { ...created(ss), status: Active, rc: true, epoch: e, epochStart: t, synced: true,
            turn: Idle, stopWaiting: false, stopRequested: false, queue: List(c.id),
            launch: l, connectedBy: "launch" })
        startProcess(st4, s)
      }
    }
  }

  // launch.settings (02, Settings), for a bound launch whose session is
  // connected and synced. The same settings again change nothing.
  // - Claude: in place, at any time, a turn under way included. The launch
  //   shows them at once; the daemon's process is sent the change
  //   (ownedSettingsTaken, ownedSettingsRefused). Without a running process
  //   they are stored, and the next one starts with them.
  // - Codex: at any time, a turn under way included. The launch shows them at
  //   once, and the next turn the daemon starts names them (`deliver`): a turn
  //   under way goes on with what it started with.
  pure def handleSettings(st: State, c: Cmd): State = {
    val ss = sess(st, c.session)
    val l = launchOf(st, c.session)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    val live = l > 0 and L.state == Bound and ss.status == Active and ss.rc and ready(ss) and inEpoch(ss, c)
    val unchanged = c.settings == L.settings
    if (not(live) or unchanged) st
    else if (L.claude)
      recordEffect(setL(st, l, { ...L, settings: c.settings,
        changes: if (daemonRuns(st, c.session)) L.changes.append((c.settings, L.settings)) else L.changes }), c)
    else recordEffect(setL(st, l, { ...L, settings: c.settings }), c)
  }

  // session.release (02, Where a Claude Code conversation is): for a session
  // the daemon runs, connected and synced. Let go of already: `released`
  // (the command for the Mac is in the session); not looked at since a
  // restart, `releasing`, as below. Open at the Mac, or held by a leftover:
  // `mac` or `leftover`, with no command. Being let go of:
  // `releasing`; the session shows `released` once it is done. Held: what is queued
  // is dropped, and the process goes at once when no turn of it is under way
  // (a turn of a process being let go of, with the next one still to start,
  // is not its turn); during a turn, when the turn ends (`releaseAfterTurn`:
  // instructions are refused meanwhile), or at once with `interrupt`, which
  // stops the turn first. Either way it is `releasing` until the process has
  // exited; no notice says when it is done.
  pure def handleRelease(st: State, c: Cmd): State = {
    val s = c.session
    val ss = sess(st, s)
    val l = ownedOf(st, s)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    if (not(l > 0 and ss.status == Active and ss.rc and ready(ss) and inEpoch(ss, c))) st
    // (not looked at since a restart: `releasing`, until the watcher has
    // looked)
    else if (L.held == Released and L.unscanned)
      recordEffect({ ...st, events: st.events.union(Set("releaseUnscanned")) }, c)
    // (shown `released`: the records are read first; another process has it
    // open, `mac`; they can't be read, `releasing` until the watcher looks)
    else if (L.held == Released) {
      val st1 = readRecords(st, l)
      val L1 = st1.launches.get(l)
      if (L1.held == Released and not(L1.unscanned))
        recordEffect({ ...st1, freeTold: st1.freeTold.union(Set((s, toldFree(st1, s)))) }, c)
      else recordEffect(st1, c)
    }
    else if (L.held == Mac or L.held == Leftover) recordEffect(st, c)
    // (what is queued, while a leftover is dealt with, is dropped)
    else if (L.held == Releasing) recordEffect(discardQueue(st, s), c)
    else {
      val st1 = discardQueue(st, s)
      if (not(ownedBusy(st, s))) recordEffect(letGo(st1, s, Released, "release"), c)
      else if (not(c.interrupt)) recordEffect(setL(st1, l, { ...st1.launches.get(l), releaseAfterTurn: true }), c)
      // The turn is interrupted as a stop does (an approval open on devices
      // is denied), and the process let go of: its Stop, or its exit, ends
      // the turn.
      else recordEffect(letGo(applyStop(st1, s), s, Released, "interrupt"), c)
    }
  }

  // The daemon handles a command that came over a channel (`viaSealed` false)
  // or as a sealed message through the relay.
  pure def process(st: State, c: Cmd, viaSealed: bool, checkOk: bool): State =
    // A repeated command_id returns the stored result: no second effect.
    if (st.seen.keys().contains(c.id)) st
    // Only paired, non-revoked devices: other sealed messages are ignored.
    else if (not(authorized(st, c.device))) st
    else {
      val st1 = { ...st, seen: st.seen.put(c.id, st.now) }
      // rejected: stale (session.close isn't, as it stops nothing)
      if (st.now - c.sentAt > STALE and c.op != Close) st1
      else if (c.op == Prompt) handlePrompt(st1, c, viaSealed)
      else if (c.op == Stop) handleStop(st1, c, viaSealed)
      else if (c.op == Decide) handleDecide(st1, c, checkOk)
      else if (c.op == RcOff) handleRcOff(st1, c)
      else if (c.op == End) handleEnd(st1, c)
      else if (c.op == Close) handleClose(st1, c)
      else if (c.op == Settings) handleSettings(st1, c)
      else if (c.op == Release) handleRelease(st1, c)
      else handleLaunchStart(st1, c)
    }

  // ---------------------------------------------------------------------------
  // Devices and the network
  // ---------------------------------------------------------------------------

  // What a device puts in a command, from what it has seen. -1 leaves an
  // optional field out.
  type View = {
    session: str, launch: int, epoch: int, afterAt: int, gen: int,
    n: int, digest: int, allow: bool, claude: bool, settings: int, interrupt: bool,
  }

  // `advance`: how far the device's clock moved since its last command (0:
  // the same reading).
  action sendAt(d: str, op: Op, sealed: bool, v: View, advance: int): bool = {
    val c: Cmd = {
      id: st.nextCmd, device: d, devSeq: st.devSeq.get(d) + 1,
      devAt: st.devClock.get(d) + advance, op: op,
      session: v.session, launch: v.launch, sentAt: st.now, sealed: sealed,
      epoch: if (op == Prompt) v.epoch else -1,
      afterAt: if (op == Prompt) v.afterAt else -1,
      gen: if (op == Stop) v.gen else -1,
      n: v.n, digest: v.digest, allow: v.allow, claude: v.claude, settings: v.settings,
      interrupt: v.interrupt,
    }
    val base = { ...st, nextCmd: st.nextCmd + 1, devSeq: st.devSeq.set(d, c.devSeq),
                 devClock: st.devClock.set(d, c.devAt) }
    all {
      st.nextCmd <= MAX_CMDS,
      if (sealed) all {
        // Launch commands (launch.settings too), rc off, End and session.release are channel only, and a sealed
        // reply, stop or decision carries what binds it to what the user saw.
        Set(Prompt, Stop, Decide).contains(op),
        op == Prompt implies (c.epoch != -1 and c.afterAt != -1),
        op == Stop implies c.gen != -1,
        op == Decide implies c.digest != -1,
        st' = { ...base,
          sealedInFlight: st.sealedInFlight.union(Set(c)),
          outbox: if (PAIRED.contains(d)) st.outbox.set(d, st.outbox.get(d).append(c)) else st.outbox },
      } else all {
        // A channel needs a paired, non-revoked device key.
        authorized(st, d),
        val pending = st.outbox.get(d).select(x => not(st.onChannel.get(d).contains(x.id)))
        st' = { ...base,
          channel: st.channel.set(d, st.channel.get(d).concat(pending).append(c)),
          onChannel: st.onChannel.set(d, st.onChannel.get(d).union(pending.foldl(Set(), (acc, x) => acc.union(Set(x.id)))).union(Set(c.id))),
          outbox: st.outbox.set(d, st.outbox.get(d).append(c)) },
      },
    }
  }

  action send(d: str, op: Op, sealed: bool, v: View): bool = sendAt(d, op, sealed, v, 1)

  // A device creates a command. Over a channel, unconfirmed commands of its
  // outbox that this connection hasn't carried go first, in order. A sealed
  // message travels alone and may overtake or be overtaken by anything. What the
  // device saw may be out of date.
  // (To spend the runs on commands that can have an effect, a device names a
  // session with rc on when there is one, and a launch in progress.)
  action deviceSend(d: str, op: Op, sealed: bool): bool = {
    val on = SESSIONS.filter(x => sess(st, x).status == Active and sess(st, x).rc)
    val off = SESSIONS.exclude(on)
    val live = LAUNCHES.filter(x => Set(Starting, Bound).contains(st.launches.get(x).state))
    // session.close is for a session that is rc off, and a Claude launch.start
    // for one that isn't on (a new conversation, or one it resumes).
    nondet s = (if (op == LaunchStart and off.size() > 0) off
                else if (on.size() > 0 and op != Close and op != LaunchStart) on else SESSIONS).oneOf()
    nondet l = (if (live.size() > 0) live.union(Set(0)) else LAUNCHES.union(Set(0))).oneOf()
    val ss = sess(st, s)
    // Half the time the device is up to date; otherwise any of its fields may
    // be out of date, left out or wrong.
    nondet upToDate = Set(true, false).oneOf()
    nondet epoch = Set(-1, ss.epoch, ss.epoch - 1).oneOf()
    nondet afterAt = Set(-1, st.now, st.now - 1, ss.pcTurnAt - 1, st.now + 1).oneOf()
    nondet gen = Set(-1, ss.gen, ss.gen - 1).oneOf()
    nondet n = Set(ss.appr, ss.appr - 1).oneOf()
    nondet digest = Set(-1, digestOf(n), 0).oneOf()
    nondet allow = Set(true, false).oneOf()
    // The clock moves on, stays, or was set back.
    nondet advance = Set(-1, 0, 1).oneOf()
    // The agent of a launch.start, the settings of a launch.settings and the
    // `interrupt` of a session.release reuse choices made above (only
    // approval.decide reads `allow`): nondets of their own make the random
    // runs several times slower.
    val claude = allow
    val settings = advance + 1
    val interrupt = allow
    sendAt(d, op, sealed,
      if (upToDate) { session: s, launch: l, epoch: ss.epoch, afterAt: st.now, gen: ss.gen,
                      n: ss.appr, digest: digestOf(ss.appr), allow: allow, claude: claude, settings: settings,
                      interrupt: interrupt }
      else { session: s, launch: l, epoch: epoch, afterAt: afterAt,
             gen: gen, n: n, digest: digest, allow: allow, claude: claude, settings: settings,
             interrupt: interrupt },
      advance)
  }

  // The device (re)sends what its outbox holds that this connection hasn't carried.
  action flush(d: str): bool = {
    val pending = st.outbox.get(d).select(x => not(st.onChannel.get(d).contains(x.id)))
    all {
      authorized(st, d),
      pending.length() > 0,
      st' = { ...st,
        channel: st.channel.set(d, st.channel.get(d).concat(pending)),
        onChannel: st.onChannel.set(d, st.onChannel.get(d).union(pending.foldl(Set(), (acc, x) => acc.union(Set(x.id))))) },
    }
  }

  // The connection drops: what was in flight is lost, the outbox stays.
  action reconnect(d: str): bool = all {
    st.channel.get(d).length() > 0 or st.onChannel.get(d).size() > 0,
    st' = { ...st, channel: st.channel.set(d, List()), onChannel: st.onChannel.set(d, Set()) },
  }

  // Results reach the device: confirmed commands leave the outbox.
  // (Over a channel: a revoked device gets no more results.)
  action confirm(d: str): bool = {
    val left = st.outbox.get(d).select(x => not(st.seen.keys().contains(x.id)))
    all {
      authorized(st, d),
      left.length() < st.outbox.get(d).length(),
      st' = { ...st, outbox: st.outbox.set(d, left) },
    }
  }

  // The daemon takes the next command of a channel, in order.
  action receiveChannelWith(d: str, checkOk: bool): bool = all {
    st.channel.get(d).length() > 0,
    val c = st.channel.get(d).head()
    val st1 = { ...st, channel: st.channel.set(d, st.channel.get(d).tail()) }
    st' = process(st1, c, false, checkOk),
  }

  action receiveChannel(d: str): bool = receiveChannelWith(d, true)

  // A sealed message arrives, in any order.
  action receiveSealedWith(id: int, checkOk: bool): bool = {
    val cs = st.sealedInFlight.filter(c => c.id == id)
    all {
      cs.size() > 0,
      st' = cs.fold(st, (acc, c) => process({ ...acc, sealedInFlight: acc.sealedInFlight.exclude(Set(c)) }, c, true, checkOk)),
    }
  }

  action receiveSealedId(id: int): bool = receiveSealedWith(id, true)

  action receiveSealed(checkOk: bool): bool = all {
    st.sealedInFlight.size() > 0,
    {
      nondet c = st.sealedInFlight.oneOf()
      receiveSealedWith(c.id, checkOk)
    },
  }

  // A stored command result is dropped RESULT_TTL after it was made; its
  // command is stale by then.
  action forgetResult: bool = {
    val old = st.seen.keys().filter(id => st.now - st.seen.get(id) > RESULT_TTL)
    all {
      old.size() > 0,
      st' = { ...st, seen: st.seen.keys().exclude(old).mapBy(id => st.seen.get(id)) },
    }
  }

  // revoke, in one transaction: the device's channels close and its sealed
  // messages are ignored from now on. Its instructions still queued in any
  // session are discarded, and its starting launches cancelled (what they
  // started is stopped). Sessions it launched that are bound stay as they
  // are, and what it had delivered or decided stands. (Its sealed results kept for its next channel are deleted
  // too; the model doesn't deliver results to devices.)
  pure def revokeState(st: State, d: str): State = {
    val mine = st.instrs.keys().filter(id => st.instrs.get(id).device == d and st.instrs.get(id).state == Queued)
    val st1 = { ...st,
      instrs: st.instrs.keys().mapBy(id => if (mine.contains(id)) { ...st.instrs.get(id), state: Discarded } else st.instrs.get(id)),
      sessions: SESSIONS.mapBy(s => { ...sess(st, s), queue: sess(st, s).queue.select(id => not(mine.contains(id))) }) }
    val st2 = LAUNCHES.fold(st1, (acc, l) => {
      val L = acc.launches.get(l)
      if (L.state == Starting and L.device == d)
        setInstr({ ...acc, launches: acc.launches.set(l, { ...L, state: Cancelled }) },
                 L.prompt, i => { ...i, state: Discarded })
      else acc
    })
    { ...st2, revoked: st.revoked.union(Set(d)),
      closeWhenIdle: SESSIONS.mapBy(s => if (st.closeWhenIdle.get(s) == d) "" else st.closeWhenIdle.get(s)),
      channel: st.channel.set(d, List()), onChannel: st.onChannel.set(d, Set()) }
  }

  // The windows that began first end (all that began together): those stops'
  // times are no longer compared.
  action stopWindowEnds: bool = {
    val first = st.windows.fold(MAX_TIME + 1, (m, w) => if (w._2 < m) w._2 else m)
    val ending = st.windows.filter(w => w._2 == first).map(w => w._1)
    all {
      st.windows.size() > 0,
      st' = { ...st,
        windows: st.windows.filter(w => w._2 != first),
        stopWindows: SESSIONS.mapBy(s => st.stopWindows.get(s).filter(w => not(ending.contains(w._3)))) },
    }
  }

  action revoke(d: str): bool = all {
    REVOCABLE.contains(d),
    authorized(st, d),
    st' = revokeState(st, d),
  }

  action tick: bool = all {
    st.now < MAX_TIME,
    st' = { ...st, now: st.now + 1 },
  }

  // ---------------------------------------------------------------------------
  // The PC and the agent's hooks
  // ---------------------------------------------------------------------------

  // A session the daemon runs (a launched Claude session) has no PC: what its
  // process reports stands for the hooks of a turn (`agentHook`), and only
  // while a process of the daemon's runs (one being let go of can still
  // report the end of its turn). Its approvals are always open on devices,
  // and the hooks of a process at the Mac with the conversation open are
  // ignored.

  // rcOn: first or again (also while rc is on). A new epoch; the `on` comes
  // from the session's own hook, so the agent is known to be idle at the `on` and the session is
  // synced in the same transaction (03's transition table; its "unsynced ...
  // after rc on from off" lasts no longer than that). Its one-line turn runs.
  // Approvals left from before expire, and an instruction whose delivery is
  // unknown is reported.
  action rcOn(s: str): bool = {
    val ss = sess(st, s)
    val t = st.now + 1
    // rc on again while on: the previous epoch's queue is discarded.
    val st0 = if (ss.status == Active and ss.rc) discardQueue(st, s) else st
    val st1 = expireApprovals(markUnknown({ ...st0, now: t }, s), s)
    all {
      st.now < MAX_TIME,
      PC_SESSIONS.contains(s) or ss.incarnation > 0,
      not(isOwned(st, s)),
      st' = setS(st1, s, { ...created(ss),
        status: Active, rc: true, epoch: ss.epoch + 1, epochStart: t, synced: true,
        turn: Running, gen: ss.gen + 1, stopWaiting: false,
        stopRequested: false, queue: List(), pcTurnAt: t, connectedBy: "pc" }),
    }
  }

  // rcOff at the PC (also: a hook showing an unsafe mode turns rc off; in a
  // session the daemon runs, its process going on as another conversation,
  // `/clear`, or showing an unsafe mode).
  action rcOffPc(s: str): bool = all {
    sess(st, s).status == Active,
    sess(st, s).rc,
    not(isOwned(st, s)) or daemonRuns(st, s),
    st' = doRcOff(st, s),
  }

  // localTurnStart(device=false): UserPromptSubmit with a new prompt_id /
  // turn_id (or a Codex hook naming a newer turn). An approval handed back to
  // the terminal is closed as decided at the PC (denied there); one still open
  // on devices expires. A stop is confirmed by the next PC input. A waiting
  // Stop hook is released. Queued instructions are kept, except replies
  // (after_seq) to what came before.
  action localTurnStart(s: str): bool = {
    val ss = sess(st, s)
    val t = st.now + 1
    val st1 = closeAtPc(markUnknown({ ...st, now: t }, s), s)
    val keep = ss.queue.select(id => not(st.instrs.get(id).reply))
    val drop = ss.queue.select(id => st.instrs.get(id).reply)
    val st2 = { ...st1, instrs: drop.foldl(st1.instrs, (m, id) => m.set(id, { ...m.get(id), state: Discarded })) }
    all {
      st.now < MAX_TIME,
      ss.status == Active,
      not(isOwned(st, s)),
      st' = setS(st2, s, { ...ss,
        synced: true, turn: Running, gen: ss.gen + 1, stopWaiting: false,
        stopRequested: false, queue: keep, pcTurnAt: t }),
    }
  }

  // PreToolUse. While unsynced it re-syncs the session as running (its turn
  // generation unchanged when Codex's turn_id shows the same turn), unless a
  // stop is in flight: tools stay denied until it is confirmed. A stop that
  // waited for the PC's allow takes effect here.
  action preToolUse(s: str, sameTurn: bool): bool = {
    val ss = sess(st, s)
    all {
      ss.status == Active,
      agentHook(st, s),
      ss.turn == Running or ss.turn == Stopping or not(ss.synced),
      if (not(ss.synced) and ss.turn != Stopping)
        st' = setS(st, s, { ...ss, synced: true, turn: Running, gen: if (sameTurn) ss.gen else ss.gen + 1 })
      else if (ss.turn == Running and ss.stopRequested)
        st' = setS(ackTurn(st, s), s, { ...ss, turn: Stopping, stopRequested: false })
      else
        st' = ackTurn(st, s),
    }
  }

  // PostToolUse of a call a device allowed: the tool ran.
  action postToolUse(s: str): bool = {
    val ss = sess(st, s)
    val a = st.approvals.get(ss.appr)
    all {
      ss.status == Active, ss.appr > 0, ss.turn == Running or ss.turn == Stopping,
      agentHook(st, s),
      a.gen == ss.gen, a.answer == "allow", not(a.ran),
      st' = ackTurn({ ...st, approvals: st.approvals.set(ss.appr, { ...a, ran: true }) }, s),
    }
  }

  // PermissionRequest: approval #n while rc is on and the session is synced.
  // It is open on devices unless it can only be answered at the PC (input too
  // large to show). Otherwise the terminal asks and nothing is recorded; in a
  // session the daemon runs, which has no terminal, it is denied at once and
  // nothing is recorded either (so `open` is true there).
  action permissionRequest(s: str, open: bool): bool = {
    val ss = sess(st, s)
    val n = st.nextAppr
    val a: Approval = {
      session: s, gen: ss.gen, state: Pending, deviceOpen: open, digest: digestOf(n),
      by: "", byAuthorized: false, answer: "", decisions: 0, ran: false,
    }
    all {
      ss.status == Active, ss.rc, ss.synced, ss.turn == Running,
      not(ss.stopRequested),
      agentHook(st, s), open or not(isOwned(st, s)),
      st' = setS({ ...ackTurn(st, s), approvals: st.approvals.put(n, a), nextAppr: n + 1 }, s,
                 { ...ss, turn: AwaitingApproval, appr: n }),
    }
  }

  // approvalDeviceClose: timeout or a lost hook connection. The approval is
  // handed back to the PC, and device_open never becomes 1 again. In a
  // session the daemon runs it is denied.
  action approvalDeviceClose(s: str): bool = all {
    openOnDevices(st, s),
    st' = if (isOwned(st, s)) denyPending(st, s) else closeOnDevices(st, s),
  }

  // terminalAllow: seen as the linked PostToolUse (the tool ran). A requested
  // stop takes effect at the next PreToolUse.
  action terminalAllow(s: str): bool = {
    val ss = sess(st, s)
    val a = st.approvals.get(ss.appr)
    all {
      ss.status == Active, ss.turn == AwaitingApproval,
      pendingAppr(st, s), not(a.deviceOpen), not(isOwned(st, s)),
      st' = setS({ ...st, approvals: st.approvals.set(ss.appr,
                     { ...a, state: Allowed, by: "pc", byAuthorized: true, answer: "allow",
                       decisions: a.decisions + 1, ran: true }) },
                 s, { ...ss, turn: Running }),
    }
  }

  // finishTurn: the Stop hook, which then waits for a device while rc is on;
  // or Codex's Interrupt (`interrupt`), which also closes an open approval and
  // leaves no Stop hook waiting. In a session the daemon runs, its process's
  // `result`, after which it waits for the next instruction, unless the
  // daemon lets go of it now (`turnOver`); one being let go of waits for
  // nothing.
  action finishTurn(s: str, interrupt: bool): bool = {
    val ss = sess(st, s)
    val st1 = expireApprovals(if (interrupt) st else ackTurn(st, s), s)
    all {
      ss.status == Active,
      agentHook(st, s), not(interrupt and isOwned(st, s)),
      ss.turn == Running or (interrupt and ss.turn == AwaitingApproval),
      st' = turnOver(setS(st1, s, { ...ss,
        synced: true, turn: Idle, gen: if (ss.synced) ss.gen else ss.gen + 1,
        stopWaiting: stopWaits(st, s) and not(interrupt), stopRequested: false }), s),
    }
  }

  // resync to idle: a Stop hook is the first hook after an unsynced period.
  action resyncIdle(s: str, sameTurn: bool): bool = {
    val ss = sess(st, s)
    all {
      ss.status == Active, not(ss.synced), ss.turn != Stopping, not(isOwned(st, s)),
      st' = setS(st, s, { ...ss, synced: true, turn: Idle,
                          gen: if (sameTurn) ss.gen else ss.gen + 1, stopWaiting: stopWaits(st, s) }),
    }
  }

  // stopConfirmed: Stop (or Interrupt) while Stopping. Re-syncing an unsynced
  // session, it keeps the turn generation when Codex's turn_id shows the same
  // turn (`sameTurn`).
  action stopConfirmed(s: str, interrupt: bool, sameTurn: bool): bool = {
    val ss = sess(st, s)
    all {
      ss.status == Active, ss.turn == Stopping,
      agentHook(st, s), not(interrupt and isOwned(st, s)),
      st' = turnOver(setS(if (interrupt) st else ackTurn(st, s), s, { ...ss,
        synced: true, turn: Idle, gen: if (ss.synced or sameTurn) ss.gen else ss.gen + 1,
        stopWaiting: stopWaits(st, s) and not(interrupt), stopRequested: false }), s),
    }
  }

  // A Codex hook naming a turn newer than the current one (after a restart
  // too): the current turn ends first, and a stop asked for it with it. The
  // hook shows the new turn running (`running`: UserPromptSubmit, PreToolUse,
  // PostToolUse) or ended (Stop).
  action codexNewerTurn(s: str, running: bool): bool = {
    val ss = sess(st, s)
    val st1 = expireApprovals(markUnknown(st, s), s)
    all {
      ss.status == Active,
      not(isOwned(st, s)),
      st' = setS(st1, s, { ...ss,
        synced: true, turn: if (running) Running else Idle, gen: ss.gen + 1,
        stopWaiting: stopWaits(st, s) and not(running), stopRequested: false }),
    }
  }

  // localTurnStart(device=true): the head of the queue is handed to the
  // waiting Stop hook and a device turn starts. Only while rc is on. The
  // handoff is one step: a revocation comes before it (the instruction is
  // discarded, 03: "one being handed to a Stop hook isn't delivered") or after
  // it (what was delivered stands). In a session the daemon runs, it is
  // written to its process, which waits between turns as a Stop hook does:
  // only while the daemon holds it and its process runs, and not once it is
  // to let go of it. There the driver offers it and then claims it
  // (`ownedOffer`, `ownedClaim`); `deliver` is the two at once.
  pure def delivered(st: State, s: str): State = {
    val ss = sess(st, s)
    val l = ownedOf(st, s)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    val id = ss.queue.head()
    // A Codex launch's turn names its settings: the thread takes them.
    val c = launchOf(st, s)
    val C = getOr(st.launches, c, UNUSED_LAUNCH)
    val st0 = if (c > 0 and C.state == Bound and not(C.claude)) setL(st, c, { ...C, taken: C.settings }) else st
    val st1 = setInstr(st0, id, i => { ...i, state: Delivered, gen: ss.gen + 1, acked: false,
                                      revokedBefore: st.revoked.contains(i.device),
                                      process: if (l > 0) L.runs else 0 })
    val ev = (if (l > 0 and L.macOpen) Set("deliveredAtMac") else Set())
      .union(if (l > 0 and st.missed.get(s)) Set("deliveredMissing") else Set())
    setS({ ...st1, deliverCount: inc(st1.deliverCount, id), events: st1.events.union(ev) }, s, { ...ss,
      turn: Running, gen: ss.gen + 1, stopWaiting: false, queue: ss.queue.tail(), offered: 0, offerRun: 0 })
  }

  // The daemon would hand session s's first queued instruction to its waiter.
  pure def canOffer(st: State, s: str): bool = {
    val ss = sess(st, s)
    val l = ownedOf(st, s)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    and {
      ss.status == Active, ss.rc, ready(ss), ss.turn == Idle, ss.stopWaiting,
      ss.queue.length() > 0,
      l > 0 implies (daemonRuns(st, s) and not(L.macOpen) and not(L.releaseAfterTurn) and not(claimDue(st, s))),
    }
  }

  // Right before an instruction is written to the daemon's process, the
  // daemon reads the session records and the transcript: the process may take
  // it only if nothing at the Mac has the conversation (as far as the records
  // can be read), and nothing was said there that the process doesn't know.
  pure def heldAtWrite(st: State, s: str): bool =
    isOwned(st, s) and openElsewhere(st, s) and not(st.unreadable.get(s))
  pure def takesWrite(st: State, s: str): bool =
    not(isOwned(st, s)) or (not(heldAtWrite(st, s)) and not(st.missed.get(s)))

  action deliver(s: str): bool = all {
    canOffer(st, s),
    takesWrite(st, s),
    st' = delivered(st, s),
  }

  // The driver of session s's process is woken and offered the first queued
  // instruction: the waiter is marked as delivering it (the process counts
  // as busy), and it stays queued until it is claimed.
  action ownedOffer(s: str): bool = all {
    isOwned(st, s),
    canOffer(st, s),
    st' = setS(st, s, { ...sess(st, s), offered: sess(st, s).queue.head(), offerRun: st.live.get(s) }),
  }

  // The driver claims the instruction it was offered. The offer still
  // standing, it is delivered: off the queue, and written to the process.
  // Withdrawn meanwhile (a stop, or anything else that dropped what was
  // queued), the claim fails, the waiter is dropped if it is still the
  // current process's, and the driver is to wait again (`ownedRewait`). So
  // it does with the conversation opened at the Mac since the offer
  // (`macOpen`): the instruction stays queued, for when it is closed there,
  // and the process goes as at the end of a turn. Before the claim the driver
  // looks at the Mac (`takesWrite`): something there has the conversation, the
  // process goes and the instruction waits for that (devices are told so);
  // something was said there that the process doesn't know, the process goes
  // and the next one, which knows it, takes the instruction.
  action ownedClaim(s: str): bool = {
    val ss = sess(st, s)
    val atMac = getOr(st.launches, ownedOf(st, s), UNUSED_LAUNCH).macOpen
    val st0 = setS(st, s, { ...ss, offered: 0, offerRun: 0 })
    all {
      ss.offered > 0,
      if (offerOpen(st, s) and daemonRuns(st, s) and heldAtWrite(st, s))
        st' = letGo({ ...st0, seenOpen: st.seenOpen.set(s, true), looked: st.looked.set(s, true) }, s, Mac, "macAtWrite")
      else if (offerOpen(st, s) and daemonRuns(st, s) and st.missed.get(s))
        // (opened there since the offer, and closed again unseen: it goes to the
        // Mac until the watcher looks, `macCloses`)
        st' = if (atMac) letGo(st0, s, Mac, "missed") else startProcess(letGo(st0, s, Released, "missed"), s)
      else if (offerOpen(st, s) and daemonRuns(st, s) and not(atMac)) st' = delivered(st, s)
      else {
        val current = ss.offerRun == st.live.get(s) and daemonRuns(st, s)
        val ev = if (atMac and offerOpen(st, s)) Set("claimFailed", "claimAtMac") else Set("claimFailed")
        st' = setS({ ...st, events: st.events.union(ev) }, s, { ...ss,
          offered: 0, offerRun: 0, rewaitRun: ss.offerRun,
          stopWaiting: if (current) false else ss.stopWaiting })
      },
    }
  }

  // The driver whose claim failed waits again: only for the current process,
  // idle, with no waiter; it gets a waiter (and what is queued is offered to
  // it next). One kept for a turn that is to end (opened at the Mac, or
  // released during a turn) has no turn coming: it goes now, as at the end of
  // a turn (`turnOver`).
  action ownedRewait(s: str): bool = {
    val ss = sess(st, s)
    val l = ownedOf(st, s)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    val st0 = setS({ ...st, events: st.events.union(Set("rewaited")) }, s, { ...ss, rewaitRun: 0 })
    all {
      ss.rewaitRun > 0,
      st' =
        if (not(rewaitDue(st, s) and daemonRuns(st, s) and ss.turn == Idle and not(ss.stopWaiting))) st0
        else {
          // (closed at the Mac again since: it waits)
          val st1 = turnOver(st0, s)
          if (daemonRuns(st1, s)) setS(st1, s, { ...sess(st1, s), stopWaiting: true }) else st1
        },
    }
  }

  // The Stop hook's wait ends without an instruction (stopWait, Esc, Interrupt).
  // (The daemon's own process waits with no time limit.)
  action stopWaitEnds(s: str): bool = all {
    sess(st, s).stopWaiting,
    not(isOwned(st, s)),
    st' = setS(st, s, { ...sess(st, s), stopWaiting: false }),
  }

  // localSessionEnd: SessionEnd closes the session and sets rc off. The turn
  // counts as ended and pending approvals expire. A launch still bound to the session
  // ends with it (its process ended), so it no longer keeps the conversation
  // from a resume; a prompt it still held is dropped, as at purge. A
  // SessionEnd of a session already closed (idleClose) only ends its bound
  // launch. A session the daemon runs has no SessionEnd: one from a process
  // at the Mac is ignored, and its own process's plugin hooks return at once.
  action localSessionEnd(s: str): bool = {
    val ss = sess(st, s)
    val L = getOr(st.launches, ss.launch, UNUSED_LAUNCH)
    val st0 = if (ss.launch > 0 and L.state == Bound)
      setInstr({ ...st, launches: st.launches.set(ss.launch, { ...L, state: Ended, ending: false }) }, L.prompt,
               i => if (i.state == Held) { ...i, state: Discarded } else i)
      else st
    val st1 = expireApprovals(markUnknown(discardQueue(st0, s), s), s)
    all {
      not(isOwned(st, s)),
      any {
        all {
          ss.status == Active,
          st' = setS(st1, s, { ...sess(st1, s),
            status: Closed, rc: false, turn: Idle, stopWaiting: false,
            stopRequested: false }),
        },
        all {
          ss.status == Closed,
          ss.launch > 0 and L.state == Bound,
          st' = st0,
        },
      },
    }
  }

  // idleClose: rc off and idle for offSessionCloseAfter, nothing in flight.
  action idleClose(s: str): bool = {
    val ss = sess(st, s)
    all {
      ss.status == Active, not(ss.rc), ss.turn == Idle, ss.queue.length() == 0,
      not(pendingAppr(st, s)), not(ss.stopRequested),
      st' = setS(st, s, { ...ss, status: Closed, stopWaiting: false }),
    }
  }

  // Purge (outside the lifecycle proper): the closed session is deleted, with
  // the stops recorded for it. Its counters are kept, so a session made again with the id starts above them.
  // A bound launch ends with its session.
  action purge(s: str): bool = {
    val ss = sess(st, s)
    val L = getOr(st.launches, ss.launch, UNUSED_LAUNCH)
    val st1 = if (ss.launch > 0 and L.state == Bound)
      setInstr({ ...st, launches: st.launches.set(ss.launch, { ...L, state: Ended, ending: false }) }, L.prompt,
               i => if (i.state == Held) { ...i, state: Discarded } else i)
      else st
    all {
      ss.status == Closed,
      st' = setS({ ...st1, stopWindows: st1.stopWindows.set(s, Set()),
                   stopRecords: st1.stopRecords.set(s, DEVICES.mapBy(d => (-1, 0))),
                   stopsApplied: st1.stopsApplied.set(s, Set()) }, s,
                 { ...NO_SESSION, incarnation: ss.incarnation, epoch: ss.epoch, gen: ss.gen }),
    }
  }

  // ---------------------------------------------------------------------------
  // Launches
  // ---------------------------------------------------------------------------

  // launchBind (Codex): Codex has started the thread of a starting launch on
  // the resident app-server (a new one), or the daemon binds a launch that
  // resumes a thread (at once in the daemon; a step of its own here), for a
  // session the daemon doesn't know yet, or (a launch that resumes a
  // conversation) for that conversation's session, closed or rc off with no
  // other launch of it starting or bound. The session is created, or opened
  // again as by rc on (instructions of unknown delivery reported, approvals
  // expired), rc on in a new epoch, idle. The launch's prompt is queued as
  // the first instruction, and the daemon's client of the thread waits for
  // instructions as a Stop hook does, with no time limit: each starts a turn
  // (`deliver`), one at a time, and what the app-server reports of a turn
  // stands for its hooks. The model lets any launch resume. A Claude launch
  // binds at launch.start (handleLaunchStart).
  action launchBind(l: int, s: str): bool = {
    val L = st.launches.get(l)
    val ss = sess(st, s)
    val t = st.now + 1
    val e = ss.epoch + 1
    val st0 = expireApprovals(markUnknown(st, s), s)
    val st1 = setInstr({ ...st0, now: t, queuedCount: inc(st0.queuedCount, L.prompt) }, L.prompt,
                       i => { ...i, session: s, epoch: e, state: Queued })
    all {
      st.now < MAX_TIME,
      L.state == Starting,
      not(L.claude),
      resumable(st, l, s),
      st' = setS({ ...st1,
          launches: st1.launches.set(l, { ...L, state: Bound, session: s, everBound: true, boundEpoch: e,
                                          fresh: ss.status == NoSession, bindGen: ss.gen }) }, s,
        { ...created(ss), status: Active, rc: true, epoch: e, epochStart: t, synced: true,
          turn: Idle, stopWaiting: true,
          stopRequested: false, queue: List(L.prompt),
          launch: l, connectedBy: "launch" }),
    }
  }

  // launchFail (Codex): the thread didn't start (Codex can't be reached, is
  // too old, or refused it), or an unsafe mode at binding. The prompt is
  // dropped.
  action launchFail(l: int): bool = {
    val L = st.launches.get(l)
    all {
      L.state == Starting,
      st' = setInstr({ ...st, launches: st.launches.set(l, { ...L, state: Failed }) },
                     L.prompt, i => { ...i, state: Discarded }),
    }
  }

  // ---------------------------------------------------------------------------
  // Claude Code: the daemon's process (02-agent-adapters, Where a Claude Code
  // conversation is)
  // ---------------------------------------------------------------------------

  // The daemon lets go of its process idle for `release_after`: no turn,
  // nothing queued or being delivered, no approval open (an open approval
  // keeps it, however long it waits).
  action ownedIdle(s: str): bool = {
    val ss = sess(st, s)
    all {
      daemonRuns(st, s),
      ss.turn == Idle, ss.queue.length() == 0, not(ss.stopRequested), not(pendingAppr(st, s)),
      st' = letGo(st, s, Released, "idle"),
    }
  }

  // A terminal at the Mac opens the conversation of session s, or closes it
  // (the user's doing, at any time; the model takes it while the session's
  // launch is the daemon's, bound or since ended, the only time it is read).
  action macTerminal(s: str): bool = all {
    placeOf(st, s) > 0,
    // (closed, it may have said something the daemon's process missed)
    st' = { ...st, terminal: st.terminal.set(s, not(st.terminal.get(s))),
                   terminalWorks: st.terminalWorks.set(s, false),
                   closeWhenIdle: st.closeWhenIdle.set(s, ""),
                   missed: st.missed.set(s, st.missed.get(s) or (st.terminal.get(s) and st.live.get(s) > 0)) },
  }

  // The terminal starts to work, or is done.
  action terminalTurn(s: str): bool = all {
    st.terminal.get(s),
    st' = { ...st, terminalWorks: st.terminalWorks.set(s, not(st.terminalWorks.get(s))) },
  }

  // A device goes on with a conversation a terminal at the Mac has open
  // (`session.take_over`): the daemon closes that terminal, one it can't be
  // wrong about, and what waited is taken up as when its user closes it.
  // While it works, only when the device asks to stop what runs there
  // (`interrupt`), or once it is idle (`closeWhenIdle`). The daemon reads what
  // the terminal does right before it signals it. (In the model the terminal is
  // gone at once. One the daemon can't tell for sure, a suspended one, one
  // that doesn't go and one that is started again are left out: nothing changes
  // for them but what the watcher sees.)
  pure def terminalCloses(st: State, s: str, interrupt: bool): State = {
    val l = ownedOf(st, s)
    val st1 = { ...setL(st, l, { ...st.launches.get(l), held: Released }),
                terminal: st.terminal.set(s, false), terminalWorks: st.terminalWorks.set(s, false),
                closeWhenIdle: st.closeWhenIdle.set(s, ""),
                seenOpen: st.seenOpen.set(s, false), looked: st.looked.set(s, true),
                closed: st.closed.union(Set((st.terminalWorks.get(s), interrupt))),
                events: st.events.union(Set("tookOver")) }
    takeUpQueued(st1, s)
  }
  pure def closable(st: State, s: str): bool = and {
    ownedOf(st, s) > 0,
    getOr(st.launches, ownedOf(st, s), UNUSED_LAUNCH).held == Mac,
    st.terminal.get(s), st.handTerm.get(s) != 3, not(leftoverStuck(st, s)), not(st.unreadable.get(s)),
  }
  action takeOverBy(d: str, s: str, interrupt: bool, whenIdle: bool): bool = all {
    closable(st, s), sess(st, s).rc, authorized(st, d),
    if (not(st.terminalWorks.get(s)) or interrupt) st' = terminalCloses(st, s, interrupt)
    else all { whenIdle, st' = { ...st, closeWhenIdle: st.closeWhenIdle.set(s, d) } },
  }
  action takeOver(s: str, interrupt: bool, whenIdle: bool): bool = {
    nondet d = PAIRED.oneOf()
    takeOverBy(d, s, interrupt, whenIdle)
  }
  action takesOverWhenIdle(s: str): bool = all {
    st.closeWhenIdle.get(s) != "", closable(st, s), not(st.terminalWorks.get(s)),
    st' = terminalCloses(st, s, false),
  }

  // The Claude desktop app, which had the conversation idle, answers in it
  // between two looks of the watcher: the daemon's process doesn't know of it.
  // During a turn of the daemon's, the conversation splits, and devices are
  // told once the turn is over (02, Both at once).
  action macAnswers(s: str): bool = all {
    placeOf(st, s) > 0, st.live.get(s) > 0, not(st.missed.get(s)),
    st' = { ...st, missed: st.missed.set(s, true),
                   events: st.events.union(if (sess(st, s).turn != Idle) Set("split") else Set()) },
  }

  // The Mac hands session s's conversation to a terminal there (`denrei
  // resume`: `resume.release`), as a device's session.release lets go of it
  // (`handleRelease`), but during a turn it changes nothing. Let go of, or
  // being let go of, it is kept for the terminal (`reserved`): while the
  // process that asked for it lives (`holder`: known by its pid and start
  // time), else for a time. Meanwhile no process of the daemon's starts for
  // it: instructions wait in its queue. One hand-off at a time.
  action handOff(s: str, holder: bool): bool = {
    val ss = sess(st, s)
    val l = ownedOf(st, s)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    val st1 =
      if (L.held == Released and not(L.unscanned)) readRecords(st, l)
      else if (L.held == Releasing) discardQueue(st, s)
      else if (L.held == Daemon) letGo(discardQueue(st, s), s, Released, "handoff")
      else st
    val kept = st1.launches.get(l).held == Released or st1.launches.get(l).held == Releasing
    val kind = if (holder) 1 else 2
    all {
      l > 0, L.state == Bound, ss.status == Active, ss.rc, ready(ss),
      st.reserved.get(s) == 0, st.handTerm.get(s) == 0,
      not(L.held == Daemon and ownedBusy(st, s)),
      st' = if (not(kept)) st1
            else { ...st1, reserved: st1.reserved.set(s, kind), handTerm: st1.handTerm.set(s, 1),
                   handKind: st1.handKind.set(s, kind), handAt: st1.handAt.set(s, st.restarts),
                   events: st1.events.union(Set("handedOff")) },
    }
  }

  // The terminal's `denrei resume`, told the conversation is free (no
  // process of the daemon's has it, and nothing else had it open when the
  // records were read) while it is kept for it, runs the agent in its place
  // (exec: the same process). The agent writes its session record a while
  // later; until then the daemon can't see it.
  action handedStarts(s: str): bool = all {
    st.handTerm.get(s) == 1, st.reserved.get(s) > 0, toldFree(st, s),
    st' = { ...st, handTerm: st.handTerm.set(s, 2) },
  }
  action handedRegisters(s: str): bool = all {
    st.handTerm.get(s) == 2,
    st' = { ...st, handTerm: st.handTerm.set(s, 3), events: st.events.union(Set("handedRegistered")) },
  }
  // That process exits (`denrei resume` gave up, or the agent ended), at any
  // time.
  action handedExits(s: str): bool = all {
    st.handTerm.get(s) > 0,
    st' = { ...st, handTerm: st.handTerm.set(s, 0) },
  }

  // The watcher sees the record of the hand-off's own agent (the process it
  // is kept for, or one it runs: the configured command may be a wrapper
  // that stays): the conversation is the Mac's as any terminal's, and the
  // hand-off is over. What waited waits until it is closed there.
  action handoffTaken(s: str): bool = {
    val l = ownedOf(st, s)
    all {
      l > 0, st.reserved.get(s) == 1, st.handTerm.get(s) == 3,
      st.launches.get(l).held == Mac,
      st' = { ...st, reserved: st.reserved.set(s, 0), events: st.events.union(Set("handoffTaken")) },
    }
  }

  // The hand-off ends: the watcher found the process it was kept for gone,
  // or its time is up (the model takes it that an agent writes its session
  // record within that time). What waited for it is taken up as an
  // instruction sent now would be: let go of, or being let go of, it starts
  // the daemon's process (`takeUpQueued`).
  action handoffEnds(s: str): bool = {
    val r = st.reserved.get(s)
    val l = ownedOf(st, s)
    val held = getOr(st.launches, l, UNUSED_LAUNCH).held
    val st1 = { ...st, reserved: st.reserved.set(s, 0) }
    val st2 = if (l > 0 and (held == Released or held == Releasing)) takeUpQueued(st1, s) else st1
    all {
      (r == 1 and st.handTerm.get(s) == 0) or (r == 2 and st.handTerm.get(s) != 2),
      st' = if (st2.lastRun != st1.lastRun) { ...st2, events: st2.events.union(Set("handoffTakenUp")) } else st2,
    }
  }

  // The session records for the conversation become unreadable, or readable
  // again.
  action recordsReadable(s: str): bool = all {
    placeOf(st, s) > 0,
    st' = { ...st, unreadable: st.unreadable.set(s, not(st.unreadable.get(s))) },
  }

  // The daemon sees the conversation opened at the Mac (a Claude Code process
  // of the same id that isn't its own). The watcher follows the session's
  // launch while it is bound, or ended and still the session's current one. Its idle process is let go of at
  // once. During a turn the turn goes on, devices get `session.at_mac`, and
  // the process goes when the turn ends (`turnOver`). Being let go of, it
  // goes to the Mac once the process has exited; let go of already, the
  // session shows `mac`. Instructions wait meanwhile (`handlePrompt`).
  action macOpens(s: str): bool = {
    val l = placeOf(st, s)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    val seen = { ...st, seenOpen: st.seenOpen.set(s, true), looked: st.looked.set(s, true) }
    all {
      l > 0, openElsewhere(st, s), watched(st, l), not(L.unscanned), not(st.unreadable.get(s)),
      if (L.held == Daemon and ownedBusy(st, s)) all {
        not(L.macOpen),
        st' = { ...setL(seen, l, { ...L, macOpen: true }), notices: st.notices.union(Set((s, "session.at_mac"))) },
      } else if (L.held == Daemon) all {
        not(L.macOpen),
        st' = letGo(seen, s, Mac, "mac"),
      } else if (L.held == Releasing) all {
        L.releasingTo == Released,
        st' = setL(seen, l, { ...L, releasingTo: Mac }),
      } else all {
        // (a hand-off kept for a time is over: the terminal is seen; one kept
        // for a process stays while it lives)
        L.held == Released,
        st' = { ...setL(seen, l, { ...L, held: Mac }),
                reserved: if (st.reserved.get(s) == 2) st.reserved.set(s, 0) else st.reserved },
      },
    }
  }

  // Its record at the Mac is gone: the session shows `released`, and what was
  // queued meanwhile starts the daemon's process (`takeUpQueued`), as the next
  // instruction does otherwise. Closed there before the daemon's turn ended,
  // the daemon keeps it; while the process is being let go of, it goes to
  // `released` once it has exited, and what was queued starts the next one
  // after it.
  action macCloses(s: str): bool = {
    val l = placeOf(st, s)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    val seen = { ...st, seenOpen: st.seenOpen.set(s, false), looked: st.looked.set(s, true) }
    all {
      l > 0, not(openElsewhere(st, s)), watched(st, l), not(L.unscanned), not(st.unreadable.get(s)),
      if (L.held == Mac) st' = takeUpQueued(setL(seen, l, { ...L, held: Released }), s)
      else if (L.held == Releasing) all {
        L.releasingTo == Mac,
        st' = takeUpQueued(setL(seen, l, { ...L, releasingTo: Released }), s),
      }
      else all { L.held == Daemon, L.macOpen, st' = setL(seen, l, { ...L, macOpen: false }) },
    }
  }

  // The watcher reads the session records for the conversation for the
  // first time since a restart (`unscanned`): what it sees applies as in
  // macOpens and macCloses (let go of, or being let go of, it is the Mac's if
  // open there; the Mac's, it is let go of if closed), and the launch is
  // scanned. Shown `released` then, it is so for devices from then on; what
  // waited for the Mac is taken up (`takeUpQueued`).
  action ownedScan(s: str): bool = {
    val l = placeOf(st, s)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    val open = openElsewhere(st, s)
    val held = if (L.held == Released and open) Mac else if (L.held == Mac and not(open)) Released else L.held
    val st1 = { ...setL(st, l, { ...L, unscanned: false, held: held,
                                 releasingTo: if (L.held == Releasing) (if (open) Mac else Released) else L.releasingTo }),
                seenOpen: st.seenOpen.set(s, open), looked: st.looked.set(s, true),
                events: st.events.union(if (held == Released) Set("scanned", "scanReleased") else Set("scanned")) }
    all {
      l > 0, L.unscanned, watched(st, l), not(st.unreadable.get(s)),
      st' = if (L.held == Mac and held == Released) takeUpQueued(st1, s) else st1,
    }
  }

  // The daemon's process ends by itself (it crashed, was killed, or didn't
  // start) while the daemon holds it: a turn under way is over, its approvals
  // close, what is queued is dropped, and devices get `session.exited`. rc
  // stays on; the next instruction starts it again, unless the conversation
  // was opened at the Mac during the turn, which then has it, and what is
  // queued waits for it to be closed there. `released` only
  // after the records are read (`readRecords`): open elsewhere, it is the
  // Mac's; unreadable, it is shown `releasing` until the watcher looks.
  pure def ownGone(st: State, s: str): State = {
    val l = ownedOf(st, s)
    val where = if (st.launches.get(l).macOpen) Mac else Released
    val kept = if (where == Mac) st else discardQueue(st, s)
    val st1 = { ...gone(processGone(kept, s), s, where),
                notices: st.notices.union(Set((s, "session.exited"))), letGoBy: st.letGoBy.union(Set("exit")) }
    if (where == Released) readRecords(st1, l) else st1
  }

  // The daemon's driver found nothing of the session running in Codex launch
  // l's thread any more (its turn, the commands and subagents it started):
  // the session goes rc off, and the launch ends. End of a thread the daemon
  // had let go of with nothing running is codexEnd and this in one step.
  action codexEnds(l: int): bool = {
    val L = st.launches.get(l)
    val st1 = doRcOff(st, L.session)
    all {
      L.state == Bound, L.ending,
      st' = { ...setL(st1, l, { ...st1.launches.get(l), state: Ended }), events: st.events.union(Set("codexEnded")) },
    }
  }

  // It couldn't tell, on two connections: the session goes on as it was, a
  // turn it was stopping included, devices get `launch.stop_failed`, and End
  // can be asked again.
  action codexEndFails(l: int): bool = {
    val L = st.launches.get(l)
    val s = L.session
    val ss = sess(st, s)
    all {
      L.state == Bound, L.ending,
      st' = { ...setS(setL(st, l, { ...L, ending: false }), s, { ...ss, turn: if (ss.turn == Stopping) Running else ss.turn }),
              notices: st.notices.union(Set((s, "launch.stop_failed"))) },
    }
  }

  // The driver of the process asked for by launch l does what comes before
  // its start, once no process of the conversation runs (the one before it
  // has exited), no earlier one is still to start, and no process left from
  // before a restart is still to be ended (the driver deals with that
  // first): it catches up what was written at the Mac, which takes a while.
  // Anything may happen meanwhile; nothing it saw then decides the start.
  pure def startable(st: State, l: int): bool = {
    val L = st.launches.get(l)
    val s = L.session
    and {
      L.starting,
      st.live.get(s) == 0,
      LAUNCHES.forall(k => (k != l and st.launches.get(k).session == s and st.launches.get(k).starting)
                             implies st.launches.get(k).latestRun > L.latestRun),
      LAUNCHES.forall(k => not(st.launches.get(k).leftoverDue)),
    }
  }
  action ownedObserves(l: int): bool = all {
    startable(st, l),
    not(st.launches.get(l).observed),
    st' = setL(st, l, { ...st.launches.get(l), observed: true }),
  }

  // Then the process starts, checked again right before. Still to start
  // only while the daemon holds the conversation for this run and it isn't
  // kept for a terminal it was handed to (`reserved`): else it doesn't start
  // (`startsRefused`). Then the daemon reads the session records again, and
  // what it sees is what it last saw of the terminal (`seenOpen`). Records it
  // can't read fail closed: nothing starts, as for a process that doesn't
  // start (and the conversation is then shown `releasing` until the watcher
  // looks). With the conversation open at the Mac (`openElsewhere`), nothing
  // starts, the session shows `mac`, and what is queued is dropped. A
  // process that doesn't start (`ok` false: its directory changed, it
  // couldn't be run) is gone as one that ends by itself. Started, it runs
  // with the launch's settings and waits for an instruction.
  action ownedStarts(l: int, ok: bool): bool = {
    val L = st.launches.get(l)
    val s = L.session
    val after = startsState(st, l, ok)
    all {
      startable(st, l),
      L.observed,
      st' = if (L.held != Daemon or st.reserved.get(s) > 0) startsRefused(st, l)
            else if (st.unreadable.get(s)) after
            else { ...after, seenOpen: after.seenOpen.set(s, openElsewhere(st, s)), looked: after.looked.set(s, true) },
    }
  }

  // Launch l's process, no longer to start, doesn't: let go of meanwhile, the
  // conversation goes where it was to go (`arrive`); held (kept for a
  // terminal), it is gone as a process that ends by itself.
  pure def startsRefused(st: State, l: int): State = {
    val L = st.launches.get(l)
    val st0 = { ...setL(st, l, { ...L, starting: false }), events: st.events.union(Set("startRefused")) }
    if (L.held == Releasing) arrive(st0, l, L.releasingTo)
    else if (L.held == Daemon) ownGone(st0, L.session)
    else st0
  }

  // What ownedStarts leads to, but for `seenOpen`.
  pure def startsState(st: State, l: int, ok: bool): State = {
    val L = st.launches.get(l)
    val s = L.session
    val bound = L.state == Bound and L.owned and ownedOf(st, s) == l
    val st0 = setL(st, l, { ...L, starting: false })
    // (a process that started clears `unscanned`: the check right before it
    // read the session records)
    val started = { ...setL(st0, l, { ...L, starting: false, taken: L.settings, changes: List(), unscanned: false }),
                    live: st.live.set(s, L.latestRun), missed: st.missed.set(s, false) }
    val blind = st.unreadable.get(s)
    val fails = not(ok) or blind
    val st0b = if (blind) { ...st0, events: st0.events.union(Set("startUnreadable")) } else st0
    if (not(bound)) {
      if (not(blind) and openElsewhere(st, s))
        { ...setL(st0, l, { ...L, starting: false, held: Mac }), events: st0.events.union(Set("openElsewhere")) }
      else if (fails) {
        val st1 = setL(st0b, l, { ...L, starting: false, held: if (L.held == Releasing) L.releasingTo else L.held })
        if (st1.launches.get(l).held == Released) readRecords(st1, l) else st1
      }
      else started
    }
    else if (not(blind) and openElsewhere(st, s)) {
      val st1 = if (L.held == Daemon) gone(st0, s, Mac) else arrive(st0, l, Mac)
      { ...st1, events: st1.events.union(Set("openElsewhere")) }
    }
    else if (fails) (if (L.held == Daemon) ownGone(st0b, s) else arrive(st0b, l, L.releasingTo))
    else if (L.held == Daemon) setS(started, s, { ...sess(started, s), stopWaiting: true })
    else started
  }

  // The process that runs session s's conversation exits: one being let go
  // of, or one that ends by itself.
  // - An older run of the launch, let go of while the next one waited to
  //   start: a turn it hadn't ended is over; nothing else changes (the next
  //   one starts now).
  // - The launch's latest run: held, it ended by itself (`ownGone`);
  //   `releasing`, the conversation is free, or the Mac's (`arrive`), and a
  //   turn it hadn't ended is over with its approvals.
  // - The latest run of a launch that ended (rc off, End): the conversation
  //   is free (`releasing` goes to where it was to go), and a turn it hadn't
  //   ended is over with its approvals, if the session is still as the
  //   launch left it (rc off in the epoch it was bound in).
  pure def exitState(st: State, s: str): State = {
    val r = st.live.get(s)
    val st0 = { ...st, live: st.live.set(s, 0) }
    val l = ownedOf(st, s)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    val ended = LAUNCHES.filter(k => k != l and st.launches.get(k).session == s and st.launches.get(k).owned
                                     and st.launches.get(k).latestRun == r)
    val ss = sess(st0, s)
    if (l > 0 and L.firstRun <= r and r < L.latestRun)
      { ...(if (ss.turn != Idle) setS(st0, s, { ...ss, turn: Idle }) else st0),
        events: st0.events.union(Set("staleExit")) }
    else if (l > 0 and L.latestRun == r and L.held == Daemon) ownGone(st0, s)
    else if (l > 0 and L.latestRun == r and L.held == Releasing) arrive(processGone(st0, s), l, L.releasingTo)
    else if (l == 0 or L.latestRun != r) {
      val k = ended.fold(0, (m, x) => x)
      val K = getOr(st.launches, k, UNUSED_LAUNCH)
      val st1 = if (k > 0 and K.held == Releasing) {
          val a = setL(st0, k, { ...K, held: K.releasingTo })
          val b = if (K.releasingTo == Released) readRecords(a, k) else a
          { ...b, events: b.events.union(Set("endedFree")) }
        } else st0
      if (k > 0 and ss.epoch == K.boundEpoch and not(ss.rc))
        { ...processGone(st1, s), events: st1.events.union(Set("endedExit")) }
      else st1
    }
    else st0
  }

  action ownedExited(s: str): bool = all {
    st.live.get(s) > 0,
    st' = exitState(st, s),
  }

  // The process answers the oldest settings change sent to it. It takes them
  // (a turn under way goes on with them)...
  action ownedSettingsTaken(l: int): bool = {
    val L = st.launches.get(l)
    val ss = sess(st, L.session)
    all {
      L.state == Bound, L.owned, daemonRuns(st, L.session), L.changes.length() > 0,
      st' = setL(st, l, { ...L, taken: L.changes.head()._1, changes: L.changes.tail(),
                         midTurn: L.midTurn or ss.turn != Idle }),
    }
  }

  // ...or refuses them (Claude Code answers with an error): devices get
  // `launch.settings_failed`, and the launch shows the settings the process
  // runs with, unless a later change is still to be answered.
  action ownedSettingsRefused(l: int): bool = {
    val L = st.launches.get(l)
    val rest = L.changes.tail()
    all {
      L.state == Bound, L.owned, daemonRuns(st, L.session), L.changes.length() > 0,
      st' = { ...setL(st, l, { ...L, changes: rest, settings: if (rest.length() == 0) L.taken else L.settings }),
              notices: st.notices.union(Set((L.session, "launch.settings_failed"))) },
    }
  }

  // ---------------------------------------------------------------------------
  // Daemon restart
  // ---------------------------------------------------------------------------

  // All sessions become unsynced; pending approvals expire (the decision moves
  // to the PC); a stop in flight stays (tools denied until it is confirmed);
  // queued instructions are discarded; delivered ones no hook has shown are
  // reported; starting launches fail. A turn the daemon last saw running
  // stays so (the agent may still run it), and one awaiting an approval is
  // running, the approval expired.
  //
  // A bound Codex launch: its thread stayed on the resident app-server, a
  // turn under way included. Its session is synced again; a turn under way
  // is followed until it ends (what the app-server reports stands for its
  // hooks), and an idle one waits for its next instruction. A new thread no
  // turn has run in can't be opened again: its launch ends, and its session
  // goes rc off.
  //
  // The daemon's Claude processes: none is still to start, and the drivers'
  // offers and waits are gone. Stopped as it should be (`killed` false), the
  // daemon ended its processes (it ends their groups as it stops). Killed, a
  // process that ran may still run: one known by its pid and start time
  // (`known`) is a leftover of its launch (bound or ended), which the driver
  // ends before anything else (`leftoverDone`); one whose start time isn't
  // known isn't signalled, and runs on as a process that isn't the daemon's
  // (the model has it keep the conversation open, as a terminal at the Mac
  // does). A leftover not yet known to be gone (one the driver is still to
  // deal with, or couldn't end) is one again after a further restart, which
  // deals with it again.
  // Each conversation the daemon ran is let go of: `releasing` (to
  // `released`) while a leftover of the conversation is still to be ended,
  // else `released` (one being let go of too). What the daemon knew of the
  // terminal is gone: each launch it ran is `unscanned`, and devices see one
  // let go of as `releasing`, with no command for the Mac, until the watcher
  // has read the session records (`ownedScan`) or a process of it has
  // started; one open at the Mac is seen there then. It stays rc on and
  // synced. A turn that was under way is over (its approvals expired
  // above), and devices get `turn.stopped`. A bound Claude launch that ran
  // as a background session of an earlier version (`owned` false) ends, and
  // its session goes rc off. Runs are numbered anew (from 0: none).
  // Channels drop; sealed commands in flight and the stored command results survive.
  //
  // A session that had stop_requested becomes Stopping (03, restart step 2):
  // the approval its stop waited for expires here. `literal = true` keeps
  // stop_requested and AwaitingApproval instead, as an earlier wording of step 2
  // could be read; lifecycle_test.qnt shows that this breaks unsyncedInert and
  // awaitingIffPending. The stops recorded for `stopped` are kept.
  pure def restartState(st: State, literal: bool, killed: bool, known: bool): State = {
    // The launches with a leftover, and the sessions whose conversation one
    // may run.
    val left = LAUNCHES.filter(k => {
      val K = st.launches.get(k)
      val r = getOr(st.live, K.session, 0)
      K.owned and (K.leftover or (killed and known and r > 0 and K.firstRun > 0 and K.firstRun <= r and r <= K.latestRun))
    })
    val leftIn = left.map(k => st.launches.get(k).session)
    val foreign = SESSIONS.filter(s => killed and not(known) and st.live.get(s) > 0)
    val st1 = SESSIONS.fold(st, (acc, s) => {
      val ss = sess(acc, s)
      if (ss.status != Active) acc
      else {
        val a1 = expireApprovals(markUnknown(discardQueue(acc, s), s), s)
        val kept =
          if (literal) { ...sess(a1, s), synced: false, turn: if (stopInFlight(ss)) ss.turn else Idle, stopWaiting: false }
          else { ...sess(a1, s), synced: false,
                 turn: if (stopInFlight(ss)) Stopping else if (ss.turn == Idle) Idle else Running,
                 stopWaiting: false, stopRequested: false }
        setS(a1, s, kept)
      }
    })
    val st2 = LAUNCHES.fold(st1, (acc, l) => {
      val L = acc.launches.get(l)
      val s = L.session
      if (L.state == Starting)
        setInstr({ ...acc, launches: acc.launches.set(l, { ...L, state: Failed }) },
                 L.prompt, i => { ...i, state: Discarded })
      else if (L.state == Bound and L.owned) {
        val a1 = setL(acc, l, { ...L, held: if (leftIn.contains(s)) Releasing else Released,
                                macOpen: false, releaseAfterTurn: false, changes: List(),
                                releasingTo: Released })
        val a2 = setS(a1, s, { ...sess(a1, s), synced: true, turn: Idle, stopRequested: false })
        val a3 = if (L.held == Releasing) { ...a2, events: a2.events.union(Set("restartReleasing")) } else a2
        if (sess(st, s).turn != Idle)
          { ...a3, notices: a3.notices.union(Set((s, "turn.stopped"))), letGoBy: a3.letGoBy.union(Set("restart")) }
        else a3
      } else if (L.state == Bound and not(L.claude)) {
        val ss1 = sess(acc, s)
        if (L.fresh and ss1.gen == L.bindGen) {
          val a1 = setS({ ...acc, launches: acc.launches.set(l, { ...L, state: Ended, ending: false }) }, s,
                        { ...ss1, synced: true })
          if (ss1.status == Active and ss1.rc and launchOf(acc, s) == l) doRcOff(a1, s) else a1
        } else if (ss1.status == Active and ss1.rc and launchOf(acc, s) == l)
          setS(acc, s, { ...ss1, synced: true, stopWaiting: ss1.turn == Idle })
        else acc
      } else if (L.state == Bound and L.claude) {
        val a1 = setS({ ...acc, launches: acc.launches.set(l, { ...L, state: Ended, ending: false }) }, s,
                      { ...sess(acc, s), synced: true })
        if (sess(a1, s).status == Active) doRcOff(a1, s) else a1
      } else acc
    })
    // What the daemon keeps of its Claude processes only in memory is gone.
    val st2b = { ...st2,
                 launches: LAUNCHES.mapBy(l => {
                   val L = st2.launches.get(l)
                   val L1 = { ...L, starting: false,
                              leftover: left.contains(l), leftoverDue: left.contains(l),
                              unscanned: L.owned and (L.state == Bound or L.state == Ended),
                              latestRun: 0, firstRun: 0 }
                   if (L.owned and L.state != Bound)
                     { ...L1, held: if (left.contains(l)) Releasing else Released, releasingTo: Released }
                   else L1
                 }),
                 sessions: SESSIONS.mapBy(s => { ...st2.sessions.get(s), offered: 0, offerRun: 0, rewaitRun: 0 }),
                 live: SESSIONS.mapBy(s => 0),
                 missed: SESSIONS.mapBy(s => false),
                 closeWhenIdle: SESSIONS.mapBy(s => ""),
                 terminal: SESSIONS.mapBy(s => st2.terminal.get(s) or foreign.contains(s)),
                 looked: SESSIONS.mapBy(s => false),
                 reserved: SESSIONS.mapBy(s => 0),
                 events: st2.events.union(if (left.size() > 0) Set("leftover") else Set()) }
    // Every stop taken so far is compared again, for a window from now: the
    // daemon has the latest of each sender's stops for each session.
    val taken = SESSIONS.fold(Set(), (acc, s) => acc.union(st.stopsApplied.get(s).map(p => p._8)))
    { ...st2b,
      windows: taken.map(id => (id, st.now)),
      stopWindows: SESSIONS.mapBy(s => DEVICES.filter(d => st.stopRecords.get(s).get(d)._2 > 0)
        .map(d => (d, st.stopRecords.get(s).get(d)._1, st.stopRecords.get(s).get(d)._2))),
      restarts: st.restarts + 1,
      channel: DEVICES.mapBy(d => List()),
      onChannel: DEVICES.mapBy(d => Set()) }
  }

  action restart: bool = all {
    st.restarts < MAX_RESTARTS,
    st' = restartState(st, false, false, false),
  }

  // The daemon was killed (its processes may outlive it), and starts again.
  action restartKilled(known: bool): bool = all {
    st.restarts < MAX_RESTARTS,
    st' = restartState(st, false, true, known),
  }

  // The driver has dealt with launch l's leftover (`leftoverDue`): it ended
  // it, or found it gone (`gone`), or couldn't end it or tell whether it is
  // that process. Gone, each launch of the conversation still `releasing`
  // with no process asked for since the restart goes where it was to go
  // (`released` after the records are read, `readRecords`); a release a
  // device asked for meanwhile is done. Not gone, they are held
  // `leftover`, and its pid and start time stay stored: the process runs on
  // as one that isn't the daemon's, and has the conversation open. A later
  // check (the watcher's) that finds it gone (`gone`) frees them, as it frees
  // those `releasing` with no process asked for. An instruction queued
  // meanwhile (it asked for no process) then starts one if the conversation
  // is let go of, is dropped if the leftover holds it, and waits for the Mac
  // while it is open there.
  action leftoverDone(l: int, gone: bool): bool = {
    val L = st.launches.get(l)
    val s = L.session
    val st0 = { ...setL(st, l, { ...L, leftover: not(gone), leftoverDue: false }),
                events: st.events.union(Set(if (not(gone)) "leftoverStays"
                                            else if (L.leftoverDue) "leftoverGone" else "leftoverGoneLater")) }
    val st1 = LAUNCHES.fold(st0, (acc, k) => {
      val K = acc.launches.get(k)
      val waiting = K.session == s and K.owned and K.latestRun == 0
                      and (K.held == Releasing or K.held == Leftover)
      if (not(waiting)) acc
      else if (not(gone)) setL(acc, k, { ...K, held: Leftover })
      else if (K.state == Bound) arrive(acc, k, K.releasingTo)
      else if (K.releasingTo == Released) readRecords(setL(acc, k, { ...K, held: Released }), k)
      else setL(acc, k, { ...K, held: K.releasingTo })
    })
    // What was queued meanwhile: let go of, it starts a process (unless the
    // conversation is kept for a hand-off, whose end takes it up); held by
    // the leftover, it is dropped; at the Mac, it waits.
    val b = ownedOf(st1, s)
    val held = getOr(st1.launches, b, UNUSED_LAUNCH).held
    val queued = b > 0 and sess(st1, s).queue.length() > 0
    all {
      L.leftover,
      L.leftoverDue or gone,
      st' = if (not(queued) or (held == Released and st1.reserved.get(s) > 0)) st1
            else if (held == Released) {
              val st2 = startProcess(st1, s)
              { ...st2, events: st2.events.union(Set("startAfterLeftover")) }
            }
            else if (held == Leftover) discardQueue(st1, s)
            else st1,
    }
  }

  // ---------------------------------------------------------------------------
  // Init and step
  // ---------------------------------------------------------------------------

  pure val INIT: State = {
    now: 1,
    sessions: SESSIONS.mapBy(s => NO_SESSION),
    approvals: Map(),
    nextAppr: 1,
    instrs: Map(),
    launches: LAUNCHES.mapBy(l => UNUSED_LAUNCH),
    revoked: Set(),
    nextCmd: 1,
    devSeq: DEVICES.mapBy(d => 0),
    devClock: DEVICES.mapBy(d => 0),
    outbox: DEVICES.mapBy(d => List()),
    channel: DEVICES.mapBy(d => List()),
    onChannel: DEVICES.mapBy(d => Set()),
    sealedInFlight: Set(),
    seen: Map(),
    stopWindows: SESSIONS.mapBy(s => Set()),
    stopRecords: SESSIONS.mapBy(s => DEVICES.mapBy(d => (-1, 0))),
    windows: Set(),
    restarts: 0,
    stoppedRefusals: 0,
    effects: Map(),
    effectAuth: Map(),
    queuedCount: Map(),
    deliverCount: Map(),
    launchStartCounts: Set(),
    stopsApplied: SESSIONS.mapBy(s => Set()),
    notices: Set(),
    letGoBy: Set(),
    lastRun: 0,
    live: SESSIONS.mapBy(s => 0),
    terminal: SESSIONS.mapBy(s => false),
    missed: SESSIONS.mapBy(s => false),
    terminalWorks: SESSIONS.mapBy(s => false),
    closeWhenIdle: SESSIONS.mapBy(s => ""),
    closed: Set(),
    unreadable: SESSIONS.mapBy(s => false),
    reserved: SESSIONS.mapBy(s => 0),
    handTerm: SESSIONS.mapBy(s => 0),
    handKind: SESSIONS.mapBy(s => 0),
    handAt: SESSIONS.mapBy(s => 0),
    seenOpen: SESSIONS.mapBy(s => false),
    looked: SESSIONS.mapBy(s => true),
    freeTold: Set(),
    events: Set(),
  }

  action init: bool = st' = INIT

  // Where random runs of launched sessions start (`--init=initLaunched`): d1
  // launched a Claude session on s1 (launch 1), which the daemon runs, and a
  // Codex session on s2 (launch 2). Both are bound, rc on in epoch 1, and
  // their prompts (commands 1 and 2) delivered. The Claude session's first
  // turn runs in the daemon's process; the Codex session's is over, and the
  // daemon's client of its thread waits. From `init` a run seldom gets this
  // far and then on to a release, the Mac or a settings change.
  pure def launchedBound(l: int, s: str, claude: bool): Launch = {
    ...UNUSED_LAUNCH, state: Bound, session: s, device: "d1", requestOk: true,
    everBound: true, boundEpoch: 1, prompt: l, claude: claude,
    owned: claude, held: if (claude) Daemon else Released, runs: if (claude) 1 else 0,
    latestRun: if (claude) 1 else 0, firstRun: if (claude) 1 else 0,
  }

  pure def launchedPrompt(id: int, s: str, process: int): Instr = {
    session: s, epoch: 1, state: Delivered, device: "d1", devSeq: id, devAt: 0, reply: false,
    viaSealed: false, launch: id, gen: 2, acked: true, revokedBefore: false, openStops: Set(), process: process,
  }

  pure def launchedIdle(l: int): Session = {
    ...NO_SESSION, status: Active, incarnation: 1, rc: true, epoch: 1, epochStart: 1,
    gen: 2, stopWaiting: true, launch: l, connectedBy: "launch",
  }

  pure val LAUNCHED: State =
    { ...INIT,
      sessions: Map("s1" -> { ...launchedIdle(1), turn: Running, stopWaiting: false }, "s2" -> launchedIdle(2)),
      launches: Map(1 -> launchedBound(1, "s1", true), 2 -> launchedBound(2, "s2", false), 3 -> UNUSED_LAUNCH),
      instrs: Map(1 -> launchedPrompt(1, "s1", 1), 2 -> launchedPrompt(2, "s2", 0)),
      nextCmd: 3,
      devSeq: INIT.devSeq.set("d1", 2),
      seen: Map(1 -> 1, 2 -> 1),
      effects: Map(1 -> 1, 2 -> 1),
      effectAuth: Map(1 -> true, 2 -> true),
      queuedCount: Map(1 -> 1, 2 -> 1),
      deliverCount: Map(1 -> 1, 2 -> 1),
      launchStartCounts: Set(0, 1),
      lastRun: 1,
      live: INIT.live.set("s1", 1),
    }

  action initLaunched: bool = st' = LAUNCHED

  action step: bool = {
    nondet s = SESSIONS.oneOf()
    nondet l = LAUNCHES.oneOf()
    nondet d = DEVICES.oneOf()
    nondet op = Set(Prompt, Stop, Decide, RcOff, End, Close, LaunchStart, Settings, Release).oneOf()
    nondet sealed = Set(true, false).oneOf()
    nondet flag = Set(true, false).oneOf()
    nondet flag2 = Set(true, false).oneOf()
    any {
      // the PC and the hooks of a turn
      any {
        rcOn(s), localTurnStart(s), preToolUse(s, flag), postToolUse(s), permissionRequest(s, flag),
        terminalAllow(s), finishTurn(s, flag), stopConfirmed(s, flag, flag2), deliver(s),
        ownedOffer(s), ownedClaim(s), ownedRewait(s),
      },
      // what ends or interrupts it (a group of its own, so that turns get somewhere)
      any {
        rcOffPc(s), approvalDeviceClose(s), resyncIdle(s, flag), codexNewerTurn(s, flag),
        stopWaitEnds(s), localSessionEnd(s), idleClose(s), purge(s),
      },
      // launches, and where a Claude conversation is
      any {
        launchBind(l, s), launchFail(l), codexEnds(l), codexEndFails(l),
        ownedObserves(l), ownedStarts(l, flag), ownedIdle(s), ownedExited(s), macTerminal(s), terminalTurn(s), takeOver(s, flag, true), takesOverWhenIdle(s), macAnswers(s), recordsReadable(s), macOpens(s), macCloses(s), ownedScan(s),
        leftoverDone(l, flag),
      },
      // handing a conversation to a terminal at the Mac
      any {
        handOff(s, flag), handedStarts(s), handedRegisters(s), handedExits(s), handoffEnds(s), handoffTaken(s),
      },
      // launch settings
      any { ownedSettingsTaken(l), ownedSettingsRefused(l) },
      // devices
      deviceSend(d, op, sealed),
      // the network, the daemon's checks and the clock
      any { flush(d), reconnect(d), confirm(d), receiveChannelWith(d, flag), receiveSealed(flag), forgetResult, stopWindowEnds, tick },
      // the daemon restarts; a device is revoked (both bounded per run)
      any { restart, restartKilled(flag), revoke(d) },
    }
  }

  // The steps of `step`, with the steps of launched sessions, the commands
  // for them (launch.settings, session.release, instructions and stops), the
  // channel that carries them, the daemon's processes starting and exiting,
  // the Mac, and the steps that take a turn or a settings change through,
  // made more likely: for runs from `initLaunched`
  // (`--init=initLaunched --step=stepLaunched`), which otherwise seldom get a
  // launched session through a release, the Mac or a settings change and back.
  action stepLaunched: bool = {
    nondet l = LAUNCHES.oneOf()
    nondet s = SESSIONS.oneOf()
    nondet d = PAIRED.oneOf()
    nondet op = Set(Settings, Prompt, Release, Stop, End).oneOf()
    any {
      step,
      any {
        ownedObserves(l), ownedStarts(l, true), ownedExited(s), macTerminal(s), recordsReadable(s), macOpens(s), macCloses(s), ownedScan(s), ownedIdle(s),
        macAnswers(s), terminalTurn(s), takeOver(s, false, true), takesOverWhenIdle(s), ownedOffer(s), ownedClaim(s), ownedRewait(s), leftoverDone(l, true),
      },
      any { handOff(s, true), handedStarts(s), handedRegisters(s), handedExits(s), handoffEnds(s), handoffTaken(s) },
      any { ownedSettingsTaken(l), ownedSettingsRefused(l) },
      any { deviceSend(d, op, false), receiveChannel(d) },
      any { ownedSettingsTaken(l), finishTurn(s, false), deliver(s) },
      any { codexEnds(l), codexEndFails(l) },
    }
  }

  // ---------------------------------------------------------------------------
  // Invariants (03-session-lifecycle, "Invariants (checked by the model)")
  // ---------------------------------------------------------------------------

  // Retrying a device command never causes a second effect.
  val atMostOnceEffect: bool =
    st.effects.keys().forall(id => st.effects.get(id) <= 1)

  // Only commands from paired, non-revoked devices have effects.
  val onlyPairedDevices: bool =
    st.effectAuth.keys().forall(id => st.effectAuth.get(id))

  // A tool run after an approval was allowed by a paired device or at the PC.
  // The agent runs the tool when the hook answers allow (postToolUse) or when
  // it is allowed at the terminal; the daemon's part is that the hook answers
  // allow only for an allow from a paired, non-revoked device.
  val toolsRequireAuthorizedApproval: bool =
    st.approvals.keys().forall(n => {
      val a = st.approvals.get(n)
      and {
        a.answer == "allow" implies (a.state == Allowed and (a.by == "pc" or (PAIRED.contains(a.by) and a.byAuthorized))),
        a.ran implies (a.state == Allowed and a.answer == "allow"),
      }
    })

  // AwaitingApproval <=> the latest approval is pending. Only the latest
  // approval of a session can be pending, only in an active session, and only
  // for the session's current turn.
  val awaitingIffPending: bool = and {
    SESSIONS.forall(s => sess(st, s).status == Active implies
      ((sess(st, s).turn == AwaitingApproval) iff pendingAppr(st, s))),
    st.approvals.keys().forall(n => {
      val a = st.approvals.get(n)
      val ss = sess(st, a.session)
      a.state == Pending implies (ss.appr == n and ss.status == Active and ss.gen == a.gen)
    }),
  }

  // An approval is decided once, even if both a device and the PC answer.
  val singleDecision: bool =
    st.approvals.keys().forall(n => st.approvals.get(n).decisions <= 1)

  // No instruction is queued or delivered twice.
  val promptsNotDuplicated: bool = and {
    st.queuedCount.keys().forall(id => st.queuedCount.get(id) <= 1),
    st.deliverCount.keys().forall(id => st.deliverCount.get(id) <= 1),
    SESSIONS.forall(s => sess(st, s).queue.indices().forall(i =>
      sess(st, s).queue.indices().forall(j => i != j implies sess(st, s).queue[i] != sess(st, s).queue[j]))),
    SESSIONS.forall(s => SESSIONS.forall(s2 => s != s2 implies
      sess(st, s).queue.indices().forall(i => sess(st, s2).queue.indices().forall(j =>
        sess(st, s).queue[i] != sess(st, s2).queue[j])))),
    SESSIONS.forall(s => sess(st, s).queue.foldl(true, (ok, id) => ok and st.instrs.get(id).state == Queued)),
  }

  // Queued instructions exist only while rc is on and belong to the current
  // epoch: every queued instruction is in its session's queue, and every entry
  // of a queue belongs to an active session with rc on, in its current epoch.
  val queueCurrentEpoch: bool = and {
    SESSIONS.forall(s => {
      val ss = sess(st, s)
      ss.queue.foldl(true, (ok, id) => ok and ss.status == Active and ss.rc
        and st.instrs.get(id).epoch == ss.epoch and st.instrs.get(id).session == s)
    }),
    st.instrs.keys().forall(id => {
      val i = st.instrs.get(id)
      i.state == Queued implies (SESSIONS.contains(i.session)
        and sess(st, i.session).queue.foldl(false, (f, x) => f or x == id))
    }),
  }

  // After a stop, no instruction sent before it is still queued: by channel
  // order, and for the stopping device's own instructions also by its send
  // time, however they arrived. So: nothing queued (from any device) when the
  // stop took effect is still queued; an instruction that came over the
  // channel the stop came over was sent after it (a stop counts in its own
  // epoch); and an instruction from the stopping device, let in while the
  // stop's window was open, wasn't sent earlier by that device's clock.
  val noQueuedAfterStop: bool =
    SESSIONS.forall(s => sess(st, s).queue.foldl(true, (ok, id) => {
      val i = st.instrs.get(id)
      ok and st.stopsApplied.get(s).forall(p => and {
        p._7 implies not(p._5.contains(id)),
        // A stop that changed nothing leaves what was queued when it came;
        // anything let in after it was not sent before it.
        not(p._5.contains(id)) implies and {
          (p._1 == i.device and p._4 == i.epoch and not(p._3) and not(i.viaSealed)) implies p._2 < i.devSeq,
          // within the stop's window
          (p._1 == i.device and i.openStops.contains(p._8)) implies i.devAt >= p._6,
        },
      })
    }))

  // A revoked device has no queued instructions and no starting launches.
  val revokedLeavesNothingQueued: bool =
    st.revoked.forall(d => and {
      st.instrs.keys().forall(id => st.instrs.get(id).device == d implies st.instrs.get(id).state != Queued),
      LAUNCHES.forall(l => st.launches.get(l).device == d implies st.launches.get(l).state != Starting),
    })

  // An unsynced session has no queued instructions, no approvals open on
  // devices and no pending stop request.
  val unsyncedInert: bool =
    SESSIONS.forall(s => {
      val ss = sess(st, s)
      (ss.status == Active and not(ss.synced)) implies and {
        ss.queue.length() == 0,
        st.approvals.keys().forall(n => st.approvals.get(n).session == s implies not(st.approvals.get(n).deviceOpen)),
        not(ss.stopRequested),
      }
    })

  // A closed session runs nothing (a stopping session only waits to stop: no
  // approval, no Stop hook waiting for a device, no second stop).
  val closedSessionsInert: bool =
    SESSIONS.forall(s => {
      val ss = sess(st, s)
      and {
        ss.status != Active implies and {
          not(ss.rc), ss.queue.length() == 0, not(ss.stopWaiting),
          not(ss.stopRequested),
          ss.turn == Idle or ss.turn == Stopping,
          not(pendingAppr(st, s)),
        },
        ss.turn == Stopping implies and {
          not(pendingAppr(st, s)), not(ss.stopWaiting), not(ss.stopRequested),
        },
      }
    })

  // Approvals are open on devices only while pending and rc on.
  val deviceOpenOnlyWhileOn: bool =
    st.approvals.keys().forall(n => {
      val a = st.approvals.get(n)
      a.deviceOpen implies (a.state == Pending and sess(st, a.session).status == Active and sess(st, a.session).rc)
    })

  // A launch never starts while maxLaunched launches count.
  val launchLimit: bool = st.launchStartCounts.forall(k => k < MAX_LAUNCHED)

  // The real prompt of a launch is delivered only after the launch is bound:
  // it is held while the launch is starting, and queued or delivered only in
  // the session the launch was bound to.
  val launchedPromptOnlyWhenBound: bool =
    st.instrs.keys().forall(id => {
      val i = st.instrs.get(id)
      val L = getOr(st.launches, i.launch, UNUSED_LAUNCH)
      i.launch > 0 implies and {
        i.state == Held implies L.state == Starting,
        (i.state == Queued or i.state == Delivered or i.state == Unknown) implies
          (L.everBound and L.session == i.session),
      }
    })

  // A session becomes connected only by rc on at the PC or by a launch
  // requested by a paired device.
  val attachedNotFromDevice: bool =
    SESSIONS.forall(s => {
      val ss = sess(st, s)
      (ss.status == Active and ss.rc) implies
        (ss.connectedBy == "pc" or
          (ss.connectedBy == "launch" and ss.launch > 0 and st.launches.get(ss.launch).requestOk
            and st.launches.get(ss.launch).session == s
            and PAIRED.contains(st.launches.get(ss.launch).device)))
    })

  // ---------------------------------------------------------------------------
  // Invariants of launched sessions (02-agent-adapters, Where a Claude Code
  // conversation is; Settings; not in 03's list)
  // ---------------------------------------------------------------------------

  // A launched Claude session is the daemon's while its launch is bound:
  // active with rc on and synced, in the epoch it was bound in (no hook of a
  // process at the Mac turns it on or off or ends it, and a daemon restart
  // keeps it synced); and an approval it waits for is open on devices, since
  // it has no terminal to answer it.
  val ownedConnected: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      val ss = sess(st, L.session)
      (L.state == Bound and L.owned) implies and {
        L.claude, launchOf(st, L.session) == l,
        ss.status == Active, ss.rc, ss.synced, ss.epoch == L.boundEpoch,
        pendingAppr(st, L.session) implies openOnDevices(st, L.session),
      }
    })

  // A conversation the daemon let go of, or that is open at the Mac, runs
  // nothing in denrei: no turn, approval or stop, no process waiting for an
  // instruction, no settings change waiting for an answer, and nothing queued
  // but what waits for the Mac, or for a terminal it is kept for.
  val releasedInert: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      val ss = sess(st, L.session)
      (L.state == Bound and L.owned and (L.held == Released or L.held == Mac or L.held == Leftover)) implies and {
        ss.turn == Idle, not(pendingAppr(st, L.session)), not(ss.stopRequested),
        ss.queue.length() == 0 or L.held == Mac or st.reserved.get(L.session) > 0, not(ss.stopWaiting),
        not(L.macOpen), not(L.releaseAfterTurn), L.changes.length() == 0,
      }
    })

  // A conversation let go of (the launch has the command for the Mac then)
  // has no process of the daemon's that runs it, is still to start, or is
  // left from before a restart; for a launch that ended, no process of its
  // own. One open at the Mac has no process of the daemon's that runs it or
  // is still to start, nor one left from before a restart that the driver
  // is still to deal with (one it couldn't end may be the process at the Mac).
  // A conversation held by a leftover isn't free.
  val freeHasNoProcess: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      and {
        (L.owned and L.held == Released) implies and {
          not(ownProcess(st, l)),
          L.state == Bound implies noProcess(st, L.session),
        },
        (L.owned and L.held == Mac) implies and {
          not(ownDaemonProcess(st, l)), not(L.leftoverDue),
          L.state == Bound implies and {
            st.live.get(L.session) == 0, not(leftoverDueOf(st, L.session)),
            LAUNCHES.forall(k => not(st.launches.get(k).session == L.session and st.launches.get(k).starting)),
          },
        },
      }
    })

  // A conversation is shown `released` (its launch, bound or ended, while
  // the session shows it, is held `released` and not `unscanned`) only once
  // the daemon has read the session records since its last restart, and
  // never while it last saw the conversation open at the Mac: End and rc off
  // keep it the Mac's, so does letting go of a process for any reason, and
  // after a restart it is `releasing` until the watcher has looked.
  pure def shownReleased(st: State, s: str): bool = {
    val l = placeOf(st, s)
    l > 0 and st.launches.get(l).held == Released and not(st.launches.get(l).unscanned)
  }
  val knownWriterNotReleased: bool =
    SESSIONS.forall(s => shownReleased(st, s) implies (st.looked.get(s) and not(st.seenOpen.get(s))))

  // A conversation held by a leftover has one the driver couldn't end, and
  // no process of the daemon's for it runs, is still to start, or is asked
  // for.
  val leftoverHeld: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      (L.owned and L.held == Leftover) implies and {
        leftoverStuck(st, L.session), L.latestRun == 0, not(ownDaemonProcess(st, l)),
        st.live.get(L.session) == 0,
      }
    })

  // A process left from before a restart is dealt with before any process
  // of the conversation starts, and none starts while it may run (one the
  // driver couldn't end has the conversation open): while the driver's step
  // is due, no process of the conversation is asked for (an instruction only
  // waits), and the step is due only for one that may run.
  val leftoverBeforeStart: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      and {
        L.leftoverDue implies L.leftover,
        L.leftoverDue implies LAUNCHES.forall(k => {
          val K = st.launches.get(k)
          K.session == L.session implies (not(K.starting) and K.latestRun == 0 and K.held != Daemon)
        }),
        L.leftover implies and {
          L.owned, st.live.get(L.session) == 0,
          LAUNCHES.forall(k => not(st.launches.get(k).session == L.session and k != l and st.launches.get(k).leftover)),
        },
      }
    })

  // Devices are told a conversation is free for the Mac (a release's
  // `released` result), and see the command
  // that continues it there (the session's attach hint, while it is shown
  // `released`), only while it is let go of, no process of the daemon's runs
  // it, is still to start, or is left from before a restart, and the daemon
  // has looked at the session records since its last restart and last saw
  // nothing open there: not while it is open at the Mac already (opening it
  // again would fork it), held by a leftover, or not looked at since a
  // restart.
  val macCommandOnlyWhenReleased: bool = and {
    st.freeTold.forall(p => p._2),
    SESSIONS.forall(s => shownReleased(st, s) implies {
      val l = placeOf(st, s)
      and {
        not(ownProcess(st, l)), ownedOf(st, s) == l implies freeKnown(st, s),
        st.looked.get(s), not(st.seenOpen.get(s)),
      }
    }),
  }

  // A conversation being let go of waits for a process that will end it: its
  // latest one runs, or is still to start (checked right before, it doesn't
  // start). Meanwhile it takes nothing: nothing queued but what waits for
  // the Mac, for a leftover, or for a terminal it is kept for, nothing waiting, nothing to let go of after
  // a turn, no settings change waiting for an answer, no approval; a turn the
  // process was interrupted in may still be stopping.
  val releasingEnds: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      val ss = sess(st, L.session)
      and {
        (L.owned and L.held == Releasing) implies
          ((L.latestRun > 0 and st.live.get(L.session) == L.latestRun) or L.starting
           or (L.latestRun == 0 and leftoverDueOf(st, L.session))),
        (L.state == Bound and L.owned and L.held == Releasing) implies and {
          L.releasingTo == Released or L.releasingTo == Mac,
          ss.turn == Idle or ss.turn == Stopping, not(pendingAppr(st, L.session)), not(ss.stopRequested),
          ss.queue.length() == 0 or L.releasingTo == Mac or (L.latestRun == 0 and leftoverDueOf(st, L.session))
            or st.reserved.get(L.session) > 0,
          not(ss.stopWaiting),
          not(L.macOpen), not(L.releaseAfterTurn), L.changes.length() == 0,
        },
      }
    })

  // The daemon keeps a process it is to let go of (the conversation opened
  // at the Mac, session.release) only for the turn under way in it, which
  // takes no instruction, or for an instruction offered to it, whose claim
  // starts that turn or fails (the driver then lets the process go as it
  // waits again); and one it lets go of after the turn has nothing queued.
  val lettingGoOnlyMidTurn: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      val ss = sess(st, L.session)
      (L.state == Bound and L.owned) implies and {
        (L.macOpen or L.releaseAfterTurn) implies
          ((daemonRuns(st, L.session) and ss.turn != Idle and not(ss.stopWaiting))
           or claimDue(st, L.session) or rewaitDue(st, L.session)),
        L.releaseAfterTurn implies ss.queue.length() == 0,
      }
    })

  // The daemon's process, idle, waits for the next instruction: what is
  // queued for it is delivered without a wake. It is never left without a
  // waiter: a driver whose claim failed is still to wait again.
  val daemonIdleWaits: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      val ss = sess(st, L.session)
      (L.state == Bound and L.owned and daemonRuns(st, L.session) and ss.turn == Idle)
        implies (ss.stopWaiting or rewaitDue(st, L.session))
    })

  // The settings a launch shows are the ones its agent took last, except
  // while they change: a Claude process with changes not yet answered (one
  // with none runs with the settings shown). A Codex launch's are those its
  // next turn names.
  val settingsRollback: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      (L.claude and L.state == Bound and L.owned and daemonRuns(st, L.session) and L.changes.length() == 0)
        implies L.settings == L.taken
    })

  // The terminal a conversation was handed to and the daemon never write it
  // at once: while the agent that `denrei resume` runs in its place is up
  // (its session record written or not), no process of the daemon's runs
  // the conversation. (For a hand-off kept for the process that asked for
  // it, and not across a daemon restart, which forgets hand-offs.)
  val handedAlone: bool =
    SESSIONS.forall(s => (st.handTerm.get(s) >= 2 and st.handKind.get(s) == 1 and st.handAt.get(s) == st.restarts)
                         implies st.live.get(s) == 0)

  // No instruction starts a turn of the daemon's process while the
  // conversation is known open at the Mac (`macOpen`): an offer standing
  // when it was opened there isn't claimed.
  val noTurnAtMac: bool = not(st.events.contains("deliveredAtMac"))

  // No instruction is given to a process of the daemon's that doesn't know
  // what was said at the Mac before: the conversation would split.
  val knowsWhatTheMacSaid: bool = not(st.events.contains("deliveredMissing"))

  // What runs in a terminal at the Mac is stopped only when a device asks for
  // that.
  val stopsAtMacOnlyWhenAsked: bool = st.closed.forall(c => c._1 implies c._2)

  // A terminal at the Mac waits to be closed only for a device still paired.
  val closesOnlyForPaired: bool =
    SESSIONS.forall(s => st.closeWhenIdle.get(s) == "" or authorized(st, st.closeWhenIdle.get(s)))

  // Every invariant 03 lists, and those of launched sessions.
  // A Codex launch being ended is still bound, its session connected, with
  // nothing queued: it isn't shown as ended while its agent may run on.
  val endingStaysBound: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      L.ending implies and {
        L.state == Bound, not(L.claude), codexOf(st, L.session) == l,
        sess(st, L.session).queue == List(),
      }
    })

  val allInvariants: bool = and {
    atMostOnceEffect, onlyPairedDevices, toolsRequireAuthorizedApproval,
    awaitingIffPending, singleDecision, promptsNotDuplicated, queueCurrentEpoch,
    noQueuedAfterStop, revokedLeavesNothingQueued, unsyncedInert, closedSessionsInert,
    deviceOpenOnlyWhileOn, launchLimit, launchedPromptOnlyWhenBound, attachedNotFromDevice,
    ownedConnected, releasedInert, freeHasNoProcess, leftoverHeld, leftoverBeforeStart, macCommandOnlyWhenReleased,
    knownWriterNotReleased,
    releasingEnds,
    lettingGoOnlyMidTurn, daemonIdleWaits, settingsRollback, handedAlone, noTurnAtMac, knowsWhatTheMacSaid,
    stopsAtMacOnlyWhenAsked, closesOnlyForPaired, endingStaysBound,
  }

  // ---------------------------------------------------------------------------
  // Witnesses: situations a run should reach, so that the invariants above are
  // not checked only vacuously. `quint run --witnesses=...` counts the runs
  // that reach each.
  // ---------------------------------------------------------------------------

  val reachDelivered: bool = st.deliverCount.keys().size() > 0
  // A device's allow applied (the hook answers allow), and a tool run after one.
  val reachDeviceAllow: bool =
    st.approvals.keys().exists(n => st.approvals.get(n).answer == "allow" and st.approvals.get(n).by != "pc")
  val reachDeviceAllowRan: bool =
    st.approvals.keys().exists(n => st.approvals.get(n).ran and st.approvals.get(n).by != "pc")
  val reachPcAllow: bool =
    st.approvals.keys().exists(n => st.approvals.get(n).ran and st.approvals.get(n).by == "pc")
  val reachPcDeny: bool =
    st.approvals.keys().exists(n => st.approvals.get(n).state == DecidedAtPc)
  val reachStopApplied: bool = SESSIONS.exists(s => st.stopsApplied.get(s).exists(p => p._7))
  val reachStopRequested: bool = SESSIONS.exists(s => sess(st, s).stopRequested)
  val reachLaunchBound: bool = LAUNCHES.exists(l => st.launches.get(l).everBound)
  // A launch bound a session that already had an epoch: a resumed conversation.
  val reachResumeBound: bool =
    LAUNCHES.exists(l => st.launches.get(l).everBound and st.launches.get(l).boundEpoch > 1)
  val reachLaunchPromptDelivered: bool =
    st.instrs.keys().exists(id => st.instrs.get(id).launch > 0 and st.instrs.get(id).state == Delivered)
  val reachLimit: bool = countingLaunches(st) >= MAX_LAUNCHED
  val reachStoppingUnsynced: bool =
    SESSIONS.exists(s => sess(st, s).status == Active and not(sess(st, s).synced) and sess(st, s).turn == Stopping)
  // A command that had an effect arrives again.
  val reachRetryAfterEffect: bool =
    st.effects.keys().exists(id => DEVICES.exists(d =>
      st.channel.get(d).foldl(false, (f, c) => f or c.id == id)))
  val reachUnknownDelivery: bool =
    st.instrs.keys().exists(id => st.instrs.get(id).state == Unknown)
  // An instruction accepted from a device that was revoked before it was
  // delivered: revocation discards what is queued, so this should not happen.
  val reachDeliveredFromRevoked: bool =
    st.instrs.keys().exists(id => st.instrs.get(id).state == Delivered and st.instrs.get(id).revokedBefore)
  // An instruction refused as `stopped`.
  val reachStoppedRefusal: bool = st.stoppedRefusals > 0
  // An instruction queued that its device sent before a stop that took effect,
  // with the same sent_at (the device's clock didn't move between the two):
  // sent_at can't tell them apart. Not a violation of noQueuedAfterStop as 03
  // words it; it shows what equal send times allow.
  val reachSameTimeOvertake: bool =
    SESSIONS.exists(s => sess(st, s).queue.foldl(false, (f, id) => {
      val i = st.instrs.get(id)
      f or st.stopsApplied.get(s).exists(p => p._1 == i.device and p._2 > i.devSeq and p._6 == i.devAt
                                               and not(p._5.contains(id)))
    }))
  // A session made again with an id after the earlier one was purged.
  val reachRecreated: bool =
    SESSIONS.exists(s => sess(st, s).status == Active and sess(st, s).incarnation >= 2)
  // A Claude conversation let go of: idle, by session.release (at once, after
  // its turn, interrupting it), opened at the Mac (idle, after its turn), its
  // process ended by itself.
  val reachReleasedIdle: bool = st.letGoBy.contains("idle")
  val reachRelease: bool = st.letGoBy.contains("release")
  val reachReleaseAfterTurn: bool = st.letGoBy.contains("afterTurn")
  val reachReleaseInterrupt: bool = st.letGoBy.contains("interrupt")
  val reachAtMac: bool = st.letGoBy.contains("mac")
  val reachMacAfterTurn: bool = st.letGoBy.contains("macAfterTurn")
  val reachOwnedExit: bool = st.letGoBy.contains("exit")
  // The daemon's processes: an instruction while one was being let go of; a
  // conversation let go of once its process exited, and one that went to the
  // Mac meanwhile; instructions queued while it was open at the Mac, and the
  // process they started once it was closed there; an older
  // run's exit while the next one waited; a start refused as the conversation
  // was open at the Mac; the process of a launch that ended exiting; a daemon
  // restart while one was being let go of.
  val reachStartWhileReleasing: bool = st.events.contains("startWhileReleasing")
  val reachReleasingExit: bool = st.events.contains("releasingExit")
  val reachReleasedToMac: bool = st.events.contains("releasedToMac")
  val reachQueuedAtMac: bool = st.events.contains("queuedAtMac")
  val reachStartAfterMac: bool = st.events.contains("startAfterMac")
  // After a restart: a release before the watcher looked (`releasing`), the
  // watcher's first look, and one that showed the conversation `released`.
  val reachReleaseUnscanned: bool = st.events.contains("releaseUnscanned")
  val reachScanned: bool = st.events.contains("scanned")
  val reachScanReleased: bool = st.events.contains("scanReleased")
  // A read of the records right before showing `released`: they couldn't be
  // read, or another process had the conversation open.
  val reachUnreadable: bool = st.events.contains("unreadable")
  val reachFoundOpen: bool = st.events.contains("foundOpen")
  // The check right before a start couldn't read the records: nothing started.
  val reachStartUnreadable: bool = st.events.contains("startUnreadable")
  val reachStaleExit: bool = st.events.contains("staleExit")
  val reachOpenElsewhere: bool = st.events.contains("openElsewhere")
  val reachEndedExit: bool = st.events.contains("endedExit")
  val reachRestartReleasing: bool = st.events.contains("restartReleasing")
  // The process of a launch that ended exited and its conversation is free;
  // a killed daemon left a process, which the driver ended (or found gone),
  // or couldn't end; an instruction came while one was still to be ended; a
  // claim failed, and its driver waited again.
  val reachEndedFree: bool = st.events.contains("endedFree")
  val reachLeftover: bool = st.events.contains("leftover")
  val reachLeftoverGone: bool = st.events.contains("leftoverGone")
  val reachLeftoverStays: bool = st.events.contains("leftoverStays")
  val reachLeftoverGoneLater: bool = st.events.contains("leftoverGoneLater")
  val reachQueuedForLeftover: bool = st.events.contains("queuedForLeftover")
  val reachStartAfterLeftover: bool = st.events.contains("startAfterLeftover")
  // A launch that ended while its conversation was open at the Mac.
  val reachEndedAtMac: bool = LAUNCHES.exists(l => st.launches.get(l).state == Ended and st.launches.get(l).held == Mac)
  val reachClaimFailed: bool = st.events.contains("claimFailed")
  val reachClaimAtMac: bool = st.events.contains("claimAtMac")
  // The Mac found with the conversation right before a write; a process
  // replaced since it missed what was said there; answers on both sides at
  // once.
  val reachMacAtWrite: bool = st.letGoBy.contains("macAtWrite")
  val reachMissed: bool = st.letGoBy.contains("missed")
  val reachSplit: bool = st.events.contains("split")
  // A terminal closed for a device to go on; one that worked.
  val reachTookOver: bool = st.events.contains("tookOver")
  val reachStoppedAtMac: bool = st.closed.exists(c => c._1)
  val reachHandedOff: bool = st.events.contains("handedOff")
  val reachHandedRegistered: bool = st.events.contains("handedRegistered")
  val reachQueuedForHandoff: bool = st.events.contains("queuedForHandoff")
  val reachHandoffTakenUp: bool = st.events.contains("handoffTakenUp")
  val reachStartRefused: bool = st.events.contains("startRefused")
  val reachHandoffTaken: bool = st.events.contains("handoffTaken")
  val reachRewaited: bool = st.events.contains("rewaited")
  // A turn of the daemon's process interrupted by a daemon restart.
  val reachTurnInterrupted: bool = st.notices.exists(n => n._2 == "turn.stopped")
  // An instruction delivered by a process started again for it.
  val reachDeliveredAfterRelease: bool =
    st.instrs.keys().exists(id => st.instrs.get(id).state == Delivered and st.instrs.get(id).process >= 2)
  // A Claude process took new settings during a turn; one refused them.
  val reachClaudeSettingsMidTurn: bool = LAUNCHES.exists(l => st.launches.get(l).midTurn)
  val reachClaudeSettingsRefused: bool = st.notices.exists(n => n._2 == "launch.settings_failed")
  // A Codex launch being ended; one whose End was confirmed, and one whose
  // wasn't.
  val reachCodexEnding: bool = LAUNCHES.exists(l => st.launches.get(l).ending)
  val reachCodexEnded: bool = st.events.contains("codexEnded")
  val reachCodexEndFailed: bool = st.notices.exists(n => n._2 == "launch.stop_failed")
  // A Codex turn took new settings; a Codex launch shows settings its next
  // turn is still to take.
  val reachCodexSettingsTaken: bool =
    LAUNCHES.exists(l => not(st.launches.get(l).claude) and st.launches.get(l).taken != 0)
  val reachCodexSettingsAhead: bool =
    LAUNCHES.exists(l => not(st.launches.get(l).claude) and st.launches.get(l).state == Bound
      and st.launches.get(l).settings != st.launches.get(l).taken)
}
