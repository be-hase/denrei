// The channel's record layer, channel resumption and the move between
// transports, under a network that drops, duplicates, reorders, delays and
// injects frames and breaks connections at any time: 05-protocol (Records),
// 06-security (Channel resumption) and 04-transport (Framing, Limits).
//
// One channel between the host (H) and the device (D), made by a handshake on
// transport 1. Each side seals records under its own key with its own sequence
// numbers. The AEAD is abstract: a record opens only if it is an exact copy of
// one the peer sealed (`auth`), so an attacker can replay any frame it has seen
// but forges nothing, and a record reflected to its sender doesn't open. The
// resumption MACs are abstract the same way: r2, r3 and r4 check out only if
// the right side made them for the attempt's two fresh nonces (`att`, `hn`).
//
// `BUG` selects a deliberately broken variant, so that the checks can be seen
// to catch it (record_bugs_test.qnt, README.md). "none" is the model of the spec.
module record {

  const BUG: str

  // ---------------------------------------------------------------------------
  // Parameters
  // ---------------------------------------------------------------------------

  pure val SIDES: Set[str] = Set("H", "D")
  pure val MSGS: int = 3          // application messages each side sends
  pure val MAX_SEQ: int = 8       // records each side seals in a run (messages and ack-only)
  pure val MAX_T: int = 5         // transports a run uses: 1 is the handshake's
  pure val MAX_EXTRA: int = 5     // no copies or forged frames are added to a stream this long
  // For `recoverable`: rounds of a calm network, each on a transport of its own
  // beyond MAX_T, with no limit on the records sealed meanwhile.
  pure val SETTLE: int = 3
  pure val ALL_T: int = MAX_T + SETTLE
  // Sizes in units: a record with a message is 4, an ack-only record 1. The
  // window is 8 MiB of whole records; ack-only records go up to 64 KiB beyond.
  pure val MSG_SIZE: int = 4
  pure val ACK_SIZE: int = 1
  pure val WINDOW: int = 8
  pure val SLACK: int = 2

  pure def peer(s: str): str = if (s == "H") "D" else "H"

  // ---------------------------------------------------------------------------
  // Types
  // ---------------------------------------------------------------------------

  // A frame: a record ("rec") or a resumption message ("r1" to "r4", "abort").
  type Frame = {
    kind: str,
    from: str,      // the side that made it
    seq: int,       // rec: its sequence number (the nonce)
    ack: int,       // rec: the next seq its sender expected of the peer
    payload: int,   // rec: the message (1..MSGS), 0 for an ack-only record
    auth: bool,     // rec: sealed by `from`; r2-r4: its MAC is good
    att: int,       // r1-r4, abort: the device's nonce nD
    hn: int,        // r2-r4: the host's nonce nH
    n: int,         // r2: next_h; r3: next_d
  }

  pure val NO_FRAME: Frame = { kind: "", from: "", seq: 0, ack: 0, payload: 0, auth: false, att: 0, hn: 0, n: 0 }

  // A resumption the host answered: with r2, or (hn and order 0) an abort.
  type Attempt = { t: int, att: int, hn: int, order: int }

  type State = {
    // The record layer, per side.
    nextSend: str -> int,          // the next seq it seals
    kept: str -> List[Frame],      // records it sealed that the peer hasn't acknowledged
    recvNext: str -> int,          // the next seq it expects of the peer (its ack)
    received: str -> List[int],    // messages it opened, in order: the channel's queue
    pending: str -> List[(int, int)],  // bug "transportQueue" only: (transport, message)
    lastMsg: str -> int,           // seq + 1 of the last message it took
    ackSent: str -> int,           // the ack of the last record it sealed
    nextMsg: str -> int,           // the next message its application sends
    // Transports: frames in flight toward each side, and whether each side
    // still uses the transport (each side closes its own end).
    streams: int -> (str -> List[Frame]),
    open: int -> (str -> bool),
    nextT: int,
    // The host's channel.
    keeps: bool,                   // the host keeps the channel
    hostCur: int,                  // its transport, 0 for none
    attempts: Set[Attempt],
    nextOrder: int,
    nextHn: int,
    moved: int,                    // the order of the attempt that last moved it
    // The device's channel.
    devState: str,                 // "live", "resuming", "detached", "ended"
    devCur: int,                   // live: its transport; resuming: the old one; 0 for none
    devNew: int,                   // resuming: the new transport
    devAtt: int,                   // resuming: nD
    devHn: int,                    // resuming, after r2: nH
    devPhase: str,                 // resuming: "r1" (r1 sent) or "r3" (r3 sent)
    devNh: int,                    // next_h of the r2 it answered
    nextAtt: int,
    // Ghost history for the invariants and witnesses.
    wire: Set[Frame],                  // every frame any side wrote
    sealLog: List[Frame],              // every sealing, in order: the record as sealed
    taken: str -> List[int],           // the seqs of the records a side took, in order
    overWindow: int,                   // messages sealed beyond the window
    badOn: Set[(str, int)],            // (side, transport) where a gap or a record that doesn't open came
    badEnded: bool,                    // one of those ended the channel
    sentOn: int -> (str -> List[str]), // what each side wrote on each transport, by kind
    moves: List[(str, str, int)],      // the host's r4s, the device's r3s and the r4s it took, in order
    staleReads: Set[(str, int)],       // a side tried to open a record off a transport it doesn't use
    endReasons: Set[str],
    gaps: int,
    rejected: int,                     // records that didn't open
    resumptions: int,                  // resumptions the device completed
    resumedShort: bool,                // ... one of them with messages still to deliver
    gapShort: bool,                    // a gap came with messages still to deliver
    lateR3Refused: int,
    staleDropped: int,                 // records that arrived on an end already closed
    sealedDetached: bool,              // a message was sealed with no transport to send it on
    endAt: int,                        // when the host may end the channel (see step)
  }

