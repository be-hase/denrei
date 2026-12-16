// Scenarios for record.qnt: each drives one path of the record layer or of a
// resumption step by step and checks the invariants on the way. Run with
// `quint test --max-samples=100 record_test.qnt`.
//
// Transport 1 is the handshake's; a resumption uses the next one. `ok` checks
// every safety invariant. The scenarios of the broken variants are in
// record_bugs_test.qnt.
module record_test {
  import record(BUG = "none").* from "./record"

  val ok: bool = allSafety

  def got(s: str): List[int] = st.received.get(s)

  // The device resumes on transport t: r1, r2, r3 and r4 arrive in order.
  run resumeOn(t: int): bool =
    devResume
      .then(deliver(t, "H", 0))
      .then(deliver(t, "D", 0))
      .then(deliver(t, "H", 0))
      .then(deliver(t, "D", 0))

  // Messages go both ways and are acknowledged.
  run deliveryTest =
    initWith(8)
      .then(sendMsg("H")).then(sendMsg("H")).then(sendMsg("D"))
      .then(deliver(1, "D", 0)).then(deliver(1, "D", 0)).then(deliver(1, "H", 0))
      .expect(ok and got("D") == [1, 2] and got("H") == [1])
      .then(sendAck("D")).then(deliver(1, "H", 0))
      .expect(ok and st.kept.get("H") == List())
      .then(sendAck("H")).then(deliver(1, "D", 0))
      .expect(ok and st.kept.get("D") == List() and st.kept.get("H").length() == 1)   // H's own ack-only

  // The connection breaks with records on the way; the device resumes, and
  // the host sends them again.
  run resumeTest =
    initWith(8)
      .then(sendMsg("H")).then(sendMsg("H"))
      .then(breakTransport(1))
      .expect(ok and st.devState == "detached" and st.keeps)
      .then(resumeOn(2))
      .expect(ok and st.devState == "live" and st.hostCur == 2 and st.resumptions == 1)
      .then(deliver(2, "D", 0)).then(deliver(2, "D", 0))
      .expect(ok and got("D") == [1, 2])

  // A lost record before a later one is a gap: the transport closes, the
  // channel doesn't, and the resumption brings the missing record.
  run gapTest =
    initWith(8)
      .then(sendMsg("H")).then(sendMsg("H"))
      .then(drop(1, "D", 0))
      .then(deliver(1, "D", 0))
      .expect(ok and st.gaps == 1 and st.devState == "detached" and st.keeps
              and st.endReasons == Set() and got("D") == List())
      .then(resumeOn(2))
      .then(deliver(2, "D", 0)).then(deliver(2, "D", 0))
      .expect(ok and got("D") == [1, 2])

  // A record that doesn't open closes the transport, not the channel.
  run forgedTest =
    initWith(8)
      .then(injectFrame(1, "D", { ...NO_FRAME, kind: "rec", from: "H", seq: 0, payload: 1 }))
      .then(deliver(1, "D", 0))
      .expect(ok and st.rejected == 1 and st.devState == "detached" and st.keeps and got("D") == List())

  // A record sent back to the side that sealed it doesn't open either.
  run reflectedTest =
    initWith(8)
      .then(sendMsg("D"))
      .then(injectFrame(1, "D", { ...NO_FRAME, kind: "rec", from: "D", seq: 0, payload: 1, auth: true }))
      .then(deliver(1, "D", 0))
      .expect(ok and st.rejected == 1 and got("D") == List())

  // A record that comes twice is taken once.
  run duplicateTest =
    initWith(8)
      .then(sendMsg("H"))
      .then(duplicate(1, "D", 0))
      .then(deliver(1, "D", 0)).then(deliver(1, "D", 0))
      .expect(ok and got("D") == [1] and st.devState == "live" and st.gaps == 0)

  // Moving to another transport while the old one still works: the device
  // closes the old one when it sends r3 and the host when it switches, and
  // what is still on it isn't read. The record comes again on the new one.
  run switchTest =
    initWith(8)
      .then(sendMsg("H"))
      .then(devResume)
      .then(deliver(2, "H", 0)).then(deliver(2, "D", 0))
      .expect(ok and not(st.open.get(1).get("D")) and st.devPhase == "r3")
      .then(deliver(2, "H", 0))
      .expect(ok and not(st.open.get(1).get("H")) and st.hostCur == 2)
      .then(deliver(1, "D", 0))
      .expect(ok and got("D") == List() and st.staleDropped == 1)
      .then(deliver(2, "D", 0)).then(deliver(2, "D", 0))
      .expect(ok and got("D") == [1] and st.devState == "live")

