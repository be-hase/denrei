// The broken variants of record.qnt: for each, a scenario in which the
// invariant meant to catch it fails. Run with
// `quint test --main=record_bugs_test --max-samples=1 record_bugs_test.qnt`.
module record_bugs_test {
  import record(BUG = "reseal") as Reseal from "./record"
  import record(BUG = "alterResent") as AlterResent from "./record"
  import record(BUG = "acceptGap") as AcceptGap from "./record"
  import record(BUG = "acceptDup") as AcceptDup from "./record"
  import record(BUG = "windowDrop") as WindowDrop from "./record"
  import record(BUG = "ignoreWindow") as IgnoreWindow from "./record"
  import record(BUG = "transportQueue") as TransportQueue from "./record"
  import record(BUG = "endOnGap") as EndOnGap from "./record"
  import record(BUG = "readOld") as ReadOld from "./record"
  import record(BUG = "recordsBeforeR4") as RecordsBeforeR4 from "./record"
  import record(BUG = "keepBelowNext") as KeepBelowNext from "./record"

  // A record sent again is sealed again: caught with the same ack and with another.
  run resealTest =
    Reseal::initWith(8)
      .then(Reseal::sendMsg("H"))
      .then(Reseal::devResume)
      .then(Reseal::deliver(2, "H", 0)).then(Reseal::deliver(2, "D", 0))
      .expect(Reseal::safety)
      .then(Reseal::deliver(2, "H", 0))
      .expect(not(Reseal::nonceUnique) and Reseal::windowBound)

  run resealOtherAckTest =
    Reseal::initWith(8)
      .then(Reseal::sendMsg("H")).then(Reseal::sendMsg("D")).then(Reseal::deliver(1, "H", 0))
      .then(Reseal::devResume)
      .then(Reseal::deliver(2, "H", 0)).then(Reseal::deliver(2, "D", 0))
      .expect(Reseal::safety)
      .then(Reseal::deliver(2, "H", 0))
      .expect(not(Reseal::nonceUnique))

  // A record is changed when it is sent again, without another sealing.
  run alterResentTest =
    AlterResent::initWith(8)
      .then(AlterResent::sendMsg("H"))
      .then(AlterResent::devResume)
      .then(AlterResent::deliver(2, "H", 0)).then(AlterResent::deliver(2, "D", 0))
      .expect(AlterResent::safety)
      .then(AlterResent::deliver(2, "H", 0))
      .expect(not(AlterResent::nonceUnique))
      .then(AlterResent::deliver(2, "D", 0)).then(AlterResent::deliver(2, "D", 0))
      .expect(AlterResent::reachRejected and AlterResent::st.keeps)   // it doesn't open

  // An ack-only record is lost, and the message after it is taken.
  run acceptGapTest =
    AcceptGap::initWith(8)
      .then(AcceptGap::sendAck("H")).then(AcceptGap::sendMsg("H"))
      .then(AcceptGap::drop(1, "D", 0))
      .expect(AcceptGap::safety)
      .then(AcceptGap::deliver(1, "D", 0))
      .expect(not(AcceptGap::recordsInOrder) and AcceptGap::exactlyOnceInOrder)

  run acceptDupTest =
    AcceptDup::initWith(8)
      .then(AcceptDup::sendMsg("H")).then(AcceptDup::duplicate(1, "D", 0))
      .then(AcceptDup::deliver(1, "D", 0))
      .expect(AcceptDup::safety)
      .then(AcceptDup::deliver(1, "D", 0))
      .expect(not(AcceptDup::exactlyOnceInOrder) and not(AcceptDup::recordsInOrder))

  run windowDropTest =
    WindowDrop::initWith(8)
      .then(WindowDrop::sendMsg("H")).then(WindowDrop::sendMsg("H"))
      .expect(WindowDrop::safety)
      .then(WindowDrop::sendMsg("H"))
      .expect(not(WindowDrop::windowBound))

  run ignoreWindowTest =
    IgnoreWindow::initWith(8)
      .then(IgnoreWindow::sendMsg("H")).then(IgnoreWindow::sendAck("H"))
      .expect(IgnoreWindow::safety)
      .then(IgnoreWindow::sendMsg("H"))
      .expect(not(IgnoreWindow::windowBound))

  // A message counted received waits in the transport's queue, and is lost with it.
  run transportQueueTest =
    TransportQueue::initWith(8)
      .then(TransportQueue::sendMsg("H"))
      .expect(TransportQueue::safety)
      .then(TransportQueue::deliver(1, "D", 0))
      .expect(not(TransportQueue::ackedNotLost))
      .then(TransportQueue::breakTransport(1))
      .expect(not(TransportQueue::ackedNotLost))

  run endOnGapTest =
    EndOnGap::initWith(8)
      .then(EndOnGap::sendMsg("H")).then(EndOnGap::sendMsg("H"))
      .then(EndOnGap::drop(1, "D", 0))
      .expect(EndOnGap::safety)
      .then(EndOnGap::deliver(1, "D", 0))
      .expect(not(EndOnGap::gapClosesOnlyTransport))

  // The old transport is read after r3: caught whether the record is taken,
  // is a gap or doesn't open.
  run readOldStart =
    ReadOld::initWith(8)
      .then(ReadOld::sendMsg("H")).then(ReadOld::sendMsg("H"))
      .then(ReadOld::devResume)
      .then(ReadOld::deliver(2, "H", 0)).then(ReadOld::deliver(2, "D", 0))
      .expect(ReadOld::safety)

  run readOldTest =
    readOldStart.then(ReadOld::deliver(1, "D", 0)).expect(not(ReadOld::noStaleReads))

  run readOldGapTest =
    readOldStart.then(ReadOld::deliver(1, "D", 1)).expect(not(ReadOld::noStaleReads) and ReadOld::reachGap)

  run readOldForgedTest =
    readOldStart
      .then(ReadOld::injectFrame(1, "D", { ...ReadOld::NO_FRAME, kind: "rec", from: "H", seq: 0, payload: 1 }))
      .then(ReadOld::deliver(1, "D", 2))
      .expect(not(ReadOld::noStaleReads) and ReadOld::reachRejected)

  run recordsBeforeR4Test =
    RecordsBeforeR4::initWith(8)
      .then(RecordsBeforeR4::sendMsg("H"))
      .then(RecordsBeforeR4::devResume)
      .then(RecordsBeforeR4::deliver(2, "H", 0)).then(RecordsBeforeR4::deliver(2, "D", 0))
      .expect(RecordsBeforeR4::safety)
      .then(RecordsBeforeR4::deliver(2, "H", 0))
      .expect(not(RecordsBeforeR4::r4First))

  // next_h and next_d don't count as acknowledgements: with both sides at the
  // ack-only cap, no later resumption gets the channel going again.
  run keepBelowNextTest =
    KeepBelowNext::initWith(8)
      .then(KeepBelowNext::sendMsg("H")).then(KeepBelowNext::sendMsg("H"))
      .then(KeepBelowNext::sendMsg("D")).then(KeepBelowNext::sendMsg("D"))
      .then(KeepBelowNext::sendAck("H")).then(KeepBelowNext::sendAck("H"))
      .then(KeepBelowNext::sendAck("D"))
      .expect(KeepBelowNext::safety and KeepBelowNext::recoverable)
      .then(KeepBelowNext::sendAck("D"))
      .expect(KeepBelowNext::safety and not(KeepBelowNext::recoverable))
}