  var st: State

  // ---------------------------------------------------------------------------
  // Helpers
  // ---------------------------------------------------------------------------

  pure def recSize(f: Frame): int = if (f.payload == 0) ACK_SIZE else MSG_SIZE
  pure def keptBytes(st: State, s: str): int = st.kept.get(s).foldl(0, (a, f) => a + recSize(f))
  pure def removeAt(l: List[a], i: int): List[a] = l.slice(0, i).concat(l.slice(i + 1, l.length()))
  pure def listHas(l: List[str], k: str): bool = l.foldl(false, (acc, x) => acc or x == k)

  pure def setStream(st: State, t: int, s: str, l: List[Frame]): State =
    { ...st, streams: st.streams.set(t, st.streams.get(t).set(s, l)) }

  pure def note(st: State, s: str, t: int, what: str): State =
    { ...st, sentOn: st.sentOn.set(t, st.sentOn.get(t).set(s, st.sentOn.get(t).get(s).append(what))),
             moves: if (Set(("H", "r4"), ("D", "r3"), ("D", "r4taken")).contains((s, what)))
                      st.moves.append((s, what, t)) else st.moves }

  // Side s writes f on transport t, if it still uses it.
  pure def write(st: State, s: str, t: int, f: Frame): State =
    if (t == 0 or not(st.open.get(t).get(s))) st
    else note({ ...setStream(st, t, peer(s), st.streams.get(t).get(peer(s)).append(f)),
                wire: st.wire.union(Set(f)) }, s, t, f.kind)

  pure def writeAll(st: State, s: str, t: int, fs: List[Frame]): State =
    fs.foldl(st, (acc, f) => write(acc, s, t, f))

  // The transport a side writes and reads records on now, 0 for none (records
  // are sealed and kept). The device goes on with the old transport until it
  // sends r3, and uses the new one only after r4.
  pure def recordTransport(st: State, s: str): int =
    if (s == "H") (if (st.keeps) st.hostCur else 0)
    else if (st.devState == "live") st.devCur
    else if (st.devState == "resuming" and st.devPhase == "r1") st.devCur
    else 0

  // Side s closes its end of t and stops using it.
  pure def closeEnd(st: State, s: str, t: int): State = {
    if (t == 0) st
    else {
      val st0 = { ...st, open: st.open.set(t, st.open.get(t).set(s, false)),
                  pending: st.pending.set(s, st.pending.get(s).select(p => p._1 != t)) }
      if (s == "H") { ...st0, hostCur: if (st0.hostCur == t) 0 else st0.hostCur }
      else if (st0.devState == "live" and st0.devCur == t) { ...st0, devState: "detached", devCur: 0 }
      else if (st0.devState == "resuming" and st0.devNew == t)
        // The resumption failed: before r3 the old transport, if still open,
        // goes on; after it the channel waits for another resumption.
        if (st0.devPhase == "r1" and st0.devCur != 0) { ...st0, devState: "live", devNew: 0 }
        else
          // The old transport is closed since r3 (here, for bug "readOld").
          { ...st0, devState: "detached", devCur: 0, devNew: 0,
            open: if (st0.devCur == 0) st0.open else st0.open.set(st0.devCur, st0.open.get(st0.devCur).set("D", false)) }
      else if (st0.devState == "resuming" and st0.devCur == t) { ...st0, devCur: 0 }
      else st0
    }
  }

  pure def endChannel(st: State, s: str, why: str): State = {
    val st0 = { ...st, endReasons: st.endReasons.union(Set(why)) }
    if (s == "H") { ...closeEnd(st0, "H", st0.hostCur), keeps: false }
    else { ...closeEnd(closeEnd(st0, "D", st0.devCur), "D", st0.devNew), devState: "ended", devCur: 0, devNew: 0 }
  }

  pure def alive(st: State, s: str): bool = if (s == "H") st.keeps else st.devState != "ended"

  pure def allDelivered(st: State): bool = SIDES.forall(s => st.received.get(s).length() == MSGS)