  // A record the device already has is sent again from next_d on, not before.
  run resendFromNextTest =
    initWith(8)
      .then(sendMsg("H")).then(deliver(1, "D", 0))
      .then(sendMsg("H"))
      .then(breakTransport(1))
      .then(resumeOn(2))
      .expect(ok and st.streams.get(2).get("D").length() == 1)
      .then(deliver(2, "D", 0))
      .expect(ok and got("D") == [1, 2])

  // The device gives up an attempt after its r3 and resumes again; the first
  // attempt's r3 arrives after the second moved the channel, and is refused.
  run lateR3Test =
    initWith(8)
      .then(sendMsg("H"))
      .then(devResume)
      .then(deliver(2, "H", 0)).then(deliver(2, "D", 0))
      .then(devTimeout)
      .expect(ok and st.devState == "detached")
      .then(resumeOn(3))
      .expect(ok and st.hostCur == 3 and st.moved == 2)
      .then(deliver(2, "H", 0))
      .expect(ok and st.lateR3Refused == 1 and st.hostCur == 3)
      .then(deliver(3, "D", 0))
      .expect(ok and got("D") == [1])

  // The host doesn't keep the channel any more (a restart, a revocation): it
  // answers r1 with an abort, and the device gives the channel up.
  run hostEndedTest =
    initWith(8)
      .then(sendMsg("H"))
      .then(breakTransport(1))
      .then(hostEnds)
      .then(devResume)
      .then(deliver(2, "H", 0)).then(deliver(2, "D", 0))
      .expect(ok and st.devState == "ended" and st.endReasons == Set("host", "abort r1"))

  // The channel ends between r2 and r3: the r3 is refused, its transport closed.
  run hostEndedBeforeR3Test =
    initWith(8)
      .then(devResume)
      .then(deliver(2, "H", 0)).then(deliver(2, "D", 0))
      .then(hostEnds)
      .then(deliver(2, "H", 0))
      .expect(ok and not(st.open.get(2).get("H")) and st.hostCur == 0)
      .then(deliver(2, "D", 0))
      .expect(ok and st.devState == "detached")   // an abort after r3: the channel is kept

  // r1 is only the first frame on a connection: a second one closes it, also
  // once the channel has ended.
  run secondR1Test =
    initWith(8)
      .then(devResume)
      .then(duplicate(2, "H", 0))
      .then(deliver(2, "H", 0))
      .then(hostEnds)
      .then(deliver(2, "H", 0))
      .expect(ok and not(st.open.get(2).get("H")) and st.sentOn.get(2).get("H") == ["r2"])

  // A frame that doesn't belong on a new connection closes it without an
  // abort, which the device would take as the answer to its r1.
  run recordBeforeR1Test =
    initWith(8)
      .then(sendMsg("D"))
      .then(devResume)
      .then(injectFrame(2, "H", { ...NO_FRAME, kind: "rec", from: "D", seq: 0, payload: 1, auth: true }))
      .then(deliver(2, "H", 1))
      .expect(ok and not(st.open.get(2).get("H")) and st.streams.get(2).get("D") == List())
      .then(noticeClose(2, "D"))
      .expect(ok and st.devState == "live" and st.devCur == 1)

  // An attacker may carry a later attempt over an older connection the device
  // has left, whose host end is still open: the host moves from transport 3 to
  // 2, and reads there, while the device is on 4. Nothing is lost.
  run relayedAttemptTest =
    initWith(8)
      .then(devResume).then(drop(2, "H", 0)).then(devTimeout)
      .then(resumeOn(3))
      .expect(ok and st.hostCur == 3)
      .then(devResume).then(drop(4, "H", 0))
      .then(injectFrame(2, "H", { ...NO_FRAME, kind: "r1", from: "D", att: 3 }))
      .then(deliver(2, "H", 0))
      .then(injectFrame(4, "D", { ...NO_FRAME, kind: "r2", from: "H", auth: true, att: 3, hn: 2 }))
      .then(deliver(4, "D", 0))
      .then(injectFrame(2, "H", { ...NO_FRAME, kind: "r3", from: "D", auth: true, att: 3, hn: 2 }))
      .then(deliver(2, "H", 0))
      .expect(ok and st.hostCur == 2)
      .then(injectFrame(4, "D", { ...NO_FRAME, kind: "r4", from: "H", auth: true, att: 3, hn: 2 }))
      .then(deliver(4, "D", 0))
      .then(sendMsg("D"))
      .then(injectFrame(2, "H", { ...NO_FRAME, kind: "rec", from: "D", auth: true, seq: 0, payload: 1 }))
      .then(deliver(2, "H", 0))
      .expect(ok and got("H") == [1] and st.devCur == 4 and recoverable)

