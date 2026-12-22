// -*- mode: Bluespec; -*-
//
// Session lifecycle of the denrei daemon, as specified in
// docs/spec/03-session-lifecycle.md, with the parts of 02-agent-adapters
// (hooks, launching, launch settings) and 05-protocol (commands, approvals, sealed messages)
// that the lifecycle depends on.
//
// The model follows the spec text, not the implementation. State and action
// names match the ones 03 uses (Active, Idle, Running, AwaitingApproval,
// Stopping, rcOn, rcOff, handle(Prompt), launchBind, ...). Every invariant
// listed in 03 under "Invariants (checked by the model)" is a named `val`
// below; so are four of launch settings (02, Settings), and `allInvariants`
// is the conjunction of them all.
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
  // Held: the prompt of a launch, kept with it until it is bound (and, for a
  // Claude launch bound before `claude --bg` answered, until it is confirmed).
  type InstrState = Held | Queued | Delivered | Discarded | Unknown
  type LaunchState = Unused | Starting | Bound | Failed | Cancelled | Ended
  type Op = Prompt | Stop | Decide | RcOff | End | Close | LaunchStart | Settings
  // A Claude launch restarting with new settings: `claude stop` not yet done,
  // or done (the process is stopped) and `claude --bg --resume` under way.
  type RestartPhase = NoRestart | BeforeStop | AfterStop

  type Session = {
    status: Status,
    incarnation: int,    // how many times a session was made with this id
    rc: bool,
    epoch: int,          // rc_epoch
    epochStart: int,     // when the current epoch began
    synced: bool,
    awaitingConfirm: bool, // bound by a launch not yet confirmed: refused as unsynced
    turn: Turn,
    gen: int,            // turn_gen
    stopWaiting: bool,   // the Stop hook waits for a device
    stopRequested: bool, // stop_requested: waits for the PC's decision, then for the next tool
    queue: List[int],    // instruction ids (= command ids), in arrival order
    appr: int,           // the latest approval of the session, 0 for none
    checkTurn: bool,     // a launch's check turn: no tools, not mirrored
    launch: int,         // the launch the session is bound to, 0 for none
    pcTurnAt: int,       // when the latest turn started at the PC
    connectedBy: str,    // "pc" or "launch": how the current rc on came about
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
    restart: int,        // ghost: the restart of its session's launch in flight when it was queued, 0 for none
    restartsAt: int,     // ghost: daemon restarts before it was queued
    queuedAt: int,       // ghost: when it was queued
  }

  type Launch = {
    state: LaunchState,
    session: str,
    device: str,
    requestOk: bool,     // asked for by a paired, non-revoked device
    everBound: bool,
    confirmed: bool,     // the session is the one the launch started (Claude: by its short id)
    boundEpoch: int,
    prompt: int,         // the instruction id of its prompt
    claude: bool,        // the agent: Claude Code, or else Codex
    // launch.settings (02, Settings)
    settings: int,       // the settings stored with the launch and shown
    prev: int,           // Codex: the settings it had (prev_settings), a failed settings wake's fallback
    pending: bool,       // Codex: settings still to apply, which the next wake carries
    settingsWake: bool,  // Codex: a settings wake whose marker is still taken (its turn not started)
    settingsExec: bool,  // Codex: the settings wake's `exec` runs (until it exits)
    settingsGen: int,    // Codex: the turn the settings wake started
    restart: RestartPhase, // Claude: restarting with new settings, or woken
    wake: bool,          // Claude: the restart in flight is a wake (its own settings; stored once its stop runs)
    restartGen: int,     // Claude: the session's turn generation when the restart began
    wakeLeft: bool,      // Claude: a wake whose stop ran, and whose check turn hadn't ended, was under way at a daemon restart
    leftId: int,         // ghost: the restart that wake was
    restartTo: int,      // Claude: the settings it restarts with
    restartId: int,      // ghost: the restart in flight (from 1)
    restartEpoch: int,   // the session's rc epoch at launch.settings
    restartInc: int,     // the session's incarnation at launch.settings
    rebound: bool,       // bound back after a restart (its check turn's SessionEnd is the old process's)
    taken: int,          // ghost: the settings the agent last took (the process's, the thread's)
    rebindOk: bool,      // ghost: every rebind was to the session, epoch and incarnation restarted
    lostEpoch: int,      // ghost: the epoch of a restart that failed past the stop (or withdrawn), 0 for none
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
    nextRestart: int,
    // How each Claude restart ended: "rebound", "kept" (it failed before the
    // stop, or the daemon restarted before it: the old process runs on),
    // "failed" (past the stop, or the daemon restarted past it: rc off) or
    // "withdrawn" (rc off, rc on again, End or the session's end). Absent
    // while it is in flight.
    restartEnds: int -> str,
    deliveredDuringRestart: Set[int], // instructions delivered while their session's launch restarted
    rollbackTo: Set[int],             // the settings failed Codex settings wakes went back to
    wakes: Set[int],                  // ghost: the restarts that were Claude wakes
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
    awaitingConfirm: false, turn: Idle, gen: 0, stopWaiting: false, stopRequested: false,
    queue: List(), appr: 0, checkTurn: false, launch: 0, pcTurnAt: 0,
    connectedBy: "none",
  }

  pure val UNUSED_LAUNCH: Launch = {
    state: Unused, session: "", device: "", requestOk: false,
    everBound: false, confirmed: false, boundEpoch: 0, prompt: 0,
    claude: true, settings: 0, prev: 0, pending: false, settingsWake: false,
    settingsExec: false, settingsGen: 0,
    restart: NoRestart, wake: false, restartGen: 0, wakeLeft: false, leftId: 0, restartTo: 0, restartId: 0,
    restartEpoch: 0, restartInc: 0, rebound: false, taken: 0, rebindOk: true, lostEpoch: 0,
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
  // session (and not while a launch's bind waits for its confirmation).
  pure def ready(ss: Session): bool = ss.synced and not(ss.awaitingConfirm)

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

  // Session s's launch is restarting with new settings (Claude): nothing is
  // delivered to it meanwhile.
  pure def restarting(st: State, s: str): bool = {
    val l = launchOf(st, s)
    l > 0 and st.launches.get(l).restart != NoRestart
  }

  // A SessionEnd of session s is the one of its process stopped for a restart:
  // while restarting once its stop ran (before that, the session really ended),
  // until the check turn after the rebind ends, and after a daemon restart
  // during a wake whose stop ran, until the session re-syncs.
  pure def endOfRestarted(st: State, s: str): bool = {
    val l = launchOf(st, s)
    l > 0 and (st.launches.get(l).restart == AfterStop
               or (st.launches.get(l).rebound and sess(st, s).checkTurn)
               or (st.launches.get(l).wakeLeft and not(sess(st, s).synced)))
  }

  // rc off (and rc on again) withdraws a restart (what it resumed is stopped;
  // the model has no processes) and a settings wake's marker (no longer
  // taken; its `exec` exits in its own time). Codex's settings still to apply
  // stay so.
  pure def withdrawSettings(st: State, s: str): State = {
    val l = launchOf(st, s)
    if (l == 0) st
    else {
      val L = st.launches.get(l)
      val inFlight = L.restart != NoRestart
      { ...st,
        launches: st.launches.set(l, { ...L, restart: NoRestart, settingsWake: false, wakeLeft: false,
                                       lostEpoch: if (inFlight) L.restartEpoch else L.lostEpoch }),
        restartEnds: if (inFlight) st.restartEnds.put(L.restartId, "withdrawn") else st.restartEnds }
    }
  }

  // Codex: the settings wake's `exec` runs for session s. Its hooks are an
  // exec's: its Stop returns at once and its SessionEnd closes nothing.
  pure def execRunning(st: State, s: str): bool = {
    val l = launchOf(st, s)
    l > 0 and st.launches.get(l).settingsExec
  }

  // Whether a Stop hook of session s waits for a device.
  pure def stopWaits(st: State, s: str): bool = sess(st, s).rc and not(execRunning(st, s))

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

  // rcOff: discard queued instructions, close approvals on devices (they stay
  // pending at the PC), release a waiting Stop hook, withdraw a restart or a
  // settings wake.
  pure def doRcOff(st: State, s: str): State = {
    val st1 = withdrawSettings(closeOnDevices(discardQueue(st, s), s), s)
    setS(st1, s, { ...sess(st1, s), rc: false, stopWaiting: false })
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
    if (otherwiseOk and stopped) { ...st, stoppedRefusals: st.stoppedRefusals + 1 }
    else if (not(otherwiseOk and ss.queue.length() < QUEUE_LIMIT)) st
    else {
      val i: Instr = {
        session: c.session, epoch: ss.epoch, state: Queued, device: c.device,
        devSeq: c.devSeq, devAt: c.devAt, reply: c.afterAt != -1, viaSealed: viaSealed, launch: 0, gen: 0,
        acked: false, revokedBefore: false,
        openStops: st.windows.fold(Set(), (acc, w) => acc.union(Set(w._1))),
        restart: if (restarting(st, c.session)) st.launches.get(launchOf(st, c.session)).restartId else 0,
        restartsAt: st.restarts, queuedAt: st.now,
      }
      val st1 = { ...st, instrs: st.instrs.put(c.id, i), queuedCount: inc(st.queuedCount, c.id) }
      recordEffect(setS(st1, c.session, { ...ss, queue: ss.queue.append(c.id) }), c)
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
  // (`checkOk`); otherwise the request is handed back to the PC.
  pure def handleDecide(st: State, c: Cmd, checkOk: bool): State = {
    val ss = sess(st, c.session)
    val ok = ss.status == Active and ss.rc and ready(ss) and inEpoch(ss, c)
      and c.n > 0 and c.n == ss.appr
      and openOnDevices(st, c.session)
      and (c.digest == st.approvals.get(c.n).digest or (c.digest == -1 and not(c.sealed)))
    val a = st.approvals.get(c.n)
    if (not(ok)) st
    else if (c.allow and not(checkOk))
      recordEffect({ ...st, approvals: st.approvals.set(c.n, { ...a, deviceOpen: false }) }, c)
    else {
      val a2 = { ...a,
        state: if (c.allow) Allowed else Denied, deviceOpen: false,
        by: c.device, byAuthorized: authorized(st, c.device),
        answer: if (c.allow) "allow" else "deny", decisions: a.decisions + 1 }
      val st1 = setS({ ...st, approvals: st.approvals.set(c.n, a2) }, c.session, { ...ss, turn: Running })
      recordEffect(ackTurn(st1, c.session), c)
    }
  }

  pure def handleRcOff(st: State, c: Cmd): State = {
    val ss = sess(st, c.session)
    if (ss.status == Active and ss.rc and inEpoch(ss, c)) recordEffect(doRcOff(st, c.session), c)
    else st
  }

  // End (session.end): launched sessions only, by launch or by session. A
  // starting launch is cancelled. A bound one is stopped, set rc off, and its
  // agent process stopped (which later shows as SessionEnd or a confirmed
  // stop); one bound but not confirmed is cancelled: its session only leaves
  // it and goes rc off, and its turn isn't stopped.
  pure def handleEnd(st: State, c: Cmd): State = {
    val bySession = c.launch == 0
    val l = if (bySession) sess(st, c.session).launch else c.launch
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    if (l == 0 or (L.state == Bound and not(inEpoch(sess(st, L.session), c)))) st
    else if (L.state == Starting) {
      val st1 = { ...st, launches: st.launches.set(l, { ...L, state: Cancelled }) }
      recordEffect(setInstr(st1, L.prompt, i => { ...i, state: Discarded }), c)
    } else if (L.state == Bound and not(L.confirmed)) {
      val s = L.session
      val st1 = setInstr({ ...st, launches: st.launches.set(l, { ...L, state: Cancelled }) },
                         L.prompt, i => { ...i, state: Discarded })
      val st2 = if (sess(st1, s).status == Active) doRcOff(st1, s) else st1
      recordEffect(setS(st2, s, { ...sess(st2, s), launch: 0, awaitingConfirm: false }), c)
    } else if (L.state == Bound) {
      val s = L.session
      // (rc off withdraws a restart or settings wake of the launch first)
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
      val st1 = withdrawSettings(expireApprovals(markUnknown(discardQueue(st, s), s), s), s)
      recordEffect(setS(st1, s, { ...sess(st1, s),
        status: Closed, turn: Idle, stopWaiting: false, checkTurn: false, awaitingConfirm: false }), c)
    } else st
  }

  pure def handleLaunchStart(st: State, c: Cmd): State = {
    val count = countingLaunches(st)
    val free = LAUNCHES.filter(l => st.launches.get(l).state == Unused)
    if (count >= MAX_LAUNCHED or free.size() == 0) st
    else {
      val l = free.fold(100, (m, x) => if (x < m) x else m)
      val L: Launch = {
        ...UNUSED_LAUNCH, state: Starting, device: c.device,
        requestOk: authorized(st, c.device), prompt: c.id, claude: c.claude,
      }
      val i: Instr = {
        session: "", epoch: 0, state: Held, device: c.device, devSeq: c.devSeq, devAt: c.devAt,
        reply: false, viaSealed: false, launch: l, gen: 0, acked: false, revokedBefore: false,
        openStops: Set(), restart: 0, restartsAt: st.restarts, queuedAt: st.now,
      }
      recordEffect({ ...st,
        launches: st.launches.set(l, L),
        instrs: st.instrs.put(c.id, i),
        launchStartCounts: st.launchStartCounts.union(Set(count)) }, c)
    }
  }

  // launch.settings (02, Settings): for a bound launch whose session is
  // connected, synced and idle (no turn, approval or stop under way, no
  // instruction being delivered, no wake or restart in flight; otherwise
  // `busy`). The same settings again change nothing.
  // - Claude: a restart. The launch is restarting; the settings change once
  //   the resumed session is bound back.
  // - Codex: the launch shows the new settings at once, still to apply, and a
  //   waiting Stop hook is released, so that the next instruction starts a
  //   turn, which a settings wake runs. A failure goes back to the settings
  //   Codex took last: `prev` keeps them while settings are still to apply.
  pure def handleSettings(st: State, c: Cmd): State = {
    val ss = sess(st, c.session)
    val l = launchOf(st, c.session)
    val L = getOr(st.launches, l, UNUSED_LAUNCH)
    val live = l > 0 and L.state == Bound and ss.status == Active and ss.rc and ready(ss) and inEpoch(ss, c)
    val unchanged = c.settings == L.settings and L.restart == NoRestart
    val busy = L.restart != NoRestart or ss.turn != Idle or ss.stopRequested or pendingAppr(st, c.session)
      or (ss.stopWaiting and ss.queue.length() > 0) or L.settingsWake or L.settingsExec
    if (not(live) or unchanged or busy) st
    else if (L.claude) {
      if (not(L.confirmed)) st  // no short id yet: unsynced
      else recordEffect({ ...st,
        // what is queued already is held by the restart too
        instrs: ss.queue.foldl(st.instrs, (m, id) =>
          if (m.get(id).restart == 0) m.set(id, { ...m.get(id), restart: st.nextRestart }) else m),
        nextRestart: st.nextRestart + 1,
        launches: st.launches.set(l, { ...L, restart: BeforeStop, wake: false, restartGen: ss.gen, restartTo: c.settings,
          restartId: st.nextRestart, restartEpoch: ss.epoch, restartInc: ss.incarnation }) }, c)
    } else {
      val st1 = { ...st, launches: st.launches.set(l, { ...L,
        prev: if (L.pending) L.prev else L.settings, settings: c.settings, pending: true }) }
      recordEffect(setS(st1, c.session, { ...ss, stopWaiting: false }), c)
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
      else handleLaunchStart(st1, c)
    }

  // ---------------------------------------------------------------------------
  // Devices and the network
  // ---------------------------------------------------------------------------

  // What a device puts in a command, from what it has seen. -1 leaves an
  // optional field out.
  type View = {
    session: str, launch: int, epoch: int, afterAt: int, gen: int,
    n: int, digest: int, allow: bool, claude: bool, settings: int,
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
    }
    val base = { ...st, nextCmd: st.nextCmd + 1, devSeq: st.devSeq.set(d, c.devSeq),
                 devClock: st.devClock.set(d, c.devAt) }
    all {
      st.nextCmd <= MAX_CMDS,
      if (sealed) all {
        // Launch commands (launch.settings too), rc off and End are channel only, and a sealed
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
    val live = LAUNCHES.filter(x => Set(Starting, Bound).contains(st.launches.get(x).state))
    // session.close is for a session that is rc off.
    nondet s = (if (on.size() > 0 and op != Close) on else SESSIONS).oneOf()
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
    // The agent of a launch.start and the settings of a launch.settings reuse
    // choices made above (only approval.decide reads `allow`): nondets of
    // their own make the random runs several times slower.
    val claude = allow
    val settings = advance + 1
    sendAt(d, op, sealed,
      if (upToDate) { session: s, launch: l, epoch: ss.epoch, afterAt: st.now, gen: ss.gen,
                      n: ss.appr, digest: digestOf(ss.appr), allow: allow, claude: claude, settings: settings }
      else { session: s, launch: l, epoch: epoch, afterAt: afterAt,
             gen: gen, n: n, digest: digest, allow: allow, claude: claude, settings: settings },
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
  // session are discarded, its starting launches cancelled (what they started
  // is stopped), and a bound launch of its whose first prompt isn't queued yet
  // loses it. Sessions it launched that are bound stay as they are, and what it had delivered or
  // decided stands. (Its sealed results kept for its next channel are deleted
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
      // bound, but its first prompt not queued yet (a Claude launch not yet
      // confirmed): it loses the prompt
      else if (L.state == Bound and L.device == d and acc.instrs.get(L.prompt).state == Held)
        setInstr(acc, L.prompt, i => { ...i, state: Discarded })
      else acc
    })
    { ...st2, revoked: st.revoked.union(Set(d)),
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

  // rcOn: first or again (also while rc is on). A new epoch; the `on` comes
  // from the session's own hook, so the agent is known to be idle at the `on` and the session is
  // synced in the same transaction (03's transition table; its "unsynced ...
  // after rc on from off" lasts no longer than that). Its one-line turn runs.
  // Approvals left from before expire, and an instruction whose delivery is
  // unknown is reported.
  action rcOn(s: str): bool = {
    val ss = sess(st, s)
    val t = st.now + 1
    // rc on again while on: the previous epoch's queue is discarded, and a
    // restart or settings wake of its launch withdrawn.
    val st0 = if (ss.status == Active and ss.rc) withdrawSettings(discardQueue(st, s), s) else st
    val st1 = expireApprovals(markUnknown({ ...st0, now: t }, s), s)
    all {
      st.now < MAX_TIME,
      PC_SESSIONS.contains(s) or ss.incarnation > 0,
      st' = setS(st1, s, { ...created(ss),
        status: Active, rc: true, epoch: ss.epoch + 1, epochStart: t, synced: true,
        awaitingConfirm: false, turn: Running, gen: ss.gen + 1, stopWaiting: false,
        stopRequested: false, queue: List(), checkTurn: false, pcTurnAt: t, connectedBy: "pc" }),
    }
  }

  // rcOff at the PC (also: a hook showing an unsafe mode turns rc off).
  action rcOffPc(s: str): bool = all {
    sess(st, s).status == Active,
    sess(st, s).rc,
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
      st' = setS(st2, s, { ...ss,
        synced: true, turn: Running, gen: ss.gen + 1, stopWaiting: false,
        stopRequested: false, queue: keep, checkTurn: false, pcTurnAt: t }),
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
      ss.turn == Running or ss.turn == Stopping or not(ss.synced),
      if (not(ss.synced) and ss.turn != Stopping)
        st' = setS(st, s, { ...ss, synced: true, turn: Running, gen: if (sameTurn) ss.gen else ss.gen + 1,
                            checkTurn: ss.checkTurn and sameTurn })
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
      a.gen == ss.gen, a.answer == "allow", not(a.ran),
      st' = ackTurn({ ...st, approvals: st.approvals.set(ss.appr, { ...a, ran: true }) }, s),
    }
  }

  // PermissionRequest: approval #n while rc is on and the session is synced.
  // It is open on devices unless it can only be answered at the PC (input too
  // large to show). Otherwise the terminal asks and nothing is recorded. A
  // check turn's tools are denied before they get here.
  action permissionRequest(s: str, open: bool): bool = {
    val ss = sess(st, s)
    val n = st.nextAppr
    val a: Approval = {
      session: s, gen: ss.gen, state: Pending, deviceOpen: open and not(ss.awaitingConfirm), digest: digestOf(n),
      by: "", byAuthorized: false, answer: "", decisions: 0, ran: false,
    }
    all {
      ss.status == Active, ss.rc, ss.synced, ss.turn == Running, not(ss.checkTurn),
      not(ss.stopRequested),
      st' = setS({ ...ackTurn(st, s), approvals: st.approvals.put(n, a), nextAppr: n + 1 }, s,
                 { ...ss, turn: AwaitingApproval, appr: n }),
    }
  }

  // approvalDeviceClose: timeout or a lost hook connection. The approval is
  // handed back to the PC, and device_open never becomes 1 again.
  action approvalDeviceClose(s: str): bool = all {
    openOnDevices(st, s),
    st' = closeOnDevices(st, s),
  }

  // terminalAllow: seen as the linked PostToolUse (the tool ran). A requested
  // stop takes effect at the next PreToolUse.
  action terminalAllow(s: str): bool = {
    val ss = sess(st, s)
    val a = st.approvals.get(ss.appr)
    all {
      ss.status == Active, ss.turn == AwaitingApproval,
      pendingAppr(st, s), not(a.deviceOpen),
      st' = setS({ ...st, approvals: st.approvals.set(ss.appr,
                     { ...a, state: Allowed, by: "pc", byAuthorized: true, answer: "allow",
                       decisions: a.decisions + 1, ran: true }) },
                 s, { ...ss, turn: Running }),
    }
  }

  // finishTurn: the Stop hook, which then waits for a device while rc is on;
  // or Codex's Interrupt (`interrupt`), which also closes an open approval and
  // leaves no Stop hook waiting.
  action finishTurn(s: str, interrupt: bool): bool = {
    val ss = sess(st, s)
    val st1 = expireApprovals(if (interrupt) st else ackTurn(st, s), s)
    all {
      ss.status == Active,
      ss.turn == Running or (interrupt and ss.turn == AwaitingApproval),
      st' = setS(st1, s, { ...ss,
        synced: true, turn: Idle, gen: if (ss.synced) ss.gen else ss.gen + 1,
        stopWaiting: stopWaits(st, s) and not(interrupt), stopRequested: false, checkTurn: false }),
    }
  }

  // resync to idle: a Stop hook is the first hook after an unsynced period.
  action resyncIdle(s: str, sameTurn: bool): bool = {
    val ss = sess(st, s)
    all {
      ss.status == Active, not(ss.synced), ss.turn != Stopping,
      st' = setS(st, s, { ...ss, synced: true, turn: Idle, checkTurn: false,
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
      st' = setS(if (interrupt) st else ackTurn(st, s), s, { ...ss,
        synced: true, turn: Idle, gen: if (ss.synced or sameTurn) ss.gen else ss.gen + 1,
        stopWaiting: stopWaits(st, s) and not(interrupt), stopRequested: false, checkTurn: false }),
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
      st' = setS(st1, s, { ...ss,
        synced: true, turn: if (running) Running else Idle, gen: ss.gen + 1,
        stopWaiting: stopWaits(st, s) and not(running), stopRequested: false, checkTurn: false }),
    }
  }

  // localTurnStart(device=true): the head of the queue is handed to the
  // waiting Stop hook and a device turn starts. Only while rc is on. The
  // handoff is one step: a revocation comes before it (the instruction is
  // discarded, 03: "one being handed to a Stop hook isn't delivered") or after
  // it (what was delivered stands). Nothing is delivered while the session's
  // launch restarts with new settings.
  action deliver(s: str): bool = {
    val ss = sess(st, s)
    all {
      ss.status == Active, ss.rc, ready(ss), ss.turn == Idle, ss.stopWaiting,
      ss.queue.length() > 0,
      not(restarting(st, s)),
      val id = ss.queue.head()
      val st1 = setInstr(st, id, i => { ...i, state: Delivered, gen: ss.gen + 1, acked: false,
                                        revokedBefore: st.revoked.contains(i.device) })
      st' = setS({ ...st1, deliverCount: inc(st1.deliverCount, id),
                   deliveredDuringRestart: if (restarting(st, s)) st1.deliveredDuringRestart.union(Set(id))
                                           else st1.deliveredDuringRestart }, s, { ...ss,
        turn: Running, gen: ss.gen + 1, stopWaiting: false, queue: ss.queue.tail() }),
    }
  }

  // The Stop hook's wait ends without an instruction (stopWait, Esc, Interrupt).
  action stopWaitEnds(s: str): bool = all {
    sess(st, s).stopWaiting,
    st' = setS(st, s, { ...sess(st, s), stopWaiting: false }),
  }

  // localSessionEnd: SessionEnd closes the session and sets rc off. The turn
  // counts as ended and pending approvals expire (a restart whose stop hadn't
  // run is withdrawn). While the session's launch restarts past its stop, and
  // until the check turn after its rebind ends, a SessionEnd is
  // the stopped process's and closes nothing; nor does one of a Codex settings
  // wake's `exec`; nor, after a daemon restart during a wake whose stop ran,
  // one before the session re-syncs. A launch still bound to the session ends
  // with it (its process ended), so it no longer keeps the conversation from a
  // resume; a prompt it still held is dropped, as at purge. A SessionEnd of a
  // session already closed (idleClose) only ends its bound launch.
  action localSessionEnd(s: str): bool = {
    val ss = sess(st, s)
    val L = getOr(st.launches, ss.launch, UNUSED_LAUNCH)
    val st0 = if (ss.launch > 0 and L.state == Bound)
      setInstr({ ...st, launches: st.launches.set(ss.launch, { ...L, state: Ended }) }, L.prompt,
               i => if (i.state == Held) { ...i, state: Discarded } else i)
      else st
    // rc goes off: a wake left from before a daemon restart is over.
    val st1 = withdrawSettings(expireApprovals(markUnknown(discardQueue(st0, s), s), s), s)
    any {
      all {
        ss.status == Active,
        not(endOfRestarted(st, s)),
        not(execRunning(st, s)),
        st' = setS(st1, s, { ...sess(st1, s),
          status: Closed, rc: false, turn: Idle, stopWaiting: false,
          stopRequested: false, checkTurn: false, awaitingConfirm: false }),
      },
      all {
        ss.status == Closed,
        ss.launch > 0 and L.state == Bound,
        st' = st0,
      },
    }
  }

  // idleClose: rc off and idle for offSessionCloseAfter, nothing in flight.
  action idleClose(s: str): bool = {
    val ss = sess(st, s)
    all {
      ss.status == Active, not(ss.rc), ss.turn == Idle, ss.queue.length() == 0,
      not(pendingAppr(st, s)), not(ss.stopRequested),
      st' = setS(st, s, { ...ss, status: Closed, stopWaiting: false, checkTurn: false, awaitingConfirm: false }),
    }
  }

  // Purge (outside the lifecycle proper): the closed session is deleted, with
  // the stops recorded for it. Its counters are kept, so a session made again with the id starts above them.
  // A bound launch ends with its session.
  action purge(s: str): bool = {
    val ss = sess(st, s)
    val L = getOr(st.launches, ss.launch, UNUSED_LAUNCH)
    val st1 = if (ss.launch > 0 and L.state == Bound)
      setInstr({ ...st, launches: st.launches.set(ss.launch, { ...L, state: Ended }) }, L.prompt,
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

  // launchBind: the marked first prompt of a starting launch, for a session
  // the daemon doesn't know yet, or (a launch that resumes a conversation) for
  // that conversation's session, closed or rc off with no other launch of it
  // starting or bound. The session is created, or opened again as by rc on
  // (instructions of unknown delivery reported, approvals expired), rc on in a
  // new epoch, and its check turn runs. The model lets any launch resume. (The
  // daemon also refuses a resume at launch.start while an earlier launch of the
  // conversation is still stopping what it started; the model has no agent
  // processes, so that guard isn't in it.) If the launch is known to have started this
  // session (`confirmed`), its prompt is queued as the first instruction.
  // Otherwise (Claude: before `claude --bg` printed the short id) the prompt
  // stays held and devices' commands are refused as for an unsynced session
  // until launchConfirm or launchMismatch.
  action launchBind(l: int, s: str, confirmed: bool): bool = {
    val L = st.launches.get(l)
    val ss = sess(st, s)
    val t = st.now + 1
    val e = ss.epoch + 1
    val st0 = expireApprovals(markUnknown(st, s), s)
    val st1 = if (confirmed)
      setInstr({ ...st0, now: t, queuedCount: inc(st0.queuedCount, L.prompt) }, L.prompt,
               i => { ...i, session: s, epoch: e, state: Queued })
      else setInstr({ ...st0, now: t }, L.prompt, i => { ...i, session: s, epoch: e })
    val otherLaunch = st.launches.keys().exists(k =>
      k != l and st.launches.get(k).session == s
        and (st.launches.get(k).state == Starting or st.launches.get(k).state == Bound))
    all {
      st.now < MAX_TIME,
      L.state == Starting,
      ss.status == NoSession or ss.status == Closed or (ss.status == Active and not(ss.rc)),
      not(otherLaunch),
      confirmed or L.claude,  // a Codex launch is known to have started its session
      st' = setS({ ...st1,
          launches: st1.launches.set(l, { ...L, state: Bound, session: s, everBound: true,
                                          confirmed: confirmed, boundEpoch: e }) }, s,
        { ...created(ss), status: Active, rc: true, epoch: e, epochStart: t, synced: true,
          awaitingConfirm: not(confirmed), turn: Running, gen: ss.gen + 1, stopWaiting: false,
          stopRequested: false, queue: if (confirmed) List(L.prompt) else List(), checkTurn: true,
          launch: l, connectedBy: "launch" }),
    }
  }

  // The short id shows the bound session is the one the launch started. Its
  // prompt is queued only in the rc epoch it was bound in.
  action launchConfirm(l: int): bool = {
    val L = st.launches.get(l)
    val ss = sess(st, L.session)
    val inBindEpoch = ss.status == Active and ss.rc and ss.epoch == L.boundEpoch
    val held = st.instrs.get(L.prompt).state == Held
    val st1 = if (inBindEpoch and held)
      setS(setInstr({ ...st, queuedCount: inc(st.queuedCount, L.prompt) }, L.prompt, i => { ...i, state: Queued }),
           L.session, { ...ss, queue: ss.queue.append(L.prompt), awaitingConfirm: false })
      else if (held) setS(setInstr(st, L.prompt, i => { ...i, state: Discarded }), L.session, { ...ss, awaitingConfirm: false })
      else setS(st, L.session, { ...ss, awaitingConfirm: false })
    all {
      L.state == Bound, not(L.confirmed),
      st' = { ...st1, launches: st1.launches.set(l, { ...L, confirmed: true }) },
    }
  }

  // It isn't the session started, or `--bg` failed: the session is set rc off
  // and the launch fails.
  action launchMismatch(l: int): bool = {
    val L = st.launches.get(l)
    val st1 = setInstr({ ...st, launches: st.launches.set(l, { ...L, state: Failed }) },
                       L.prompt, i => { ...i, state: Discarded })
    val st2 = if (sess(st1, L.session).status == Active) doRcOff(st1, L.session) else st1
    all {
      L.state == Bound, not(L.confirmed),
      st' = setS(st2, L.session, { ...sess(st2, L.session), awaitingConfirm: false, launch: 0 }),
    }
  }

  // launchFail: not bound within 2 minutes, the agent's command failed, or an
  // unsafe mode at binding. What was started is stopped; the prompt is dropped.
  action launchFail(l: int): bool = {
    val L = st.launches.get(l)
    all {
      L.state == Starting,
      st' = setInstr({ ...st, launches: st.launches.set(l, { ...L, state: Failed }) },
                     L.prompt, i => { ...i, state: Discarded }),
    }
  }

  // ---------------------------------------------------------------------------
  // Launch settings (02-agent-adapters, Settings)
  // ---------------------------------------------------------------------------

  // Claude: `claude stop` failed (after its retries). The session keeps running
  // with its previous settings, and what was queued meanwhile goes to its
  // waiting Stop hook (`deliver` is enabled again).
  action restartStopFails(l: int): bool = {
    val L = st.launches.get(l)
    all {
      L.restart == BeforeStop,
      st' = { ...st, launches: st.launches.set(l, { ...L, restart: NoRestart }),
                     restartEnds: st.restartEnds.put(L.restartId, "kept") },
    }
  }

  // Claude: `claude stop` ran, and `claude --bg --resume` runs next. (A Stop
  // hook that waited ends with the process: `stopWaitEnds`.) The daemon lets
  // the stop run only while what it began for still holds, with no turn since:
  // for new settings, the session idle; for a wake, the session still needing
  // it. (Whether the agent itself is idle, which `claude agents` tells right
  // before, isn't modeled.) Otherwise the restart ends before the stop
  // (restartStopFails), as when a hook or a stop of the turn withdraws a wake.
  action restartStopped(l: int): bool = {
    val L = st.launches.get(l)
    val ss = sess(st, L.session)
    all {
      L.restart == BeforeStop,
      ss.gen == L.restartGen,
      if (L.wake) wakeNeeded(st, l)
      else ss.turn == Idle and not(ss.stopRequested) and not(pendingAppr(st, L.session)),
      st' = { ...st, launches: st.launches.set(l, { ...L, restart: AfterStop }) },
    }
  }

  // Claude: the restart fails past the stop (`--bg` failed, the directory
  // changed, a copy was started, the resumed session was refused) or isn't
  // bound back within 2 minutes. The session is set rc off and what was
  // resumed is stopped. The 2 minutes count from launch.settings, so the
  // timeout may also come while `claude stop` still runs (`BeforeStop`).
  action restartFails(l: int): bool = {
    val L = st.launches.get(l)
    all {
      L.restart != NoRestart,
      sess(st, L.session).status == Active,
      val st1 = doRcOff(st, L.session)
      st' = { ...st1, restartEnds: st1.restartEnds.put(L.restartId, "failed") },
    }
  }

  // Claude: the resumed session's marked prompt, with the launch's new secret,
  // from the same session with rc on, binds it back: the same session, launch
  // and rc epoch. The launch takes the new settings. Its turn is a check turn
  // (no tools, not mirrored), like the bind turn; what was queued meanwhile
  // stays queued, for that turn's Stop. Approvals left expire and an
  // instruction whose delivery is unknown is reported.
  // After a daemon restart during a wake whose stop ran (`wakeLeft`), the
  // resumed session's marked prompt (with the stored secret) still binds it
  // back, also while a wake tried again hasn't let its stop run: its hook
  // withdraws that one (kept).
  action launchRebind(l: int): bool = {
    val L = st.launches.get(l)
    val s = L.session
    val ss = sess(st, s)
    val st1 = expireApprovals(markUnknown(st, s), s)
    val left = L.wakeLeft and L.restart != AfterStop and not(ss.synced)
    val same = launchOf(st, s) == l and ss.epoch == L.restartEpoch and ss.incarnation == L.restartInc
    val ends =
      if (not(left)) st1.restartEnds.put(L.restartId, "rebound")
      else if (L.restart == BeforeStop)
        st1.restartEnds.put(L.restartId, "kept").put(L.leftId, "reboundAfterRestart")
      else st1.restartEnds.put(L.leftId, "reboundAfterRestart")
    all {
      L.restart == AfterStop or left,
      L.state == Bound,
      ss.status == Active, ss.rc,
      st' = setS({ ...st1,
          restartEnds: ends,
          launches: st1.launches.set(l, { ...L, restart: NoRestart, settings: L.restartTo,
                                          taken: L.restartTo, rebound: true, wakeLeft: false,
                                          rebindOk: L.rebindOk and same }) }, s,
        { ...sess(st1, s), synced: true, turn: Running, gen: ss.gen + 1, stopWaiting: false,
          stopRequested: false, checkTurn: true }),
    }
  }

  // Claude: whether launch l's session needs a wake (02, Waking a Claude
  // session): a confirmed launch whose session is active with rc on, with no
  // Stop hook waiting and no stop under way, and either unsynced (after a
  // daemon restart) or idle with something queued.
  pure def wakeNeeded(st: State, l: int): bool = {
    val L = st.launches.get(l)
    val ss = sess(st, L.session)
    and {
      L.state == Bound, L.claude, L.confirmed, launchOf(st, L.session) == l,
      ss.status == Active, ss.rc, not(ss.stopWaiting), ss.turn != Stopping, not(ss.stopRequested),
      not(ss.synced) or (ss.turn == Idle and ss.queue.length() > 0),
    }
  }

  // Claude: a wake, for an instruction from a device, while the session needs
  // one and no restart is under way. The instruction that asks for it isn't
  // modeled: the wake may come whenever this holds. It goes on as a restart
  // with new settings (restartStopFails, restartStopped, restartFails,
  // launchRebind): its stop runs only while the session still needs it and no
  // turn started since (restartStopped); the rebind's check turn re-syncs the
  // session; what is queued is held by it as by a restart. A wake left by a
  // daemon restart (`wakeLeft`) stays so until the session is bound back or
  // re-syncs: what it resumed may still bind back.
  action claudeWake(l: int): bool = {
    val L = st.launches.get(l)
    val s = L.session
    val ss = sess(st, s)
    all {
      L.restart == NoRestart,
      wakeNeeded(st, l),
      st' = { ...st,
        instrs: ss.queue.foldl(st.instrs, (m, id) =>
          if (m.get(id).restart == 0) m.set(id, { ...m.get(id), restart: st.nextRestart }) else m),
        nextRestart: st.nextRestart + 1,
        wakes: st.wakes.union(Set(st.nextRestart)),
        launches: st.launches.set(l, { ...L, restart: BeforeStop, wake: true, restartGen: ss.gen,
          restartTo: L.settings,
          restartId: st.nextRestart, restartEpoch: ss.epoch, restartInc: ss.incarnation }) },
    }
  }

  // Codex: a wake carrying the settings still to apply (a settings wake, by
  // `codex exec resume`), sent for an instruction while no Stop hook waits, or
  // to re-sync after a daemon restart. The model lets it come whenever the
  // session is idle with rc on and no Stop hook waiting. Its marker is taken
  // and its `exec` runs.
  action codexSettingsWake(l: int): bool = {
    val L = st.launches.get(l)
    val ss = sess(st, L.session)
    all {
      L.state == Bound, not(L.claude), L.pending, not(L.settingsWake), not(L.settingsExec),
      launchOf(st, L.session) == l,
      ss.status == Active, ss.rc, ss.turn == Idle, not(ss.stopWaiting),
      st' = { ...st, launches: st.launches.set(l, { ...L, settingsWake: true, settingsExec: true }) },
    }
  }

  // Codex: the settings wake's marked prompt starts its turn, with rc on. The
  // thread takes the settings: they are no longer to apply, and a later
  // failure goes back to them. The turn is a check turn like the bind turn;
  // approvals left are closed as at the PC. Its Stop returns at once (its
  // `exec` runs), and the `exec`'s exit then lets an ordinary wake deliver
  // what is queued.
  action codexSettingsTurn(l: int): bool = {
    val L = st.launches.get(l)
    val s = L.session
    val ss = sess(st, s)
    val st1 = closeAtPc(markUnknown(st, s), s)
    all {
      L.settingsWake, L.state == Bound,
      ss.status == Active, ss.rc,
      st' = setS({ ...st1, launches: st1.launches.set(l, { ...L, settingsWake: false, pending: false,
                                                             prev: L.settings, taken: L.settings,
                                                             settingsGen: ss.gen + 1 }) }, s,
        { ...sess(st1, s), synced: true, turn: Running, gen: ss.gen + 1, stopWaiting: false,
          stopRequested: false, checkTurn: true }),
    }
  }

  // Codex: the settings wake's turn doesn't start within 2 minutes: its
  // marker is withdrawn, the launch goes back to the settings Codex had, and
  // its `exec` is stopped (it exits later).
  action codexSettingsFails(l: int): bool = {
    val L = st.launches.get(l)
    all {
      L.settingsWake,
      st' = { ...st,
        launches: st.launches.set(l, { ...L, settingsWake: false, pending: false, settings: L.prev }),
        rollbackTo: st.rollbackTo.union(Set(L.prev)) },
    }
  }

  // Codex: the settings wake's `exec` exits. Before its turn started (its
  // marker still taken), the settings wake failed: the launch goes back to the
  // settings Codex had. Withdrawn before (rc off), it leaves the settings to
  // apply. The turn it started, if still the current one, is over.
  action codexSettingsExecExits(l: int): bool = {
    val L = st.launches.get(l)
    val s = L.session
    val ss = sess(st, s)
    val L2 = if (L.settingsWake) { ...L, settingsWake: false, pending: false, settings: L.prev } else L
    val st1 = { ...st, launches: st.launches.set(l, { ...L2, settingsExec: false }),
                       rollbackTo: if (L.settingsWake) st.rollbackTo.union(Set(L.prev)) else st.rollbackTo }
    val itsTurn = launchOf(st, s) == l and ss.status == Active and ss.gen == L.settingsGen
      and ss.turn != Idle and not(ss.stopWaiting)
    all {
      L.settingsExec,
      st' = if (itsTurn)
          setS(expireApprovals(st1, s), s, { ...ss, turn: Idle, checkTurn: false, stopRequested: false })
        else st1,
    }
  }

  // Codex: an ordinary wake (`codex queue`) for what is queued, or to re-sync
  // after a daemon restart, while no Stop hook waits, no settings are to
  // apply and no `exec` runs. Sending it and its marked prompt starting its
  // check turn are one step here; its Stop then waits, and gets what is
  // queued.
  action codexWakeTurn(l: int): bool = {
    val L = st.launches.get(l)
    val s = L.session
    val ss = sess(st, s)
    val st1 = closeAtPc(markUnknown(st, s), s)
    all {
      L.state == Bound, not(L.claude), not(L.pending), not(L.settingsWake), not(L.settingsExec),
      launchOf(st, s) == l,
      ss.status == Active, ss.rc, ss.turn == Idle, not(ss.stopWaiting),
      ss.queue.length() > 0 or not(ss.synced),
      st' = setS(st1, s, { ...sess(st1, s), synced: true, turn: Running, gen: ss.gen + 1,
                           stopRequested: false, checkTurn: true }),
    }
  }

  // ---------------------------------------------------------------------------
  // Daemon restart
  // ---------------------------------------------------------------------------

  // All sessions become unsynced; pending approvals expire (the decision moves
  // to the PC); a stop in flight stays (tools denied until it is confirmed);
  // queued instructions are discarded; delivered ones no hook has shown are
  // reported; starting launches fail, and so do bound ones not yet confirmed
  // (their session is set rc off). A Claude restart with new settings in
  // flight ends: its session is set rc off (and what it resumed stopped). A
  // Claude wake whose stop hadn't run is forgotten; one whose stop ran is
  // stored, and left (`wakeLeft`): either way its session stays rc on,
  // unsynced, and a left one's resumed session can still bind back. A Codex
  // settings wake (its marker and `exec`) is forgotten; its settings stay to
  // apply. A turn the daemon last saw running stays so (the agent may still
  // run it), and one awaiting an approval is running, the approval expired.
  // Channels drop; sealed commands in flight and the stored command results survive.
  //
  // A session that had stop_requested becomes Stopping (03, restart step 2):
  // the approval its stop waited for expires here. `literal = true` keeps
  // stop_requested and AwaitingApproval instead, as an earlier wording of step 2
  // could be read; lifecycle_test.qnt shows that this breaks unsyncedInert and
  // awaitingIffPending. The stops recorded for `stopped` are kept.
  pure def restartState(st: State, literal: bool): State = {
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
      if (L.state == Starting)
        setInstr({ ...acc, launches: acc.launches.set(l, { ...L, state: Failed }) },
                 L.prompt, i => { ...i, state: Discarded })
      else if (L.state == Bound and not(L.confirmed)) {
        val a1 = setInstr({ ...acc, launches: acc.launches.set(l, { ...L, state: Failed }) },
                          L.prompt, i => { ...i, state: Discarded })
        val a2 = if (sess(a1, L.session).status == Active) doRcOff(a1, L.session) else a1
        setS(a2, L.session, { ...sess(a2, L.session), awaitingConfirm: false, launch: 0 })
      } else if (L.state == Bound and L.restart != NoRestart and L.wake) {
        val left = L.restart == AfterStop
        // A retry of a wake left before keeps that one left.
        { ...acc, launches: acc.launches.set(l, { ...L, restart: NoRestart, wake: false,
                    wakeLeft: left or L.wakeLeft, leftId: if (left) L.restartId else L.leftId }),
                  restartEnds: acc.restartEnds.put(L.restartId, if (left) "left" else "forgotten") }
      } else if (L.state == Bound and L.restart == NoRestart and L.wake and L.rebound
                 and sess(acc, L.session).status == Active and sess(acc, L.session).rc
                 and sess(acc, L.session).checkTurn) {
        // Bound back, its check turn not over: still stored as waking.
        { ...acc, launches: acc.launches.set(l, { ...L, wakeLeft: true, leftId: L.restartId }) }
      } else if (L.state == Bound and L.restart == BeforeStop) {
        // Its stop never ran (that it ran is stored): the session runs on.
        { ...acc, launches: acc.launches.set(l, { ...L, restart: NoRestart }),
                  restartEnds: acc.restartEnds.put(L.restartId, "kept") }
      } else if (L.state == Bound and L.restart != NoRestart and sess(acc, L.session).status == Active) {
        val a1 = doRcOff(acc, L.session)
        { ...a1, restartEnds: a1.restartEnds.put(L.restartId, "failed") }
      } else acc
    })
    // What the daemon keeps of launches only in memory is gone: a settings
    // wake's marker and its `exec` (nothing identifies it, so it isn't a
    // leftover: its end is no longer heard of), and that a launch was bound
    // back. Settings still to apply stay so; the re-sync wake carries them.
    val st2b = { ...st2, launches: LAUNCHES.mapBy(l => { ...st2.launches.get(l),
                   settingsWake: false, settingsExec: false, rebound: false }) }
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
    st' = restartState(st, false),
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
    nextRestart: 1,
    restartEnds: Map(),
    deliveredDuringRestart: Set(),
    rollbackTo: Set(),
    wakes: Set(),
  }

  action init: bool = st' = INIT

  // Where random runs of launch settings start (`--init=initLaunched`): d1
  // launched a Claude session on s1 (launch 1) and a Codex session on s2
  // (launch 2). Both are bound and confirmed, their prompts (commands 1 and 2)
  // delivered, and their turns over: idle, rc on in epoch 1, their Stop hooks
  // waiting. From `init` a run seldom gets this far and then on to a restart.
  pure def launchedBound(l: int, s: str, claude: bool): Launch = {
    ...UNUSED_LAUNCH, state: Bound, session: s, device: "d1", requestOk: true,
    everBound: true, confirmed: true, boundEpoch: 1, prompt: l, claude: claude,
  }

  pure def launchedPrompt(id: int, s: str): Instr = {
    session: s, epoch: 1, state: Delivered, device: "d1", devSeq: id, devAt: 0, reply: false,
    viaSealed: false, launch: id, gen: 2, acked: true, revokedBefore: false, openStops: Set(),
    restart: 0, restartsAt: 0, queuedAt: 1,
  }

  pure def launchedIdle(l: int): Session = {
    ...NO_SESSION, status: Active, incarnation: 1, rc: true, epoch: 1, epochStart: 1,
    gen: 2, stopWaiting: true, launch: l, connectedBy: "launch",
  }

  pure val LAUNCHED: State =
    { ...INIT,
      sessions: Map("s1" -> launchedIdle(1), "s2" -> launchedIdle(2)),
      launches: Map(1 -> launchedBound(1, "s1", true), 2 -> launchedBound(2, "s2", false), 3 -> UNUSED_LAUNCH),
      instrs: Map(1 -> launchedPrompt(1, "s1"), 2 -> launchedPrompt(2, "s2")),
      nextCmd: 3,
      devSeq: INIT.devSeq.set("d1", 2),
      seen: Map(1 -> 1, 2 -> 1),
      effects: Map(1 -> 1, 2 -> 1),
      effectAuth: Map(1 -> true, 2 -> true),
      queuedCount: Map(1 -> 1, 2 -> 1),
      deliverCount: Map(1 -> 1, 2 -> 1),
      launchStartCounts: Set(0, 1),
    }

  action initLaunched: bool = st' = LAUNCHED

  action step: bool = {
    nondet s = SESSIONS.oneOf()
    nondet l = LAUNCHES.oneOf()
    nondet d = DEVICES.oneOf()
    nondet op = Set(Prompt, Stop, Decide, RcOff, End, Close, LaunchStart, Settings).oneOf()
    nondet sealed = Set(true, false).oneOf()
    nondet flag = Set(true, false).oneOf()
    nondet flag2 = Set(true, false).oneOf()
    any {
      // the PC and the hooks of a turn
      any {
        rcOn(s), localTurnStart(s), preToolUse(s, flag), postToolUse(s), permissionRequest(s, flag),
        terminalAllow(s), finishTurn(s, flag), stopConfirmed(s, flag, flag2), deliver(s),
      },
      // what ends or interrupts it (a group of its own, so that turns get somewhere)
      any {
        rcOffPc(s), approvalDeviceClose(s), resyncIdle(s, flag), codexNewerTurn(s, flag),
        stopWaitEnds(s), localSessionEnd(s), idleClose(s), purge(s),
      },
      // launches
      any { launchBind(l, s, flag), launchConfirm(l), launchMismatch(l), launchFail(l) },
      // launch settings, and wakes
      any {
        restartStopFails(l), restartStopped(l), restartFails(l), launchRebind(l),
        codexSettingsWake(l), codexSettingsTurn(l), codexSettingsFails(l),
        codexSettingsExecExits(l), codexWakeTurn(l), claudeWake(l),
      },
      // devices
      deviceSend(d, op, sealed),
      // the network, the daemon's checks and the clock
      any { flush(d), reconnect(d), confirm(d), receiveChannelWith(d, flag), receiveSealed(flag), forgetResult, stopWindowEnds, tick },
      // the daemon restarts; a device is revoked (both bounded per run)
      any { restart, revoke(d) },
    }
  }

  // The steps of `step`, with launch settings, their commands, the channel
  // that carries them, and the steps that get a restart or a settings wake
  // through to a delivery more likely: for runs from `initLaunched`
  // (`--init=initLaunched --step=stepSettings`), which otherwise seldom
  // restart a session and bring it back.
  action stepSettings: bool = {
    nondet l = LAUNCHES.oneOf()
    nondet s = SESSIONS.oneOf()
    nondet d = PAIRED.oneOf()
    nondet op = Set(Settings, Prompt).oneOf()
    any {
      step,
      any {
        restartStopFails(l), restartStopped(l), restartFails(l), launchRebind(l),
        codexSettingsWake(l), codexSettingsTurn(l), codexSettingsFails(l),
        codexSettingsExecExits(l), codexWakeTurn(l), claudeWake(l),
      },
      any { deviceSend(d, op, false), receiveChannel(d) },
      any {
        restartStopped(l), launchRebind(l), codexSettingsWake(l), codexSettingsTurn(l),
        codexSettingsExecExits(l), codexWakeTurn(l), finishTurn(s, false), deliver(s),
      },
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
  // devices and no pending stop request. A session bound by a launch not yet
  // confirmed counts as unsynced for devices.
  val unsyncedInert: bool =
    SESSIONS.forall(s => {
      val ss = sess(st, s)
      (ss.status == Active and (not(ss.synced) or ss.awaitingConfirm)) implies and {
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
          not(ss.rc), ss.queue.length() == 0, not(ss.stopWaiting), not(ss.checkTurn),
          not(ss.stopRequested), not(ss.awaitingConfirm),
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
  // it is held while the launch is starting (or bound but not confirmed), and
  // queued or delivered only in the session the launch was bound to.
  val launchedPromptOnlyWhenBound: bool =
    st.instrs.keys().forall(id => {
      val i = st.instrs.get(id)
      val L = getOr(st.launches, i.launch, UNUSED_LAUNCH)
      i.launch > 0 implies and {
        i.state == Held implies (L.state == Starting or (L.state == Bound and not(L.confirmed))),
        (i.state == Queued or i.state == Delivered or i.state == Unknown) implies
          (L.everBound and L.confirmed and L.session == i.session),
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
  // Invariants of launch settings (02-agent-adapters, Settings; not in 03's list)
  // ---------------------------------------------------------------------------

  // Instructions queued during a Claude restart are held, not lost: nothing
  // is delivered while a restart is in flight; one queued during a restart is
  // delivered only once the restart was bound back, or failed before the stop
  // (the old process runs on); and one discarded was discarded for a reason
  // 03 gives (rc off or a new epoch, which a failure past the stop brings; a
  // stop that took effect while it was queued; its device revoked; a PC turn
  // since it was queued, for a reply; a daemon restart), never by the
  // restart's own steps. (What was queued when the restart began counts as
  // queued during it.)
  val restartHoldsInstructions: bool = and {
    st.deliveredDuringRestart.size() == 0,
    st.instrs.keys().forall(id => {
      val i = st.instrs.get(id)
      (i.restart > 0 and (i.state == Delivered or i.state == Unknown)) implies
        Set("rebound", "kept").contains(getOr(st.restartEnds, i.restart, ""))
    }),
    st.instrs.keys().forall(id => {
      val i = st.instrs.get(id)
      val ss = sess(st, i.session)
      (i.restart > 0 and i.state == Discarded) implies or {
        not(ss.status == Active and ss.rc and ss.epoch == i.epoch),
        st.stopsApplied.get(i.session).exists(p => p._7 and p._5.contains(id)),
        st.revoked.contains(i.device),
        i.reply and ss.pcTurnAt > i.queuedAt,
        st.restarts > i.restartsAt,
      }
    }),
  }

  // A restart keeps the session: while it is in flight, its launch is bound
  // to the session, which is active with rc on in the epoch (and incarnation)
  // it had at launch.settings; and every rebind was to that session, in that
  // epoch.
  val restartKeepsSession: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      val ss = sess(st, L.session)
      and {
        L.rebindOk,
        L.restart != NoRestart implies and {
          L.state == Bound, L.claude, L.confirmed, launchOf(st, L.session) == l,
          ss.status == Active, ss.rc, ss.epoch == L.restartEpoch, ss.incarnation == L.restartInc,
        },
      }
    })

  // A restart that failed past the stop (or was withdrawn) leaves rc off in
  // its epoch: only a new rc on, at the PC, connects the session again.
  val restartFailureOff: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      val ss = sess(st, L.session)
      and {
        Set("failed", "withdrawn").contains(getOr(st.restartEnds, L.restartId, ""))
          implies L.lostEpoch == L.restartEpoch,
        L.lostEpoch > 0 implies not(ss.status == Active and ss.rc and ss.epoch == L.lostEpoch),
      }
    })

  // The settings a launch shows are the ones its agent took last, except a
  // Codex launch's settings still to apply; and the settings a failed Codex
  // settings wake goes back to (`prev`) are always the ones Codex took last,
  // however many changes came while settings were still to apply.
  val settingsRollback: bool =
    LAUNCHES.forall(l => {
      val L = st.launches.get(l)
      if (L.claude) L.settings == L.taken
      else and { L.prev == L.taken, not(L.pending) implies L.settings == L.taken }
    })

  // Every invariant 03 lists, and those of launch settings.
  val allInvariants: bool = and {
    atMostOnceEffect, onlyPairedDevices, toolsRequireAuthorizedApproval,
    awaitingIffPending, singleDecision, promptsNotDuplicated, queueCurrentEpoch,
    noQueuedAfterStop, revokedLeavesNothingQueued, unsyncedInert, closedSessionsInert,
    deviceOpenOnlyWhileOn, launchLimit, launchedPromptOnlyWhenBound, attachedNotFromDevice,
    restartHoldsInstructions, restartKeepsSession, restartFailureOff, settingsRollback,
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
  val reachUnconfirmedBind: bool =
    LAUNCHES.exists(l => st.launches.get(l).state == Bound and not(st.launches.get(l).confirmed))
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
  // Claude restarts: bound back, failed before the stop, failed past it,
  // withdrawn.
  val reachRebound: bool = st.restartEnds.keys().exists(r => st.restartEnds.get(r) == "rebound")
  val reachRestartKept: bool = st.restartEnds.keys().exists(r => st.restartEnds.get(r) == "kept")
  val reachRestartFailed: bool = st.restartEnds.keys().exists(r => st.restartEnds.get(r) == "failed")
  val reachRestartWithdrawn: bool = st.restartEnds.keys().exists(r => st.restartEnds.get(r) == "withdrawn")
  // Claude wakes: bound back (the session re-synced), forgotten by a daemon
  // restart; an instruction queued during a wake, delivered after its rebind.
  val reachWakeRebound: bool = st.wakes.exists(r => getOr(st.restartEnds, r, "") == "rebound")
  val reachWakeForgotten: bool = st.wakes.exists(r => getOr(st.restartEnds, r, "") == "forgotten")
  // A wake whose stop ran, under way at a daemon restart, bound back after it.
  val reachWakeLeftRebound: bool =
    st.wakes.exists(r => getOr(st.restartEnds, r, "") == "reboundAfterRestart")
  val reachDeliveredAfterWake: bool =
    st.instrs.keys().exists(id => {
      val i = st.instrs.get(id)
      i.state == Delivered and st.wakes.contains(i.restart)
        and getOr(st.restartEnds, i.restart, "") == "rebound"
    })
  // An instruction queued during a restart, delivered after the rebind.
  val reachDeliveredAfterRebind: bool =
    st.instrs.keys().exists(id => {
      val i = st.instrs.get(id)
      i.restart > 0 and i.state == Delivered and getOr(st.restartEnds, i.restart, "") == "rebound"
    })
  // Codex took new settings; a settings wake failed and the launch went back.
  val reachCodexSettingsTaken: bool =
    LAUNCHES.exists(l => not(st.launches.get(l).claude) and st.launches.get(l).taken != 0)
  val reachCodexRollback: bool = st.rollbackTo.size() > 0
  // An instruction delivered to a Codex session after its settings changed.
  val reachCodexDeliveredAfterSettings: bool =
    st.instrs.keys().exists(id => {
      val i = st.instrs.get(id)
      val l = launchOf(st, i.session)
      i.state == Delivered and l > 0 and not(st.launches.get(l).claude) and st.launches.get(l).taken != 0
        and i.gen > st.launches.get(l).settingsGen
    })
}