  // Seal a record and keep it; send it if the side has a transport for records.
  pure def seal(st: State, s: str, payload: int): State = {
    val f: Frame = { ...NO_FRAME, kind: "rec", from: s, seq: st.nextSend.get(s), ack: st.recvNext.get(s),
                     payload: payload, auth: true }
    val st0 = { ...st,
      nextSend: st.nextSend.set(s, f.seq + 1),
      kept: st.kept.set(s, st.kept.get(s).append(f)),
      ackSent: st.ackSent.set(s, f.ack),
      sealLog: st.sealLog.append(f) }
    val st1 = { ...st0,
      overWindow: st0.overWindow + (if (payload > 0 and keptBytes(st0, s) > WINDOW) 1 else 0),
      sealedDetached: st0.sealedDetached or (payload > 0 and recordTransport(st0, s) == 0) }
    write(st1, s, recordTransport(st1, s), f)
  }

  // Side s forgets the records the peer has: those below `upTo`.
  pure def release(st: State, s: str, upTo: int): State =
    { ...st, kept: st.kept.set(s, st.kept.get(s).select(k => k.seq >= upTo)) }

  // After a resumption: the peer's next expected seq (next_h or next_d) is its
  // ack, so the records below it are forgotten, and the rest are sent again
  // byte for byte. Kept starts at the oldest record not acknowledged, so this
  // starts at max(upTo, the oldest kept). Bug "reseal": they are sealed again
  // with the current ack; bug "alterResent": sent with another ack than they
  // were sealed with; bug "keepBelowNext": the ones below are still kept.
  pure def resend(st: State, s: str, t: int, upTo: int): State = {
    val st0 = if (BUG == "keepBelowNext") st else release(st, s, upTo)
    val fs = st0.kept.get(s).select(f => f.seq >= upTo)
    if (BUG == "reseal") {
      val fs2 = fs.foldl(List(), (acc, f) => acc.append({ ...f, ack: st0.recvNext.get(s) }))
      writeAll({ ...st0, sealLog: st0.sealLog.concat(fs2) }, s, t, fs2)
    }
    else if (BUG == "alterResent")
      writeAll(st0, s, t, fs.foldl(List(), (acc, f) => acc.append({ ...f, ack: f.ack + 1, auth: false })))
    else writeAll(st0, s, t, fs)
  }

  // Whether side s may read records off t, from the order of its switches
  // rather than from its state: the host off the transport of its last r4, the
  // device off that of the last r4 it took, but none since an r3 after it.
  pure def mayRead(st: State, s: str, t: int): bool =
    t == st.moves.select(m => m._1 == s).foldl(1, (_, m) => if (m._2 == "r3") 0 else m._3)

  // Side s takes record f off transport t, which it reads records from (or,
  // in a broken variant, shouldn't).
  pure def takeRecord(st: State, s: str, t: int, f: Frame): State = {
    val expected = st.recvNext.get(s)
    val opens = f.auth and f.from == peer(s)   // a record reflected to its sender doesn't open
    val bad = f.seq >= expected and (not(opens) or f.seq > expected)
    val short = not(allDelivered(st))
    val st0 = { ...st,
      staleReads: if (not(mayRead(st, s, t))) st.staleReads.union(Set((s, t))) else st.staleReads,
      badOn: if (bad) st.badOn.union(Set((s, t))) else st.badOn }
    if (f.seq < expected and BUG != "acceptDup") st                       // a duplicate: dropped unread
    else if (not(opens)) {
      val st1 = closeEnd(st0, s, t)
      { ...st1, rejected: st.rejected + 1, badEnded: st.badEnded or not(alive(st1, s)) }
    }
    else if (f.seq > expected and BUG == "endOnGap") { ...endChannel(st0, s, "gap"), badEnded: true }
    else if (f.seq > expected and BUG != "acceptGap")                     // a gap: the transport only
    {
      val st1 = closeEnd(st0, s, t)
      { ...st1, gaps: st.gaps + 1, gapShort: st.gapShort or short, badEnded: st.badEnded or not(alive(st1, s)) }
    }
    else if (f.ack > st.nextSend.get(s)) endChannel(st0, s, "ack")        // an authenticated protocol error
    else {
      val st1 = release({ ...st0,
        recvNext: st0.recvNext.set(s, f.seq + 1),
        taken: st0.taken.set(s, st0.taken.get(s).append(f.seq)) }, s, f.ack)
      if (f.payload == 0) st1
      else if (BUG == "transportQueue")
        // The message waits in a queue of the transport, lost if it closes.
        { ...st1, pending: st1.pending.set(s, st1.pending.get(s).append((t, f.payload))),
                  lastMsg: st1.lastMsg.set(s, f.seq + 1) }
      else
        // In the same step, to the channel's queue.
        { ...st1, received: st1.received.set(s, st1.received.get(s).append(f.payload)),
                  lastMsg: st1.lastMsg.set(s, f.seq + 1) }
    }
  }