  // A forged abort answering r1 makes the device give the channel up.
  run forgedAbortBeforeR3Test =
    initWith(8)
      .then(breakTransport(1))
      .then(devResume)
      .then(injectFrame(2, "D", { ...NO_FRAME, kind: "abort", from: "H" }))
      .then(deliver(2, "D", 0))
      .expect(ok and st.devState == "ended" and st.endReasons == Set("abort r1"))

  // One after r3 closes only the transport.
  run forgedAbortAfterR3Test =
    initWith(8)
      .then(breakTransport(1))
      .then(devResume)
      .then(deliver(2, "H", 0)).then(deliver(2, "D", 0))
      .then(injectFrame(2, "D", { ...NO_FRAME, kind: "abort", from: "H" }))
      .then(deliver(2, "D", 0))
      .expect(ok and st.devState == "detached" and st.keeps)

  // What an honest peer never sends, but authenticates: an ack, a next_h or a
  // next_d above what was sent. Each ends the channel on the side that sees it.
  run ackTooHighTest =
    initWith(8)
      .then(injectFrame(1, "D", { ...NO_FRAME, kind: "rec", from: "H", seq: 0, ack: 1, auth: true }))
      .then(deliver(1, "D", 0))
      .expect(safety and not(noProtocolErrors) and st.devState == "ended" and st.endReasons == Set("ack"))

  run nextHTooHighTest =
    initWith(8)
      .then(devResume)
      .then(injectFrame(2, "D", { ...NO_FRAME, kind: "r2", from: "H", att: 1, hn: 1, n: 1, auth: true }))
      .then(deliver(2, "D", 0))
      .expect(safety and not(noProtocolErrors) and st.devState == "ended" and st.endReasons == Set("next_h"))

  run nextDTooHighTest =
    initWith(8)
      .then(devResume)
      .then(deliver(2, "H", 0))
      .then(injectFrame(2, "H", { ...NO_FRAME, kind: "r3", from: "D", att: 1, hn: 1, n: 1, auth: true }))
      .then(deliver(2, "H", 0))
      .expect(safety and not(noProtocolErrors) and not(st.keeps) and st.endReasons == Set("next_d") and not(st.open.get(2).get("H")))

  // The window is full: the application waits; an acknowledgement makes room.
  run windowTest =
    initWith(8)
      .then(sendMsg("H")).then(sendMsg("H"))
      .expect(ok and not(fits(st, "H")))
      .then(deliver(1, "D", 0)).then(deliver(1, "D", 0))
      .then(sendAck("D")).then(deliver(1, "H", 0))
      .then(sendMsg("H")).then(deliver(1, "D", 0))
      .expect(ok and got("D") == [1, 2, 3])

  // Both sides keep a full window and the whole ack-only allowance, and
  // nothing was acknowledged: neither may send an ack-only record. The first
  // resumption delivers what was kept, but a side that would acknowledge it
  // closes the transport; the next one's next_h and next_d acknowledge it.
  run capTest =
    initWith(8)
      .then(sendMsg("H")).then(sendMsg("H")).then(sendMsg("D")).then(sendMsg("D"))
      .then(sendAck("H")).then(sendAck("H")).then(sendAck("D")).then(sendAck("D"))
      .then(breakTransport(1))
      .expect(ok and reachBothAtCap and recoverable)
      .then(resumeOn(2))
      .then(deliver(2, "D", 0)).then(deliver(2, "D", 0)).then(deliver(2, "D", 0)).then(deliver(2, "D", 0))
      .then(deliver(2, "H", 0)).then(deliver(2, "H", 0)).then(deliver(2, "H", 0)).then(deliver(2, "H", 0))
      .expect(ok and got("D") == [1, 2] and got("H") == [1, 2] and reachBothAtCap)
      .then(sendAck("D"))
      .expect(ok and st.devState == "detached" and st.keeps)
      .then(resumeOn(3))
      .expect(ok and st.kept.get("H") == List() and st.kept.get("D") == List())
      .then(sendMsg("H")).then(deliver(3, "D", 0))
      .expect(ok and got("D") == [1, 2, 3])
}