  // ---------------------------------------------------------------------------
  // Taking a frame
  // ---------------------------------------------------------------------------

  pure def abortFor(f: Frame): Frame = { ...NO_FRAME, kind: "abort", from: "H", att: f.att }

  // The host refuses an r3 it was waiting for: an abort, and the transport is
  // closed. A frame that doesn't belong there closes it without an answer.
  pure def refuse(st: State, t: int, f: Frame): State = closeEnd(write(st, "H", t, abortFor(f)), "H", t)

  pure def hostTakes(st: State, t: int, f: Frame): State =
    if (not(st.keeps)) {
      // The channel is gone (the daemon restarted, the device was revoked,
      // the window passed): r1 is answered with an abort, and the transport
      // stays open for an m1, which this model doesn't follow. r1 is only ever
      // the first frame; an r3 whose channel ended after the r2 is refused.
      if (f.kind == "r1" and not(st.attempts.exists(a => a.t == t)))
        write({ ...st, attempts: st.attempts.union(Set({ t: t, att: f.att, hn: 0, order: 0 })) }, "H", t, abortFor(f))
      else if (f.kind == "r3" and st.attempts.exists(a => a.t == t and a.order > 0)) refuse(st, t, f)
      else closeEnd(st, "H", t)
    }
    else if (t == st.hostCur) {
      if (f.kind == "rec") takeRecord(st, "H", t, f)
      else closeEnd(st, "H", t)                         // anything else is malformed here
    }
    else {
      // A connection the device opened to resume the channel.
      val mine = st.attempts.filter(a => a.t == t)
      if (f.kind == "r1" and mine == Set()) {
        val a: Attempt = { t: t, att: f.att, hn: st.nextHn, order: st.nextOrder }
        write({ ...st, attempts: st.attempts.union(Set(a)), nextOrder: st.nextOrder + 1, nextHn: st.nextHn + 1 },
              "H", t, { ...NO_FRAME, kind: "r2", from: "H", auth: true, att: f.att, hn: a.hn, n: st.recvNext.get("H") })
      }
      else if (f.kind == "r3" and mine.exists(a => a.att == f.att and a.hn == f.hn) and f.auth and f.from == "D") {
        val a = mine.fold({ t: 0, att: 0, hn: 0, order: 0 }, (x, y) => y)
        if (f.n > st.nextSend.get("H")) endChannel(refuse(st, t, f), "H", "next_d")
        else if (st.moved > a.order)
          // A resumption answered later has moved the channel: this r3 is late.
          { ...refuse(st, t, f), lateR3Refused: st.lateR3Refused + 1 }
        else {
          // The host's switch: it lets the old transport go, then sends r4,
          // the records the device hasn't got, then new ones.
          val st1 = closeEnd(st, "H", st.hostCur)
          val st2 = { ...st1, hostCur: t, moved: a.order }
          val r4 = { ...NO_FRAME, kind: "r4", from: "H", auth: true, att: f.att, hn: f.hn }
          if (BUG == "recordsBeforeR4") write(resend(st2, "H", t, f.n), "H", t, r4)
          else resend(write(st2, "H", t, r4), "H", t, f.n)
        }
      }
      else if (f.kind == "r3" and mine != Set()) refuse(st, t, f)   // a wrong macD
      else closeEnd(st, "H", t)                                     // a record, a second r1
    }

  pure def devTakes(st: State, t: int, f: Frame): State =
    if (st.devState == "ended") st
    else if (st.devState == "resuming" and t == st.devNew) {
      val mac = f.auth and f.from == "H" and f.att == st.devAtt
      if (f.kind == "r2" and st.devPhase == "r1") {
        if (not(mac)) closeEnd(st, "D", t)                               // a wrong macH
        else if (f.n > st.nextSend.get("D")) endChannel(st, "D", "next_h")
        else {
          // The device's switch: r3, and the old transport is closed.
          val r3 = { ...NO_FRAME, kind: "r3", from: "D", auth: true, att: st.devAtt, hn: f.hn, n: st.recvNext.get("D") }
          val st1 = write(st, "D", t, r3)
          val st2 = if (BUG == "readOld") st1 else closeEnd(st1, "D", st1.devCur)
          { ...st2, devPhase: "r3", devNh: f.n, devHn: f.hn, devCur: if (BUG == "readOld") st2.devCur else 0 }
        }
      }
      else if (f.kind == "r4" and st.devPhase == "r3" and mac and f.hn == st.devHn) {
        val st1 = if (BUG == "readOld") closeEnd(st, "D", st.devCur) else st
        val st2 = note({ ...st1, devState: "live", devCur: t, devNew: 0, resumptions: st1.resumptions + 1,
                          resumedShort: st1.resumedShort or not(allDelivered(st1)) }, "D", t, "r4taken")
        resend(st2, "D", t, st.devNh)
      }
      else if (f.kind == "abort" and st.devPhase == "r1") endChannel(st, "D", "abort r1")   // the host doesn't keep it
      else closeEnd(st, "D", t)   // anything else before r4: a wrong r4, an abort after r3, a record
    }
    else if (t == recordTransport(st, "D") or
             (BUG == "readOld" and st.devState == "resuming" and t == st.devCur and f.kind == "rec")) {
      if (f.kind == "rec") takeRecord(st, "D", t, f)
      else closeEnd(st, "D", t)   // malformed on a channel's transport
    }
    else st

  // The frame at index i toward side s on t arrives. A side reads nothing off
  // an end it has closed.
  pure def deliverAt(st: State, t: int, s: str, i: int): State = {
    val l = st.streams.get(t).get(s)
    if (i >= l.length()) st
    else {
      val f = l[i]
      val st1 = setStream(st, t, s, removeAt(l, i))
      if (not(st1.open.get(t).get(s)))
        { ...st1, staleDropped: st1.staleDropped + (if (f.kind == "rec" and alive(st1, s)) 1 else 0) }
      else if (s == "H") hostTakes(st1, t, f) else devTakes(st1, t, f)
    }
  }

  // ---------------------------------------------------------------------------
  // The applications, the record layer and resumption, as state changes
  // ---------------------------------------------------------------------------

  pure def fits(st: State, s: str): bool = keptBytes(st, s) + MSG_SIZE <= WINDOW

  // The application sends its next message: only while the window has room,
  // otherwise it waits. Bug "windowDrop": the message is dropped instead.
  pure def sendMsgS(st: State, s: str): State = {
    val k = st.nextMsg.get(s)
    if (k > MSGS or not(alive(st, s))) st
    else if (fits(st, s) or BUG == "ignoreWindow") { ...seal(st, s, k), nextMsg: st.nextMsg.set(s, k + 1) }
    else if (BUG == "windowDrop") { ...st, nextMsg: st.nextMsg.set(s, k + 1) }
    else st
  }

  // An ack-only record or a keepalive: whatever the window, up to SLACK beyond
  // it. A side that would go further closes its transport (not the channel).
  pure def sendAckS(st: State, s: str): State =
    if (not(alive(st, s))) st
    else if (keptBytes(st, s) + ACK_SIZE <= WINDOW + SLACK) seal(st, s, 0)
    else closeEnd(st, s, recordTransport(st, s))

  // The device resumes on a new transport, after losing its transport or on
  // purpose (the other path came up). One resumption at a time.
  pure def startResume(st: State): State = {
    val t = st.nextT
    val st1 = { ...st,
      nextT: t + 1,
      open: st.open.set(t, SIDES.mapBy(s => true)),
      streams: st.streams.set(t, SIDES.mapBy(s => List())),
      devState: "resuming", devNew: t, devAtt: st.nextAtt, devHn: 0, devPhase: "r1", nextAtt: st.nextAtt + 1 }
    write(st1, "D", t, { ...NO_FRAME, kind: "r1", from: "D", att: st.nextAtt })
  }

  // ---------------------------------------------------------------------------
  // Recovery: a calm network from here on
  // ---------------------------------------------------------------------------

  // Frames arrive, in order, until none is left (or after enough of them).
  pure def deliverAll(st: State): State =
    1.to(4).fold(st, (acc, _) =>
      1.to(st.nextT - 1).fold(acc, (a1, t) =>
        SIDES.fold(a1, (a2, s) =>
          a2.streams.get(t).get(s).foldl(a2, (a3, _) => deliverAt(a3, t, s, 0)))))

  pure def drainPending(st: State): State =
    { ...st, received: SIDES.mapBy(s => st.received.get(s).concat(st.pending.get(s).foldl(List(), (l, p) => l.append(p._2)))),
             pending: SIDES.mapBy(s => List()) }

  // Each side sends what its application has and the window takes, and an
  // ack-only record if it took messages it hasn't acknowledged.
  pure def talk(st: State): State =
    SIDES.fold(st, (acc, s) => {
      val a1 = 1.to(MSGS).fold(acc, (a, _) => sendMsgS(a, s))
      if (a1.lastMsg.get(s) > a1.ackSent.get(s)) sendAckS(a1, s) else a1
    })

  // One round: the device gives up a resumption under way and resumes on a
  // fresh transport, everything arrives, and both sides talk twice.
  pure def round(st: State): State =
    if (not(st.keeps) or st.devState == "ended") st
    else {
      val st1 = if (st.devState == "resuming") closeEnd(st, "D", st.devNew) else st
      val st2 = drainPending(deliverAll(startResume(st1)))
      drainPending(deliverAll(talk(drainPending(deliverAll(talk(st2))))))
    }

  pure def settle(st: State): State = 1.to(SETTLE).fold(st, (acc, _) => round(acc))

  // ---------------------------------------------------------------------------
  // Actions
  // ---------------------------------------------------------------------------

  action sendMsg(s: str): bool = all {
    st.nextSend.get(s) < MAX_SEQ, st.nextMsg.get(s) <= MSGS, alive(st, s),
    val st1 = sendMsgS(st, s)
    all { st1 != st, st' = st1 },
  }

  action sendAck(s: str): bool = all {
    st.nextSend.get(s) < MAX_SEQ, alive(st, s),
    st' = sendAckS(st, s),
  }

  action devResume: bool = all {
    st.devState == "live" or st.devState == "detached",
    st.nextT <= MAX_T,
    st' = startResume(st),
  }

  // No valid answer within 5 s: the device closes the new transport.
  action devTimeout: bool = all {
    st.devState == "resuming",
    st' = closeEnd(st, "D", st.devNew),
  }

  // Bug "transportQueue": the application takes the next message off the
  // transport's queue.
  action appTakes(s: str): bool = all {
    st.pending.get(s).length() > 0,
    st' = { ...st, received: st.received.set(s, st.received.get(s).append(st.pending.get(s)[0]._2)),
                   pending: st.pending.set(s, st.pending.get(s).slice(1, st.pending.get(s).length())) },
  }

  // The network: frames arrive in any order, are lost or come twice.
  action deliver(t: int, s: str, i: int): bool = all {
    i < st.streams.get(t).get(s).length(),
    st' = deliverAt(st, t, s, i),
  }

  action drop(t: int, s: str, i: int): bool = all {
    i < st.streams.get(t).get(s).length(),
    st' = setStream(st, t, s, removeAt(st.streams.get(t).get(s), i)),
  }

  action duplicate(t: int, s: str, i: int): bool = {
    val l = st.streams.get(t).get(s)
    all { i < l.length(), l.length() < MAX_EXTRA, st' = setStream(st, t, s, l.append(l[i])) }
  }

  // The attacker puts a frame on t toward s: a copy of any frame written so
  // far (so also a record reflected to its sender, or a resumption message of
  // another attempt), a forged record, a forged r2, r3 or r4, or a cleartext
  // abort or r1.
  action inject(t: int, s: str): bool = {
    nondet copy = st.wire.union(Set(NO_FRAME)).oneOf()
    nondet kind = Set("copy", "rec", "r1", "r2", "r3", "r4", "abort").oneOf()
    nondet x = 0.to(MAX_SEQ).oneOf()
    val f: Frame =
      if (kind == "copy") copy
      else if (kind == "rec") { ...NO_FRAME, kind: "rec", from: peer(s), seq: x, payload: 1 }
      else if (kind == "r1") { ...NO_FRAME, kind: "r1", from: "D", att: 100 + x }
      else if (kind == "abort") { ...NO_FRAME, kind: "abort", from: "H", att: x }
      else { ...NO_FRAME, kind: kind, from: peer(s), att: x, hn: x, n: x }
    injectFrame(t, s, f)
  }

  action injectFrame(t: int, s: str, f: Frame): bool = {
    val l = st.streams.get(t).get(s)
    all { t < st.nextT, l.length() < MAX_EXTRA, f.kind != "", st' = setStream(st, t, s, l.append(f)) }
  }

  // A connection breaks: whatever is in flight is lost and both ends close.
  action breakTransport(t: int): bool = all {
    st.open.get(t).get("H") or st.open.get(t).get("D"),
    st' = closeEnd(closeEnd({ ...st, streams: st.streams.set(t, SIDES.mapBy(s => List())) }, "H", t), "D", t),
  }

  // A side sees that the other closed its end (end of stream, or 45 s of silence).
  action noticeClose(t: int, s: str): bool = all {
    st.open.get(t).get(s), not(st.open.get(t).get(peer(s))),
    st' = closeEnd(st, s, t),
  }

  // The host ends the channel: the daemon stopped (channels are in memory
  // only), the device was revoked, or 10 minutes passed without a transport.
  action hostEnds: bool = all { st.keeps, st' = endChannel(st, "H", "host") }

  action init: bool = {
    nondet endAt = 1.to(8).oneOf()
    initWith(endAt)
  }

  action initWith(endAt: int): bool = st' = {
    nextSend: SIDES.mapBy(s => 0),
    kept: SIDES.mapBy(s => List()),
    recvNext: SIDES.mapBy(s => 0),
    received: SIDES.mapBy(s => List()),
    pending: SIDES.mapBy(s => List()),
    lastMsg: SIDES.mapBy(s => 0),
    ackSent: SIDES.mapBy(s => 0),
    nextMsg: SIDES.mapBy(s => 1),
    streams: 1.to(ALL_T).mapBy(t => SIDES.mapBy(s => List())),
    open: 1.to(ALL_T).mapBy(t => SIDES.mapBy(s => t == 1)),
    nextT: 2,
    keeps: true, hostCur: 1, attempts: Set(), nextOrder: 1, nextHn: 1, moved: 0,
    devState: "live", devCur: 1, devNew: 0, devAtt: 0, devHn: 0, devPhase: "", devNh: 0, nextAtt: 1,
    wire: Set(),
    sealLog: List(),
    taken: SIDES.mapBy(s => List()),
    overWindow: 0,
    badOn: Set(),
    badEnded: false,
    sentOn: 1.to(ALL_T).mapBy(t => SIDES.mapBy(s => List())),
    moves: List(),
    staleReads: Set(),
    endReasons: Set(),
    gaps: 0, rejected: 0, resumptions: 0, resumedShort: false, gapShort: false,
    lateR3Refused: 0, staleDropped: 0, sealedDetached: false,
    endAt: endAt,
  }

  // Frames in flight, as (transport, side they go to).
  def inFlight: Set[(int, str)] =
    tuples(1.to(MAX_T), SIDES).filter(p => st.streams.get(p._1).get(p._2).length() > 0)

  // One of the frames in flight arrives in order, or out of order, is lost or
  // comes twice.
  action netDeliver: bool = all {
    inFlight != Set(),
    nondet p = inFlight.oneOf()
    deliver(p._1, p._2, 0),
  }
  action netMisbehave: bool = all {
    inFlight != Set(),
    nondet p = inFlight.oneOf()
    nondet i = st.streams.get(p._1).get(p._2).indices().oneOf()
    any { deliver(p._1, p._2, i), drop(p._1, p._2, i), duplicate(p._1, p._2, i) },
  }

  // The simulator picks one of the enabled branches at random: the repeated
  // ones weigh the run toward a network that mostly delivers.
  action step: bool = {
    nondet s = SIDES.oneOf()
    nondet t = 1.to(MAX_T).oneOf()
    any {
      sendMsg(s),
      // an ack-only record for what came in, or a keepalive at any time
      all { st.recvNext.get(s) > st.ackSent.get(s), sendAck(s) },
      sendAck(s),
      appTakes(s),
      // the device resumes after losing its transport, and now and then
      // while it still has one (the other path came up)
      all { st.devState == "detached", devResume },
      all { st.devState == "detached", devResume },
      devResume,
      devTimeout,
      netDeliver, netDeliver, netDeliver, netDeliver, netDeliver,
      netDeliver, netDeliver, netDeliver, netDeliver, netDeliver,
      netMisbehave,
      noticeClose(t, s),
      inject(t, s),
      breakTransport(t),
      // the host may end the channel from when the device has tried `endAt` - 1
      // resumptions until it tries the next (6 and above: never), so that many
      // runs get far without
      all { st.nextAtt == st.endAt, hostEnds },
    }
  }

  // ---------------------------------------------------------------------------
  // Invariants
  // ---------------------------------------------------------------------------
  //
  // Each is a function of the state (`...In`), so that `recoverable` can check
  // them in the state it arrives at too.

  // What each side's application got is the peer's messages 1, 2, 3 ... up to
  // some point: none missing before it, repeated or out of order.
  pure def exactlyOnceInOrderIn(st: State): bool =
    SIDES.forall(s => st.received.get(s).indices().forall(i => st.received.get(s)[i] == i + 1))

  // The same for records, ack-only ones included: each side took the peer's
  // records 0, 1, 2 ... each once, and its ack counts exactly those.
  pure def recordsInOrderIn(st: State): bool =
    SIDES.forall(s => and {
      st.taken.get(s).indices().forall(i => st.taken.get(s)[i] == i),
      st.recvNext.get(s) == st.taken.get(s).length(),
    })

  // A message once acknowledged isn't lost while the channel lasts: the
  // channel's queue holds exactly the messages of the records this side took.
  pure def ackedNotLostIn(st: State): bool =
    SIDES.forall(s => {
      val msgs = st.taken.get(s).foldl(List(), (l, q) => {
        val m = st.sealLog.select(r => r.from == peer(s) and r.seq == q)[0].payload
        if (m > 0) l.append(m) else l
      })
      st.received.get(s) == msgs
    })

  // Each sequence number, the nonce under a side's key, is sealed once, and
  // every record sent is one of those, unchanged.
  pure def nonceUniqueIn(st: State): bool = and {
    st.sealLog.indices().map(i => (st.sealLog[i].from, st.sealLog[i].seq)).size() == st.sealLog.length(),
    st.wire.filter(f => f.kind == "rec").subseteq(st.sealLog.indices().map(i => st.sealLog[i])),
  }

  // The records a side keeps stay within the window and the ack-only
  // allowance, no message was sealed beyond the window, and every message its
  // application sent was sealed: the sender waits rather than drops.
  pure def windowBoundIn(st: State): bool = and {
    st.overWindow == 0,
    SIDES.forall(s => and {
      keptBytes(st, s) <= WINDOW + SLACK,
      st.sealLog.indices().map(i => st.sealLog[i]).filter(r => r.from == s and r.payload > 0)
        .map(r => r.payload) == 1.to(st.nextMsg.get(s) - 1),
    }),
  }

  // A gap or a record that doesn't open closes the transport it came on, and
  // doesn't end the channel.
  pure def gapClosesOnlyTransportIn(st: State): bool =
    not(st.badEnded) and st.badOn.forall(b => not(st.open.get(b._2).get(b._1)))

  // Between these two sides, which follow the protocol, a channel ends only
  // for the host's own reasons or an abort answering r1: nothing the network
  // or the attacker does makes an authenticated error.
  pure def noProtocolErrorsIn(st: State): bool = st.endReasons.subseteq(Set("host", "abort r1"))

  // No side tries to open a record off a transport it doesn't use for records:
  // the host's after its switch, the device's after its r3 and before r4.
  pure def noStaleReadsIn(st: State): bool = st.staleReads == Set()

  // On a transport the device resumed on, the host writes records only after
  // r4, and the device only after it took r4.
  pure def r4FirstIn(st: State): bool =
    2.to(ALL_T).forall(t => and {
      val h = st.sentOn.get(t).get("H")
      h.indices().forall(i => h[i] == "rec" implies listHas(h.slice(0, i), "r4")),
      val d = st.sentOn.get(t).get("D")
      d.indices().forall(i => d[i] == "rec" implies listHas(d.slice(0, i), "r4taken")),
    })

  pure def safetyIn(st: State): bool = and {
    exactlyOnceInOrderIn(st), recordsInOrderIn(st), ackedNotLostIn(st), nonceUniqueIn(st),
    windowBoundIn(st), gapClosesOnlyTransportIn(st), noStaleReadsIn(st), r4FirstIn(st),
  }

  val exactlyOnceInOrder: bool = exactlyOnceInOrderIn(st)
  val recordsInOrder: bool = recordsInOrderIn(st)
  val ackedNotLost: bool = ackedNotLostIn(st)
  val nonceUnique: bool = nonceUniqueIn(st)
  val windowBound: bool = windowBoundIn(st)
  val gapClosesOnlyTransport: bool = gapClosesOnlyTransportIn(st)
  val noStaleReads: bool = noStaleReadsIn(st)
  val r4First: bool = r4FirstIn(st)
  val noProtocolErrors: bool = noProtocolErrorsIn(st)
  val safety: bool = safetyIn(st)
  val allSafety: bool = safety and noProtocolErrors

  // Recovery, as one bounded schedule: in a state where both sides keep the
  // channel, if the network is calm from here on (`settle`), the device ends
  // up live on the host's transport, both applications have every message, and
  // the invariants still hold.
  val recoverable: bool =
    (st.keeps and st.devState != "ended") implies {
      val s2 = settle(st)
      and { s2.keeps, s2.devState == "live", s2.hostCur == s2.devCur, allDelivered(s2), safetyIn(s2), noProtocolErrorsIn(s2) }
    }

  // ---------------------------------------------------------------------------
  // Witnesses (`quint run --witnesses`): the paths the invariants are about
  // ---------------------------------------------------------------------------

  val reachAllDelivered: bool = allDelivered(st)
  // ... after a resumption, or a gap, that came before the last message.
  val reachDeliveredAfterResume: bool = allDelivered(st) and st.resumedShort
  val reachDeliveredAfterGap: bool = allDelivered(st) and st.gapShort
  val reachTwoResumptions: bool = st.resumptions >= 2
  val reachGap: bool = st.gaps >= 1
  val reachRejected: bool = st.rejected >= 1
  val reachWindowFull: bool = SIDES.exists(s => alive(st, s) and not(fits(st, s)) and st.nextMsg.get(s) <= MSGS)
  // Neither side may send even an ack-only record.
  val reachBothAtCap: bool = st.keeps and st.devState != "ended" and
    SIDES.forall(s => keptBytes(st, s) + ACK_SIZE > WINDOW + SLACK)
  val reachStaleDropped: bool = st.staleDropped >= 1
  val reachLateR3Refused: bool = st.lateR3Refused >= 1
  val reachHostEnded: bool = not(st.keeps)
  val reachDeviceGaveUp: bool = st.devState == "ended"
  val reachSealedDetached: bool = st.sealedDetached
}

// The model of the spec, and the broken variants.
module record_ok { import record(BUG = "none").* }
module record_reseal { import record(BUG = "reseal").* }
module record_alterResent { import record(BUG = "alterResent").* }
module record_acceptGap { import record(BUG = "acceptGap").* }
module record_acceptDup { import record(BUG = "acceptDup").* }
module record_windowDrop { import record(BUG = "windowDrop").* }
module record_ignoreWindow { import record(BUG = "ignoreWindow").* }
module record_transportQueue { import record(BUG = "transportQueue").* }
module record_endOnGap { import record(BUG = "endOnGap").* }
module record_readOld { import record(BUG = "readOld").* }
module record_recordsBeforeR4 { import record(BUG = "recordsBeforeR4").* }
module record_keepBelowNext { import record(BUG = "keepBelowNext").* }
