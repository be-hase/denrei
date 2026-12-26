// Scenarios for lifecycle.qnt: each drives one path of the lifecycle step by step
// and checks the invariants on the way. Run with `quint test lifecycle_test.qnt`.
//
// Command ids count from 1 in the order commands are sent, and approval numbers
// from 1. `ok` checks every invariant (allInvariants).
module lifecycle_test {
  import lifecycle.* from "./lifecycle"

  // A command's fields, all optional ones left out.
  // A launch.start is a Codex one.
  pure val V: View = {
    session: "s1", launch: 1, epoch: -1, afterAt: -1, gen: -1,
    n: 0, digest: -1, allow: true, claude: false, settings: 1, interrupt: false,
  }

  val ok: bool = allInvariants
  // Devices are never told a conversation was let go of: the session shows
  // where it is.
  val noReleasedNotice: bool = st.notices.forall(n => n._2 != "session.released")

  def instrState(id: int): InstrState = st.instrs.get(id).state

  def L1: Launch = st.launches.get(1)

  // Where the tests of an ordinary session start: s1 is a Codex session d1
  // launched (launch 3), rc on in epoch 1, and its first turn runs. Command ids
  // and the other launches start from 1.
  pure val ON: State =
    { ...INIT,
      now: 2,
      sessions: INIT.sessions.set("s1", { ...launchedIdle(3), epochStart: 2, turn: Running, gen: 1,
                                          stopWaiting: false }),
      launches: INIT.launches.set(3, { ...launchedBound(3, "s1", false), prompt: 0 }),
      instrs: Map(0 -> { ...launchedPrompt(0, "s1", 0), launch: 3, gen: 1 }),
      queuedCount: Map(0 -> 1),
      deliverCount: Map(0 -> 1),
    }
  action initOn: bool = st' = ON

  // Its turn ends: it waits for an instruction.
  run onAndWaitingTest =
    initOn.expect(ok)
      .then(finishTurn("s1"))
      .expect(ok and sess(st, "s1").stopWaiting and sess(st, "s1").epoch == 1)

  // An instruction is queued and given to the waiting thread: a device turn.
  run deliverTest =
    onAndWaitingTest
      .then(send("d1", Prompt, false, V)).expect(ok)
      .then(receiveChannel("d1")).expect(ok and instrState(1) == Queued)
      .then(deliver("s1"))
      .expect(ok and instrState(1) == Delivered and sess(st, "s1").turn == Running)
      .then(preToolUse("s1"))
      .expect(ok and st.instrs.get(1).acked)

  // A retry after a reconnect, and the same command again as a sealed message:
  // queued once.
  run retryTest =
    onAndWaitingTest
      .then(send("d1", Prompt, true, { ...V, epoch: 1, afterAt: 2 }))
      .then(flush("d1"))
      .then(receiveChannel("d1")).expect(ok and instrState(1) == Queued)
      .then(reconnect("d1"))
      .then(flush("d1"))
      .then(receiveChannel("d1"))
      .then(receiveSealedId(1))
      .expect(ok and st.queuedCount.get(1) == 1 and st.effects.get(1) == 1)

  // Before this epoch began, stale, or the queue full: rejected.
  // (`confirm` brings the results to the device, so its outbox sends nothing again.)
  run rejectTest =
    init
      .then(send("d1", Prompt, false, V))        // 1: before the epoch began
      .then(send("d2", LaunchStart, false, V))   // 2
      .then(receiveChannel("d2"))
      .then(tick)
      .then(launchBind(1, "s1"))
      .then(deliver("s1"))
      .then(receiveChannel("d1")).expect(ok and not(st.instrs.keys().contains(1)))
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, V))        // 3
      .then(tick).then(tick).then(tick).then(tick)
      .then(receiveChannel("d1")).expect(ok and not(st.instrs.keys().contains(3)))  // stale
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, V))        // 4
      .then(send("d1", Prompt, false, V))        // 5
      .then(send("d1", Prompt, false, V))        // 6: over queueLimit
      .then(receiveChannel("d1")).then(receiveChannel("d1")).then(receiveChannel("d1"))
      .expect(ok and sess(st, "s1").queue == List(4, 5) and not(st.instrs.keys().contains(6)))

  // An approval allowed from a device with its digest; a wrong digest first.
  run deviceAllowTest =
    initOn
      .then(permissionRequest("s1"))
      .expect(ok and sess(st, "s1").turn == AwaitingApproval)
      .then(send("d1", Decide, true, { ...V, n: 1, digest: 0 }))
      .then(receiveSealedId(1))
      .expect(ok and st.approvals.get(1).state == Pending)
      .then(send("d1", Decide, true, { ...V, n: 1, digest: digestOf(1) }))
      .then(receiveSealedId(2))
      .expect(ok and st.approvals.get(1).state == Allowed and st.approvals.get(1).answer == "allow"
              and not(st.approvals.get(1).final) and sess(st, "s1").turn == Running)
      .then(itemEnds("s1", true))
      .expect(ok and st.approvals.get(1).ran and st.approvals.get(1).by == "d1" and reachDeviceAllowRan
              and st.approvals.get(1).state == Allowed and st.approvals.get(1).final)
  run deviceAllowOnceTest = deviceAllowTest.then(terminalAnswers("s1", false).fail())

  // A device allows, but the daemon's last check before applying it fails (the
  // files changed): the request closes, and the turn goes on.
  run deviceAllowCheckFailsTest =
    initOn
      .then(permissionRequest("s1"))
      .then(send("d1", Decide, false, { ...V, n: 1, digest: digestOf(1) }))
      .then(receiveChannelWith("d1", false))
      .expect(ok and st.approvals.get(1).state == Expired and sess(st, "s1").turn == Running)

  // The time devices had runs out: a late decision changes nothing.
  run approvalTimeoutTest =
    initOn
      .then(permissionRequest("s1"))
      .then(approvalDeviceClose("s1"))
      .expect(ok and st.approvals.get(1).state == Expired and sess(st, "s1").turn == Running)
      .then(send("d1", Decide, false, { ...V, n: 1, digest: digestOf(1) }))
      .then(receiveChannel("d1"))
      .expect(ok and st.approvals.get(1).state == Expired and st.approvals.get(1).by == "daemon")

  // A terminal that has the thread open answers first: allowed, the tool runs;
  // denied, it doesn't. A device's decision after it changes nothing.
  run terminalAllowsTest =
    initOn
      .then(permissionRequest("s1"))
      .then(send("d1", Decide, false, { ...V, n: 1, digest: digestOf(1), allow: false }))
      .then(terminalAnswers("s1", true))
      .expect(ok and st.approvals.get(1).state == AtPc and sess(st, "s1").turn == Running)
      .then(receiveChannel("d1"))
      .expect(ok and st.approvals.get(1).state == AtPc and st.approvals.get(1).answers == 0)
      .then(itemEnds("s1", true))
      .expect(ok and reachPcAllow and st.approvals.get(1).state == AtPc)

  run terminalDeniesTest =
    initOn
      .then(permissionRequest("s1"))
      .then(terminalAnswers("s1", false))
      .expect(ok and reachPcDeny and sess(st, "s1").turn == Running)
      .then(itemEnds("s1", true).fail())

  // A turn begun at the Mac: what closes for devices unanswered stays the
  // terminal's to answer, and nothing the daemon shows changes with it.
  run macApprovalExpires =
    onAndWaitingTest
      .then(localTurnStart("s1"))
      .then(permissionRequest("s1"))
      .then(approvalDeviceClose("s1"))
      .expect(ok and st.approvals.get(1).state == Expired and st.approvals.get(1).answer == ""
              and sess(st, "s1").turn == Running)
  run macApprovalStaysOpenTest = macApprovalExpires.then(itemEnds("s1", true).fail())
  run terminalAllowsAfterExpiryTest =
    macApprovalExpires
      .then(terminalAnswers("s1", true))
      .then(itemEnds("s1", true))
      .expect(ok and reachPcAfterExpiry and st.approvals.get(1).state == Expired)
  run terminalDeniesAfterExpiryTest =
    macApprovalExpires
      .then(terminalAnswers("s1", false))
      .expect(ok and reachPcDeny and st.approvals.get(1).state == Expired)

  // With the turn over, Codex has the request answered: nobody answers it.
  run terminalAfterTurnTest =
    macApprovalExpires
      .then(finishTurn("s1"))
      .then(terminalAnswers("s1", true).fail())

  // A device decides, but a terminal answered first: the end of the request's
  // item tells, and the decision becomes one made at the PC.
  run terminalBeforeDeviceAllowTest =
    initOn
      .then(permissionRequest("s1"))
      .then(send("d1", Decide, false, { ...V, n: 1, digest: digestOf(1) }))
      .then(receiveChannel("d1"))
      .then(terminalAnswers("s1", false))
      .expect(ok and st.approvals.get(1).state == Allowed and not(st.approvals.get(1).final))
      .then(itemEnds("s1", true))
      .expect(ok and reachPcBeforeDevice and not(st.approvals.get(1).ran))
  run terminalBeforeDeviceDenyTest =
    initOn
      .then(permissionRequest("s1"))
      .then(send("d1", Decide, false, { ...V, n: 1, digest: digestOf(1), allow: false }))
      .then(receiveChannel("d1"))
      .then(terminalAnswers("s1", true))
      .then(itemEnds("s1", true))
      .expect(ok and reachPcBeforeDevice and st.approvals.get(1).ran)

  // Which answer counted isn't told by the item's end, or the turn is over
  // before it, or the daemon restarts: the decision expires.
  run decisionUnknownTest =
    initOn
      .then(permissionRequest("s1"))
      .then(send("d1", Decide, false, { ...V, n: 1, digest: digestOf(1), allow: false }))
      .then(receiveChannel("d1"))
      .then(itemEnds("s1", false))
      .expect(ok and reachDecisionUnknown)
  run decisionAtTurnEndTest =
    initOn
      .then(permissionRequest("s1"))
      .then(send("d1", Decide, false, { ...V, n: 1, digest: digestOf(1) }))
      .then(receiveChannel("d1"))
      .then(finishTurn("s1"))
      .expect(ok and reachDecisionUnknown and not(st.approvals.get(1).ran))
  run decisionAcrossRestartTest =
    initOn
      .then(permissionRequest("s1"))
      .then(send("d1", Decide, false, { ...V, n: 1, digest: digestOf(1) }))
      .then(receiveChannel("d1"))
      .then(restart)
      .expect(ok and reachDecisionUnknown)
      .then(itemEnds("s1", true))
      .expect(ok and st.approvals.get(1).ran and st.approvals.get(1).state == Expired)

  // A turn that ends with a request still open (interrupted at the Mac)
  // closes it.
  run endOfTurnClosesApprovalTest =
    initOn
      .then(permissionRequest("s1"))
      .then(finishTurn("s1"))
      .expect(ok and st.approvals.get(1).state == Expired and sess(st, "s1").turn == Idle
              and sess(st, "s1").stopWaiting)

  // A turn begun at the Mac while an instruction is offered: it isn't claimed,
  // but for a reply to what came before it, which is dropped, it stays queued.
  run macTurnTest =
    onAndWaitingTest
      .then(send("d1", Prompt, false, { ...V, epoch: 1, afterAt: 2 }))   // 1: a reply
      .then(send("d1", Prompt, false, V))                                // 2
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(localTurnStart("s1"))
      .expect(ok and instrState(1) == Discarded and sess(st, "s1").queue == List(2)
              and sess(st, "s1").turn == Running and not(sess(st, "s1").stopWaiting))

  run macTurnHoldsQueueTest = macTurnTest.then(deliver("s1").fail())

  run macTurnEndsTest =
    macTurnTest.then(finishTurn("s1")).then(deliver("s1")).expect(ok and instrState(2) == Delivered)

  // A stop discards what is queued; one sent after it on the channel stays.
  run stopTest =
    initOn
      .then(send("d1", Prompt, false, V))   // 1
      .then(send("d1", Stop, false, { ...V, gen: 1 }))   // 2
      .then(send("d1", Prompt, false, V))   // 3
      .then(receiveChannel("d1")).then(receiveChannel("d1")).then(receiveChannel("d1"))
      .expect(ok and noQueuedAfterStop and instrState(1) == Discarded and sess(st, "s1").queue == List(3)
              and sess(st, "s1").turn == Stopping)

  // A device launches a Codex session: starting, then bound once Codex has
  // started its thread. The prompt is queued at the bind, and the daemon's
  // client of the thread starts its turn.
  run launchTest =
    init
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(1).state == Starting and instrState(1) == Held)
      .then(launchBind(1, "s2"))
      .expect(ok and sess(st, "s2").turn == Idle and sess(st, "s2").stopWaiting
              and sess(st, "s2").queue == List(1) and st.launches.get(1).state == Bound)
      .then(deliver("s2"))
      .expect(ok and instrState(1) == Delivered and sess(st, "s2").turn == Running)

  // maxLaunched (2) launches count: the next launch.start is refused.
  run launchLimitTest =
    init
      .then(send("d1", LaunchStart, false, V))
      .then(send("d1", LaunchStart, false, V))
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(launchBind(1, "s1"))
      .then(receiveChannel("d1"))
      .expect(ok and countingLaunches(st) == 2 and st.launches.get(3).state == Unused)
      // rc off of the bound one frees a place.
      .then(rcOffPc("s1"))
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(3).state == Starting)

  // End of a bound launch: the turn is stopped, the session ends once what runs
  // is known to have, and it can be closed once the stop is over. End of a
  // starting launch cancels it.
  run endTest =
    launchTest
      .then(send("d1", End, false, { ...V, launch: 1 }))
      .then(receiveChannel("d1"))
      .expect(ok and L1.state == Bound and L1.ending)
      .then(codexEnds(1))
      .expect(ok and st.launches.get(1).state == Ended and sess(st, "s2").turn == Stopping
              and not(sess(st, "s2").rc))
      .then(stopConfirmed("s2"))
      .then(idleClose("s2"))
      .expect(ok and sess(st, "s2").status == Closed)
      .then(send("d1", LaunchStart, false, V))   // 3
      .then(receiveChannel("d1"))
      .then(send("d1", End, false, { ...V, launch: 2 }))
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(2).state == Cancelled and instrState(3) == Discarded)

  // A launch that resumes a conversation binds its session again once it has
  // closed: the same session, a new epoch, and the prompt queued. Not while
  // another launch of it is bound.
  run resumeStarted =
    launchTest
      .then(send("d1", LaunchStart, false, V))   // 2
      .then(receiveChannel("d1"))

  run resumeWhileBoundTest = resumeStarted.then(launchBind(2, "s2").fail())

  run resumeBindTest =
    resumeStarted
      .then(send("d1", End, false, { ...V, launch: 1 }))
      .then(receiveChannel("d1"))
      .then(codexEnds(1))
      .then(stopConfirmed("s2"))
      .then(idleClose("s2"))
      .expect(ok and sess(st, "s2").status == Closed)
      .then(launchBind(2, "s2"))
      .expect(ok and sess(st, "s2").status == Active and sess(st, "s2").rc
              and sess(st, "s2").epoch == 2 and sess(st, "s2").queue == List(2)
              and st.launches.get(2).state == Bound)

  // A session ended at the Mac (`denrei end`) takes its launch with it, so a
  // resume of the conversation binds it again, closed or not.
  run resumeAfterRcOffTest =
    resumeStarted
      .then(finishTurn("s2"))
      .then(rcOffPc("s2"))
      .expect(ok and st.launches.get(1).state == Ended and sess(st, "s2").status == Active)
      .then(launchBind(2, "s2"))
      .expect(ok and sess(st, "s2").rc and st.launches.get(2).state == Bound)

  // session.close: refused while rc is on and while its turn is stopping; once
  // the stop is over, it closes, and a launch that resumes the conversation
  // opens it again.
  run closeTest =
    launchTest
      .then(send("d1", Close, false, { ...V, session: "s2" }))   // 2: rc on
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").status == Active)
      .then(send("d1", End, false, { ...V, launch: 1 }))   // 3
      .then(receiveChannel("d1"))
      .then(codexEnds(1))
      .then(send("d1", Close, false, { ...V, session: "s2" }))   // 4: stopping
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").status == Active and sess(st, "s2").turn == Stopping)
      .then(stopConfirmed("s2"))
      .then(send("d1", Close, false, { ...V, session: "s2" }))   // 5
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").status == Closed and st.effects.get(5) == 1)
      .then(send("d1", LaunchStart, false, V))   // 6
      .then(receiveChannel("d1"))
      .then(launchBind(2, "s2"))
      .expect(ok and sess(st, "s2").status == Active and sess(st, "s2").rc)

  // An End sent before the session's current epoch began is rejected.
  run endOldEpochTest =
    launchTest
      .then(send("d1", End, false, { ...V, session: "s2", launch: 0 }))   // 2
      .then(rcOffPc("s2"))
      .then(send("d2", LaunchStart, false, V))   // 3
      .then(receiveChannel("d2"))
      .then(launchBind(2, "s2"))
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(2).state == Bound and sess(st, "s2").rc)

  // A command result is forgotten after RESULT_TTL; the command is stale by
  // then, so a late retry has no second effect.
  run forgetTest =
    onAndWaitingTest
      .then(send("d1", Prompt, false, V))   // 1
      .then(receiveChannel("d1"))
      .then(reconnect("d1"))
      .then(tick).then(tick).then(tick).then(tick).then(tick).then(tick)
      .then(forgetResult)
      .then(flush("d1"))
      .then(receiveChannel("d1"))
      .expect(ok and st.effects.get(1) == 1 and st.queuedCount.get(1) == 1)

  // A restart while a launch is starting and a turn is stopping: the launch
  // fails, and the stop stays until the turn is over.
  run restartTestStopped =
    initOn
      .then(send("d1", Stop, false, V))
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(restart)

  run restartTest =
    restartTestStopped
      .expect(ok and sess(st, "s1").turn == Stopping and st.launches.get(1).state == Failed)
      .then(preToolUse("s1"))
      .expect(ok and sess(st, "s1").turn == Stopping)
      .then(stopConfirmed("s1"))
      .expect(ok and sess(st, "s1").turn == Idle and sess(st, "s1").gen == 1)

  // A turn begun at the Mac meanwhile ends the one that was stopping, and its
  // stop.
  run restartMacTurnTest =
    restartTestStopped
      .then(localTurnStart("s1"))
      .expect(ok and sess(st, "s1").turn == Running and sess(st, "s1").gen == 2)

  // A session purged and made again: its counters start above the old ones.
  run recreateTest =
    initOn
      .then(rcOffPc("s1"))
      .then(idleClose("s1"))
      .then(purge("s1"))
      .then(send("d1", LaunchStart, false, V))   // 1
      .then(receiveChannel("d1"))
      .then(launchBind(1, "s1"))
      .then(deliver("s1"))
      .expect(ok and sess(st, "s1").epoch == 2 and sess(st, "s1").gen == 2 and reachRecreated)

  // A stop without `gen` while idle discards what is queued, from any device;
  // with the `gen` of a turn that has ended it changes nothing.
  run idleStopTest =
    onAndWaitingTest
      .then(send("d1", Prompt, false, V))   // 1
      .then(receiveChannel("d1"))
      .then(send("d2", Stop, false, { ...V, gen: 1 }))   // 2: the turn has ended
      .then(receiveChannel("d2"))
      .expect(ok and noQueuedAfterStop and sess(st, "s1").queue == List(1))
      .then(send("d2", Stop, false, V))   // 3
      .then(receiveChannel("d2"))
      .expect(ok and noQueuedAfterStop and instrState(1) == Discarded and sess(st, "s1").queue == List())

  // A sealed reply and a sealed stop from the same device arrive the other
  // way round (sealed messages keep no order): the reply, sent first, is refused as
  // `stopped`.
  run sealedStopOvertakesReplyTest =
    initOn
      .then(send("d1", Prompt, true, { ...V, epoch: 1, afterAt: 2 }))   // 1
      .then(send("d1", Stop, true, { ...V, gen: 1 }))                   // 2
      .then(receiveSealedId(2))
      .then(receiveSealedId(1))
      .expect(ok and not(st.instrs.keys().contains(1)) and reachStoppedRefusal)

  // Sent at the same reading of the device's clock, the two can't be told
  // apart: the reply is queued.
  run sameSendTimeTest =
    initOn
      .then(send("d1", Prompt, true, { ...V, epoch: 1, afterAt: 2 }))   // 1
      .then(sendAt("d1", Stop, true, { ...V, gen: 1 }, 0))              // 2
      .then(receiveSealedId(2))
      .then(receiveSealedId(1))
      .expect(ok and sess(st, "s1").queue == List(1) and reachSameTimeOvertake)

  // A stop that changes nothing (the turn is already stopping) still records
  // its send time; one naming a turn that has ended records nothing.
  run noOpStopRecordsTest =
    initOn
      .then(send("d2", Stop, false, V))                                  // 1: stops the turn
      .then(receiveChannel("d2"))
      .then(send("d1", Prompt, true, { ...V, epoch: 1, afterAt: 2 }))   // 2
      .then(send("d1", Stop, true, { ...V, gen: 1 }))                   // 3: already stopping
      .then(receiveSealedId(3))
      .expect(ok and st.stopWindows.get("s1").contains(("d1", 2, 3)))
      .then(receiveSealedId(2))
      .expect(ok and not(st.instrs.keys().contains(2)))
      .then(stopConfirmed("s1"))
      .then(send("d1", Stop, true, { ...V, gen: 1 }))                   // 4: the turn has ended
      .then(receiveSealedId(4))
      .expect(ok and st.stopWindows.get("s1").filter(w => w._1 == "d1") == Set(("d1", 2, 3)))

  // Once a stop's window ended, its time isn't compared: a reply sent before
  // it is let in (by then, outside the model, it would be stale).
  run stopWindowTest =
    initOn
      .then(send("d1", Prompt, true, { ...V, epoch: 1, afterAt: 2 }))   // 1
      .then(send("d1", Stop, true, { ...V, gen: 1 }))                   // 2
      .then(receiveSealedId(2))
      .then(stopWindowEnds)
      .then(receiveSealedId(1))
      .expect(ok and instrState(1) == Queued)

  // A restart compares the latest stop again, for a window from the restart,
  // even one whose window had ended.
  run stopWindowRestartTest =
    initOn
      .then(send("d1", Prompt, true, { ...V, epoch: 1, afterAt: 2 }))   // 1
      .then(send("d1", Stop, true, { ...V, gen: 1 }))                   // 2
      .then(receiveSealedId(2))
      .then(stopWindowEnds)
      .then(restart)
      .then(stopConfirmed("s1"))
      .then(receiveSealedId(1))
      .expect(ok and not(st.instrs.keys().contains(1)) and reachStoppedRefusal)

  // The same across a restart with the device's clock set back below 0: the
  // stop is still stored, and the instruction sent before it refused.
  run stopWindowRestartClockBackTest =
    onAndWaitingTest
      .then(sendAt("d1", Stop, false, { ...V, session: "s1" }, -1))     // 1: sent_at -1
      .then(receiveChannel("d1"))
      .then(restart)
       .then(confirm("d1"))
      .then(sendAt("d1", Prompt, false, { ...V, session: "s1" }, -1))   // 2: sent_at -2
      .then(receiveChannel("d1"))
      .expect(ok and not(st.instrs.keys().contains(2)) and reachStoppedRefusal)

  // Revoking a device discards what it queued, and cancels its starting
  // launches; a session it launched that is bound stays.
  run revokeTest =
    onAndWaitingTest
      .then(send("d2", Prompt, false, V))       // 1
      .then(send("d2", LaunchStart, false, V))  // 2: launch 1
      .then(receiveChannel("d2")).then(receiveChannel("d2"))
      .then(send("d1", Prompt, false, V))       // 3
      .then(receiveChannel("d1"))
      .then(revoke("d2"))
      .expect(ok and instrState(1) == Discarded and sess(st, "s1").queue == List(3)
              and st.launches.get(1).state == Cancelled and instrState(2) == Discarded)

  // One queued instruction is cancelled, by another device than sent it: the next
  // one is delivered in its place.
  run cancelTest =
    onAndWaitingTest
      .then(send("d1", Prompt, false, V))       // 1
      .then(send("d1", Prompt, false, V))       // 2
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(cancelNamed("d2", "s1", 1))
      .expect(ok and instrState(1) == Discarded and sess(st, "s1").queue == List(2))
      .then(deliver("s1"))
      .expect(ok and instrState(1) == Discarded and instrState(2) == Delivered)

  // Delivered already: there is nothing to cancel.
  run cancelDeliveredTest =
    onAndWaitingTest
      .then(send("d1", Prompt, false, V))       // 1
      .then(receiveChannel("d1"))
      .then(deliver("s1"))
      .then(cancelNamed("d1", "s1", 1))
      .fail()

  // What was delivered before its device was revoked stands.
  run revokeDeliveredTest =
    onAndWaitingTest
      .then(send("d2", Prompt, false, V))       // 1
      .then(receiveChannel("d2"))
      .then(deliver("s1"))
      .then(revoke("d2"))
      .expect(ok and instrState(1) == Delivered and sess(st, "s1").turn == Running and not(reachDeliveredFromRevoked))

  run revokeBoundTest =
    init
      .then(send("d2", LaunchStart, false, V))  // 1
      .then(receiveChannel("d2"))
      .then(launchBind(1, "s2"))
      .then(revoke("d2"))
      .expect(ok and L1.state == Bound and instrState(1) == Discarded and sess(st, "s2").rc)

  // A session id purged and reused by a launch: the stops recorded for the old
  // session went with it, so the launch's prompt, sent before them, is queued.
  run purgeReuseTest =
    initOn
      .then(send("d1", LaunchStart, false, V))   // 1: launch 1
      .then(send("d1", Stop, false, V))          // 2
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(stopConfirmed("s1"))
      .then(rcOffPc("s1"))
      .then(idleClose("s1"))
      .then(purge("s1"))
      .then(launchBind(1, "s1"))
      .expect(ok and sess(st, "s1").queue == List(1))

  // ------------------------------------------------------- launch settings

  // A Codex launch bound to s2, its prompt delivered and its turn over.
  run codexIdleTest =
    init
      .then(send("d1", LaunchStart, false, { ...V, claude: false }))   // 1
      .then(receiveChannel("d1"))
      .then(launchBind(1, "s2"))
      .then(deliver("s2"))
      .then(finishTurn("s2"))
      .expect(ok and not(L1.claude) and sess(st, "s2").turn == Idle and sess(st, "s2").stopWaiting)

  // Codex: the settings show at once, and the next turn takes them. A second
  // change before that turn replaces the first. The client of the thread
  // keeps waiting meanwhile.
  run codexSettingsTest =
    codexIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 1 }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.settings == 1 and L1.taken == 0 and sess(st, "s2").stopWaiting
              and reachCodexSettingsAhead)
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 2 }))   // 3
      .then(receiveChannel("d1"))
      .expect(ok and L1.settings == 2 and L1.taken == 0)
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))                 // 4
      .then(receiveChannel("d1"))
      .then(deliver("s2"))
      .expect(ok and instrState(4) == Delivered and L1.taken == 2 and reachCodexSettingsTaken)

  // Codex: settings during a turn are taken; the turn goes on with what it
  // started with, and the next one names them.
  run codexSettingsMidTurnTest =
    launchTest
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 1 }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.settings == 1 and L1.taken == 0 and st.effects.keys().contains(2))
      .then(finishTurn("s2"))
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))                 // 3
      .then(receiveChannel("d1"))
      .then(deliver("s2"))
      .expect(ok and instrState(3) == Delivered and L1.taken == 1)

  // A daemon restart: a Codex turn under way is followed on (still
  // running), and once it ends the next instruction starts a turn. An idle
  // Codex session waits for its next instruction.
  run codexRestartTest =
    launchTest
      .then(restart)
      .expect(ok and sess(st, "s2").rc and sess(st, "s2").turn == Running
              and L1.state == Bound)
      .then(finishTurn("s2"))
      .expect(ok and sess(st, "s2").stopWaiting)
      .then(restart)
      .expect(ok and sess(st, "s2").stopWaiting)
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))                 // 2
      .then(receiveChannel("d1"))
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered)

  // A new Codex thread no turn has run in can't be opened again after a
  // restart: its launch ends, and its session goes rc off.
  run codexNeverRanRestartTest =
    init
      .then(send("d1", LaunchStart, false, { ...V, claude: false }))   // 1
      .then(receiveChannel("d1"))
      .then(launchBind(1, "s2"))
      .then(restart)
      .expect(ok and L1.state == Ended and not(sess(st, "s2").rc))

  // End during a Codex turn: the session stays connected, takes nothing, and
  // ends once what runs is known to have. A restart meanwhile changes nothing.
  run codexEndTest =
    launchTest
      .then(send("d1", End, false, { ...V, session: "s2" }))                    // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.state == Bound and L1.ending and sess(st, "s2").rc and sess(st, "s2").turn == Stopping
              and reachCodexEnding)
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))                 // 3
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").queue == List())
      .then(restart)
      .expect(ok and L1.ending and sess(st, "s2").rc)
      .then(codexEnds(1))
      .expect(ok and L1.state == Ended and not(L1.ending) and not(sess(st, "s2").rc) and reachCodexEnded)

  // End that can't be confirmed: the turn goes on, and End asked again ends it.
  run codexEndFailsTest =
    launchTest
      .then(send("d1", End, false, { ...V, session: "s2" }))                    // 2
      .then(receiveChannel("d1"))
      .then(codexEndFails(1))
      .expect(ok and L1.state == Bound and not(L1.ending) and sess(st, "s2").rc and sess(st, "s2").turn == Running
              and reachCodexEndFailed)
      .then(send("d1", End, false, { ...V, session: "s2" }))                    // 3
      .then(receiveChannel("d1"))
      .then(stopConfirmed("s2"))
      .then(codexEnds(1))
      .expect(ok and L1.state == Ended and not(sess(st, "s2").rc) and sess(st, "s2").turn == Idle)

  // ------------------------------------------- Claude Code: the daemon's process

  // A Claude launch.start for s2 (a new conversation, or the one it resumes).
  pure val C: View = { ...V, session: "s2", claude: true }

  // A Claude launch binds at once: its session is created rc on,
  // with no check turn, and the launch's prompt is queued. The daemon's
  // process is asked for; it starts, and waits for the prompt, its first turn.
  run claudeLaunchStarting =
    init
      .then(send("d1", LaunchStart, false, C))   // 1
      .then(receiveChannel("d1"))
      .expect(ok and L1.state == Bound and L1.owned and L1.held == Daemon and L1.runs == 1
              and L1.starting and L1.latestRun == 1
              and sess(st, "s2").rc
              and sess(st, "s2").queue == List(1) and not(sess(st, "s2").stopWaiting)
              and instrState(1) == Queued)

  run claudeNotStartedTest = claudeLaunchStarting.then(deliver("s2").fail())

  run claudeLaunchTest =
    claudeLaunchStarting
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and not(L1.starting) and st.live.get("s2") == 1 and sess(st, "s2").stopWaiting)
      .then(deliver("s2"))
      .expect(ok and instrState(1) == Delivered and sess(st, "s2").turn == Running)

  // Its turn over, the process waits for the next instruction, and takes it
  // as it comes.
  run claudeIdleTest =
    claudeLaunchTest
      .then(finishTurn("s2"))
      .expect(ok and sess(st, "s2").turn == Idle and sess(st, "s2").stopWaiting and L1.held == Daemon)

  run claudeNextTest =
    claudeIdleTest
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered and st.instrs.get(2).process == 1)

  // A turn Claude Code begins by itself between turns: what is sent meanwhile
  // waits for its end. During a turn it begins none, and nothing at the Mac
  // starts or answers anything in the daemon's process.
  run claudeOwnTurnTest =
    claudeIdleTest
      .then(localTurnStart("s2"))
      .expect(ok and sess(st, "s2").turn == Running and not(sess(st, "s2").stopWaiting))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and instrState(2) == Queued)
      .then(finishTurn("s2"))
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered)

  // One that begins between an offer and its claim: the claim fails, and the
  // instruction waits for the turn to end.
  run claudeOwnTurnBeforeClaimTest =
    claudeOffered
      .then(localTurnStart("s2"))
      .then(ownedClaim("s2"))
      .expect(ok and reachClaimFailed and instrState(2) == Queued)
      .then(ownedRewait("s2"))
      .then(finishTurn("s2"))
      .expect(ok and sess(st, "s2").stopWaiting)
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered)

  run claudeOneTurnTest = claudeLaunchTest.then(localTurnStart("s2").fail())
  run claudeNoTerminalAnswerTest =
    claudeLaunchTest.then(permissionRequest("s2")).then(terminalAnswers("s2", true).fail())
  // A stop interrupts the turn; the process's `result` ends it, and it waits.
  run claudeStopTest =
    claudeLaunchTest
      .then(send("d1", Stop, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").turn == Stopping)
      .then(stopConfirmed("s2"))
      .expect(ok and sess(st, "s2").turn == Idle and sess(st, "s2").stopWaiting)

  // Idle for `release_after`: the daemon lets go of the process, which is
  // `releasing` until it has exited, and then `released`. The session stays
  // rc on, and an instruction starts a process again, which takes it.
  run claudeReleasingTest =
    claudeIdleTest
      .then(ownedIdle("s2"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Released and st.live.get("s2") == 1
              and not(sess(st, "s2").stopWaiting) and sess(st, "s2").rc and reachReleasedIdle)

  run claudeReleasedTest =
    claudeReleasingTest
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released and st.live.get("s2") == 0 and reachReleasingExit
              and noReleasedNotice)

  // A process let go of exits while a terminal at the Mac, unseen by the
  // watcher, has the conversation open: the read before `released` finds
  // it, and the Mac has it, with no notice.
  run claudeReleaseExitFoundOpenTest =
    claudeIdleTest
      .then(send("d1", Release, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(macTerminal("s2"))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac and reachFoundOpen
              and noReleasedNotice and st.freeTold == Set())

  // A release of a conversation shown `released` reads the records first:
  // open elsewhere, `mac` with no command; unreadable, `releasing` until the
  // watcher's next look.
  run claudeReleaseAgainFoundOpenTest =
    claudeReleasedTest
      .then(macTerminal("s2"))
      .then(send("d1", Release, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Mac and st.freeTold == Set() and st.effects.get(2) == 1)

  run claudeReleaseAgainUnreadableTest =
    claudeReleasedTest
      .then(recordsReadable("s2"))
      .then(send("d1", Release, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Released and L1.unscanned and st.freeTold == Set()
              and not(shownReleased(st, "s2")))
      .then(recordsReadable("s2"))
      .then(ownedScan("s2"))
      .expect(ok and shownReleased(st, "s2") and st.freeTold == Set() and noReleasedNotice)

  // A process that ends by itself: the records are read before `released`.
  // Another process has the conversation open, it is the Mac's; they can't
  // be read, it is shown `releasing` until the watcher looks.
  run claudeOwnGoneFoundOpenTest =
    claudeIdleTest
      .then(macTerminal("s2"))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac and reachFoundOpen and st.live.get("s2") == 0
              and st.notices.contains(("s2", "session.exited")))

  run claudeOwnGoneUnreadableTest =
    claudeIdleTest
      .then(recordsReadable("s2"))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released and L1.unscanned and reachUnreadable and not(shownReleased(st, "s2")))
      .then(recordsReadable("s2"))
      .then(ownedScan("s2"))
      .expect(ok and shownReleased(st, "s2"))

  // The check right before a start can't read the records: nothing starts,
  // what is queued is dropped, and the conversation is shown `releasing`.
  run claudeStartUnreadableTest =
    claudeReleasedTest
      .then(recordsReadable("s2"))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and L1.held == Released and L1.unscanned and not(L1.starting) and st.live.get("s2") == 0
              and instrState(2) == Discarded and reachStartUnreadable and not(shownReleased(st, "s2")))

  run claudeStartAgainTest =
    claudeReleasedTest
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and instrState(2) == Queued and L1.held == Daemon and L1.runs == 2 and L1.starting
              and L1.latestRun == 2 and L1.firstRun == 1)
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered and reachDeliveredAfterRelease)

  // A process started for an instruction that doesn't start: what is queued
  // is dropped, and the next instruction tries again.
  run claudeStartFailsTest =
    claudeReleasedTest
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(ownedObserves(1)).then(ownedStarts(1, false))
      .expect(ok and instrState(2) == Discarded and L1.held == Released and sess(st, "s2").rc
              and st.notices.contains(("s2", "session.exited")) and st.live.get("s2") == 0)

  // An open approval keeps the process however long it waits; its wait
  // running out denies it, and the turn goes on.
  run claudeApprovalKeepsTest =
    claudeLaunchTest
      .then(permissionRequest("s2"))
      .then(ownedIdle("s2").fail())

  run claudeApprovalTimeoutTest =
    claudeLaunchTest
      .then(permissionRequest("s2"))
      .then(approvalDeviceClose("s2"))
      .expect(ok and st.approvals.get(1).state == Expired and st.approvals.get(1).answer == "deny" and sess(st, "s2").turn == Running)

  // An allow whose last check fails (the files changed): nothing to hand it
  // back to, so it is denied, and the turn goes on.
  run claudeAllowCheckFailsTest =
    claudeLaunchTest
      .then(permissionRequest("s2"))
      .then(send("d1", Decide, false, { ...C, n: 1, digest: digestOf(1) }))
      .then(receiveChannelWith("d1", false))
      .expect(ok and st.approvals.get(1).state == Expired and st.approvals.get(1).answer == "deny" and sess(st, "s2").turn == Running)

  // session.release while idle: what is queued is dropped, and the process
  // goes. `releasing` until it has exited: a release again answers
  // `releasing`, with no command for the Mac. Once it has exited, devices get
  // `session.released`, and a release again `released`, with the command.
  run releaseIdleTest =
    claudeIdleTest
      .then(send("d1", Prompt, false, C))    // 2: queued, not yet delivered
      .then(send("d1", Release, false, C))   // 3
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing and instrState(2) == Discarded and reachRelease
              and st.freeTold == Set())
      .then(send("d1", Release, false, C))   // 4
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing and st.effects.get(4) == 1 and st.freeTold == Set())
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released and noReleasedNotice
              and st.freeTold == Set())
      .then(send("d1", Release, false, C))   // 5
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Released and st.effects.get(5) == 1)

  // session.release during a turn: instructions are refused (busy) until the
  // turn ends; then the process goes, and devices are told once it is gone.
  run releaseAfterTurnTest =
    claudeLaunchTest
      .then(send("d1", Release, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.releaseAfterTurn and L1.held == Daemon and st.effects.get(2) == 1)
      .then(send("d1", Prompt, false, C))    // 3: refused
      .then(receiveChannel("d1"))
      .expect(ok and not(st.instrs.keys().contains(3)))
      .then(finishTurn("s2"))
      .expect(ok and L1.held == Releasing and not(L1.releaseAfterTurn) and not(sess(st, "s2").stopWaiting)
              and reachReleaseAfterTurn)
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released and noReleasedNotice)

  // With `interrupt`: the turn is stopped (its open approval denied) and the
  // process let go of at once. The interrupted turn's Stop still comes, and
  // waits for nothing; the exit then frees the conversation.
  run releaseInterruptTest =
    claudeLaunchTest
      .then(permissionRequest("s2"))
      .then(send("d1", Release, false, { ...C, interrupt: true }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing and sess(st, "s2").turn == Stopping
              and st.approvals.get(1).state == Denied and reachReleaseInterrupt)
      .then(stopConfirmed("s2"))
      .expect(ok and sess(st, "s2").turn == Idle and not(sess(st, "s2").stopWaiting) and L1.held == Releasing)
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released and noReleasedNotice)

  // A process that exits with its interrupted turn unreported: the turn is
  // over as it exits.
  run releaseInterruptExitTest =
    claudeLaunchTest
      .then(send("d1", Release, false, { ...C, interrupt: true }))   // 2
      .then(receiveChannel("d1"))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released and sess(st, "s2").turn == Idle and noReleasedNotice)

  // An instruction while the process is being let go of: queued, and the
  // next process is asked for at once (held `daemon` again; the release asked
  // for is done with). It starts only once the one being let go of has
  // exited, and that exit, of an older run, changes nothing else.
  run releaseThenInstruction =
    claudeIdleTest
      .then(send("d1", Release, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(send("d1", Prompt, false, C))    // 3
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Daemon and L1.starting and L1.latestRun == 2
              and st.live.get("s2") == 1 and sess(st, "s2").queue == List(3) and reachStartWhileReleasing)

  run releaseThenInstructionWaitsTest = releaseThenInstruction.then(ownedObserves(1).fail())
  run releaseThenInstructionNoDeliveryTest = releaseThenInstruction.then(deliver("s2").fail())

  // The old run exits while its replacement waits, and the replacement is
  // found open at the Mac before it starts: no process of the daemon's is
  // left for the conversation. After End and the Mac closing it, nothing
  // holds it, and a killed daemon leaves nothing behind.
  run releaseThenInstructionAtMacEndTest =
    releaseThenInstruction
      .then(macTerminal("s2"))
      .then(ownedExited("s2"))
      .expect(ok and reachStaleExit and st.live.get("s2") == 0)
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and L1.held == Mac and not(L1.starting) and instrState(3) == Queued)
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 4
      .then(receiveChannel("d1"))
      .expect(ok and L1.state == Ended and L1.held == Mac)
      .then(macTerminal("s2"))
      .then(macCloses("s2"))
      .expect(ok and L1.held == Released and shownReleased(st, "s2"))
      .then(restartKilled(true))
      .expect(ok and L1.held == Released and not(L1.leftover) and not(L1.leftoverDue) and not(reachLeftover))

  run releaseThenInstructionTest =
    releaseThenInstruction
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Daemon and L1.starting and st.live.get("s2") == 0
              and sess(st, "s2").queue == List(3) and reachStaleExit and noReleasedNotice)
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .then(deliver("s2"))
      .expect(ok and instrState(3) == Delivered and st.instrs.get(3).process == 2 and st.live.get("s2") == 2)

  // The same after an interrupted release, the interrupted turn still
  // stopping: a release again lets go at once (the turn is the old
  // process's), and the next process, which hadn't started, doesn't start:
  // checked right before, it is no longer to start.
  run releaseTwiceWhileStartingTest =
    claudeLaunchTest
      .then(send("d1", Release, false, { ...C, interrupt: true }))   // 2
      .then(receiveChannel("d1"))
      .then(send("d1", Prompt, false, C))    // 3
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Daemon and L1.starting and sess(st, "s2").turn == Stopping)
      .then(send("d1", Release, false, C))   // 4
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing and L1.starting and not(L1.releaseAfterTurn) and instrState(3) == Discarded)
      .then(stopConfirmed("s2"))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Releasing and L1.starting and reachStaleExit)
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and L1.held == Released and st.live.get("s2") == 0 and not(L1.starting) and reachStartRefused
              and not(sess(st, "s2").stopWaiting) and noReleasedNotice and st.freeTold == Set())

  // Let go of before its process started (the instruction's process was
  // still to start): it doesn't start.
  run releaseBeforeStartTest =
    claudeReleasedTest
      .then(send("d1", Prompt, false, C))    // 2
      .then(send("d1", Release, false, C))   // 3
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing and L1.starting and st.live.get("s2") == 0)
      .then(ownedObserves(1)).then(ownedStarts(1, false))
      .expect(ok and L1.held == Released and noReleasedNotice and not(L1.starting))

  // Opened at the Mac while the process is idle: it goes at once, and what
  // is queued waits, as do instructions sent while the process is ending
  // and once the session shows `mac`, up to the queue limit.
  run macOpenIdleTest =
    claudeIdleTest
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Mac and instrState(2) == Queued and reachAtMac)
      .then(send("d1", Prompt, false, C))   // 3: waits
      .then(receiveChannel("d1"))
      .expect(ok and instrState(3) == Queued and reachQueuedAtMac and not(L1.starting))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac and reachReleasedToMac and sess(st, "s2").queue == List(2, 3))
      .then(send("d1", Prompt, false, C))   // 4: the queue is full
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").queue == List(2, 3) and not(st.instrs.keys().contains(4)) and not(L1.starting))

  // Closed there: what waited starts the daemon's process, and is delivered
  // in order.
  run macCloseTest =
    macOpenIdleTest
      .then(macTerminal("s2"))
      .then(macCloses("s2"))
      .expect(ok and L1.held == Daemon and L1.starting and reachStartAfterMac)
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered and sess(st, "s2").queue == List(3) and L1.runs == 2)

  // The watcher sees only what the Mac has open.
  run macOpensOnlyWhenOpenTest = claudeIdleTest.then(macOpens("s2").fail())
  run macClosesOnlyWhenClosedTest = macOpenIdleTest.then(macCloses("s2").fail())

  // Opened at the Mac once let go of: the session shows it.
  run macOpenReleasedTest =
    claudeReleasedTest.then(macTerminal("s2")).then(macOpens("s2")).expect(ok and L1.held == Mac)

  // Opened at the Mac while the process is being let go of: the conversation
  // goes to the Mac once it has exited, and an instruction meanwhile waits
  // for it; a release then answers with no command, as the session shows
  // `mac`. Closed there again before the exit: released.
  run macOpenWhileReleasingTest =
    claudeIdleTest
      .then(send("d1", Release, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Mac)
      .then(send("d1", Prompt, false, C))    // 3: waits
      .then(receiveChannel("d1"))
      .expect(ok and instrState(3) == Queued and not(L1.starting))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac and noReleasedNotice and sess(st, "s2").queue == List(3))
      .then(send("d1", Release, false, C))   // 4: `mac`, with no command
      .then(receiveChannel("d1"))
      .expect(ok and st.effects.get(4) == 1 and st.freeTold == Set() and sess(st, "s2").queue == List(3))

  run macCloseWhileReleasingTest =
    claudeIdleTest
      .then(ownedIdle("s2"))
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .then(macTerminal("s2"))
      .then(macCloses("s2"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Released)
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released)

  // An instruction for a conversation the Mac has open, which the daemon
  // hasn't seen yet: queued, but right before the process starts the daemon
  // reads the session records, and nothing starts. The session shows `mac`,
  // and what is queued waits until it is closed there.
  run instructionWhileMacOpenTest =
    claudeReleasedTest
      .then(macTerminal("s2"))
      .then(send("d1", Prompt, false, C))    // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Daemon and L1.starting and instrState(2) == Queued)
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and L1.held == Mac and instrState(2) == Queued and st.live.get("s2") == 0
              and not(L1.starting) and reachOpenElsewhere)
      .then(macTerminal("s2"))
      .then(macCloses("s2"))
      .expect(ok and L1.held == Daemon and L1.starting and instrState(2) == Queued)

  // The Claude desktop app took a turn between two looks of the watcher: the
  // process that doesn't know of it takes no instruction. It is replaced, and
  // the next one, which does, takes it.
  run missedAtMacTest =
    claudeIdleTest
      .then(macAnswers("s2"))
      .then(send("d1", Prompt, false, C))    // 2
      .then(receiveChannel("d1"))
      .then(ownedOffer("s2")).then(ownedClaim("s2"))
      .expect(ok and L1.held == Daemon and L1.starting and instrState(2) == Queued and reachMissed)
      .then(ownedExited("s2"))
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and not(st.missed.get("s2")))
      .then(ownedOffer("s2")).then(ownedClaim("s2"))
      .expect(ok and instrState(2) == Delivered)

  // A terminal at the Mac has it and works: it is closed for the device once it
  // is done, and what waited starts the daemon's process; or at once, stopping
  // what runs, when the device asks for that.
  run atMacWorking =
    claudeIdleTest
      .then(macTerminal("s2")).then(terminalTurn("s2"))
      .then(macOpens("s2")).then(ownedExited("s2"))
      .then(send("d1", Prompt, false, C))    // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Mac and instrState(2) == Queued)
  run takeOverWhenIdleTest =
    atMacWorking
      .then(takeOver("s2", false, true))
      .expect(ok and L1.held == Mac and st.terminal.get("s2") and not(reachTookOver))
      .then(terminalTurn("s2")).then(takesOverWhenIdle("s2"))
      .expect(ok and not(st.terminal.get("s2")) and L1.held == Daemon and L1.starting and not(reachStoppedAtMac))
      .then(ownedObserves(1)).then(ownedStarts(1, true)).then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered)
  run takeOverInterruptTest =
    atMacWorking
      .then(takeOver("s2", true, false))
      .expect(ok and L1.held == Daemon and L1.starting and reachStoppedAtMac and stopsAtMacOnlyWhenAsked)
  // The device that asked is revoked before the terminal is idle: it stays open.
  run takeOverRevokedTest =
    atMacWorking
      .then(takeOverBy("d2", "s2", false, true))
      .expect(ok and st.closeWhenIdle.get("s2") == "d2")
      .then(revoke("d2"))
      .expect(ok and st.closeWhenIdle.get("s2") == "")
      .then(terminalTurn("s2")).then(takesOverWhenIdle("s2")).fail()
  run takeOverOnlyWhenAskedTest =
    atMacWorking.then(takeOver("s2", false, false)).fail()

  // Something at the Mac has it, which the watcher hasn't seen: found right
  // before the instruction is written, which waits for it.
  run macAtWriteTest =
    claudeIdleTest
      .then(send("d1", Prompt, false, C))    // 2
      .then(receiveChannel("d1"))
      .then(macTerminal("s2"))
      .then(ownedOffer("s2")).then(ownedClaim("s2"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Mac and instrState(2) == Queued and reachMacAtWrite)
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac)
      .then(macTerminal("s2")).then(macCloses("s2"))
      .expect(ok and L1.held == Daemon and L1.starting and instrState(2) == Queued)

  // The same for a process let go of before it started: the Mac has it.
  run releaseBeforeStartAtMacTest =
    claudeReleasedTest
      .then(send("d1", Prompt, false, C))    // 2
      .then(send("d1", Release, false, C))   // 3
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(macTerminal("s2"))
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and L1.held == Mac and st.live.get("s2") == 0 and noReleasedNotice)

  // Opened at the Mac while the next process waits for the one being let go
  // of: the watcher tells the daemon's process (it knows its pid) from the
  // terminal's, the next process, idle, goes at once, and it doesn't start:
  // the session shows `mac`, and the instruction waits until it is closed
  // there.
  run macOpenWhileStartingTest =
    claudeIdleTest
      .then(ownedIdle("s2"))
      .then(send("d1", Prompt, false, C))    // 2
      .then(receiveChannel("d1"))
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Mac and L1.starting and instrState(2) == Queued)
      .then(ownedExited("s2"))
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and L1.held == Mac and st.live.get("s2") == 0 and instrState(2) == Queued)

  // Opened at the Mac during a turn: the turn goes on, devices are told, and
  // instructions are queued (settings still change in place). A release
  // asked for meanwhile drops them and waits for the turn too. When the turn ends, the
  // process goes, and the session shows `mac` once it has exited.
  run macOpenMidTurnTest =
    claudeLaunchTest
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .expect(ok and L1.macOpen and L1.held == Daemon and sess(st, "s2").turn == Running
              and st.notices.contains(("s2", "session.at_mac")))
      .then(send("d1", Prompt, false, C))     // 2: queued
      .then(send("d1", Settings, false, C))   // 3
      .then(send("d1", Release, false, C))    // 4
      .then(receiveChannel("d1")).then(receiveChannel("d1")).then(receiveChannel("d1"))
      .expect(ok and instrState(2) == Discarded and L1.settings == 1 and L1.releaseAfterTurn)
      .then(finishTurn("s2"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Mac and not(L1.macOpen)
              and not(L1.releaseAfterTurn) and reachMacAfterTurn)
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac and noReleasedNotice)

  // Opened at the Mac during a turn and closed there before it ended: the
  // daemon keeps the process, and it waits for the next instruction.
  run macOpenCloseMidTurnTest =
    claudeLaunchTest
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .then(macTerminal("s2"))
      .then(macCloses("s2"))
      .expect(ok and not(L1.macOpen) and L1.held == Daemon)
      .then(finishTurn("s2"))
      .expect(ok and L1.held == Daemon and sess(st, "s2").stopWaiting)

  // Closed there before the turn ended, which the watcher hasn't seen: the
  // records are read again as it ends, and the daemon keeps the process.
  run macOpenClosedUnseenTest =
    claudeLaunchTest
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .then(macTerminal("s2"))
      .expect(ok and L1.macOpen)
      .then(finishTurn("s2"))
      .expect(ok and not(L1.macOpen) and L1.held == Daemon and sess(st, "s2").stopWaiting)

  // Opened at the Mac during a turn, and the process ends by itself before
  // the turn does: the Mac has the conversation.
  run ownedExitAtMacTest =
    claudeLaunchTest
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac and not(L1.macOpen) and sess(st, "s2").turn == Idle)

  // Settings change in place, during a turn too: the launch shows them at
  // once, and the process takes them. A refusal shows the settings the
  // process runs with.
  run claudeSettingsTest =
    claudeLaunchTest
      .then(send("d1", Settings, false, C))                      // 2: 1, during the turn
      .then(receiveChannel("d1"))
      .expect(ok and L1.settings == 1 and L1.changes == List((1, 0)))
      .then(ownedSettingsTaken(1))
      .expect(ok and L1.taken == 1 and reachClaudeSettingsMidTurn)
      .then(send("d1", Settings, false, { ...C, settings: 2 }))  // 3
      .then(receiveChannel("d1"))
      .then(ownedSettingsRefused(1))
      .expect(ok and L1.settings == 1 and reachClaudeSettingsRefused)

  // Two changes before the process answers the first: the first refused, the
  // second taken. The launch shows the second throughout.
  run claudeSettingsTwiceTest =
    claudeIdleTest
      .then(send("d1", Settings, false, C))                      // 2: 1
      .then(send("d1", Settings, false, { ...C, settings: 2 }))  // 3: 2
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(ownedSettingsRefused(1))
      .expect(ok and L1.settings == 2)
      .then(ownedSettingsTaken(1))
      .expect(ok and L1.settings == 2 and L1.taken == 2)

  // With no process the settings are stored, and the next one starts with them.
  run claudeSettingsReleasedTest =
    claudeReleasedTest
      .then(send("d1", Settings, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.settings == 1 and L1.changes == List())
      .then(send("d1", Prompt, false, C))     // 3
      .then(receiveChannel("d1"))
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and L1.taken == 1 and L1.held == Daemon)

  // The process ends by itself during a turn: the turn is over, its approval
  // closes, devices are told, rc stays on, and the next instruction starts it
  // again.
  run ownedExitTest =
    claudeLaunchTest
      .then(permissionRequest("s2"))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released and sess(st, "s2").turn == Idle and sess(st, "s2").rc
              and st.approvals.get(1).state == Expired and reachOwnedExit
              and st.notices.contains(("s2", "session.exited")))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Daemon and L1.runs == 2 and instrState(2) == Queued)

  // A daemon restart during a turn: the conversation is let go of, the turn is
  // over and reported interrupted, and the session stays rc on. The
  // next instruction resumes it.
  run ownedRestartTest =
    claudeLaunchTest
      .then(restart)
      .expect(ok and L1.held == Released and sess(st, "s2").turn == Idle
              and sess(st, "s2").rc and reachTurnInterrupted and instrState(1) == Unknown
              and st.live.get("s2") == 0)
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered and L1.runs == 2)

  // A daemon restart while the process is being let go of: the process ended
  // with the daemon, so the conversation is let go of. One that was going to
  // the Mac is `released` too, and the watcher sees it at the Mac again.
  run restartWhileReleasingTest =
    claudeIdleTest
      .then(send("d1", Release, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(restart)
      .expect(ok and L1.held == Released and st.live.get("s2") == 0
              and reachRestartReleasing)

  // What the daemon saw of the terminal is gone with the restart: the
  // conversation is let go of but not shown `released` (it is `unscanned`)
  // until the watcher has looked, and finds it open there.
  run restartWhileReleasingToMac =
    claudeIdleTest
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .then(restart)
      .expect(ok and L1.held == Released and L1.unscanned and st.live.get("s2") == 0
              and st.seenOpen.get("s2") and not(st.looked.get("s2")) and not(shownReleased(st, "s2")))

  run restartWhileReleasingToMacTest =
    restartWhileReleasingToMac
      .then(macOpens("s2").fail())

  run restartWhileReleasingToMacScanTest =
    restartWhileReleasingToMac
      .then(ownedScan("s2"))
      .expect(ok and L1.held == Mac and not(L1.unscanned) and reachScanned)
      .then(ownedScan("s2").fail())

  // Closed there before the watcher looks: the conversation is let go of.
  run restartClosedBeforeScanTest =
    restartWhileReleasingToMac
      .then(macTerminal("s2"))
      .then(ownedScan("s2"))
      .expect(ok and L1.held == Released and shownReleased(st, "s2") and not(st.seenOpen.get("s2")))

  // A release before the watcher looked answers `releasing`, with no
  // command for the Mac; devices get `session.released` once it has looked.
  run restartReleaseBeforeScan =
    claudeIdleTest
      .then(restart)
      .then(confirm("d1"))
      .then(send("d1", Release, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Released and st.freeTold == Set() and reachReleaseUnscanned)

  run restartReleaseBeforeScanTest =
    restartReleaseBeforeScan
      .then(ownedScan("s2"))
      .expect(ok and reachScanReleased and st.freeTold == Set())

  // The watcher finds it open at the Mac: the release is done, with no
  // notice.
  run restartReleaseBeforeScanAtMacTest =
    restartReleaseBeforeScan
      .then(macTerminal("s2"))
      .then(ownedScan("s2"))
      .expect(ok and L1.held == Mac and noReleasedNotice and st.freeTold == Set())

  // A process that starts scans the conversation too: the check right
  // before it read the session records.
  run restartInstructionScansTest =
    claudeIdleTest
      .then(restart)
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.unscanned and L1.starting)
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and not(L1.unscanned) and st.looked.get("s2") and L1.held == Daemon)

  // Found open at the Mac right before a start: nothing starts, the session
  // shows `mac`, and the watcher still has to look. When it finds it closed
  // there, what waited starts the daemon's process.
  run restartOpenAtStartTest =
    claudeIdleTest
      .then(restart)
      .then(macTerminal("s2"))
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and L1.held == Mac and L1.unscanned and st.seenOpen.get("s2"))
      .then(macTerminal("s2"))
      .then(ownedScan("s2"))
      .expect(ok and L1.held == Daemon and L1.starting and not(L1.unscanned)
              and instrState(2) == Queued and reachStartAfterMac)

  // A restart while the next process waits to start: it never starts, and
  // what was queued for it is dropped.
  run restartWhileStartingTest =
    releaseThenInstruction
      .then(restart)
      .expect(ok and L1.held == Released and not(L1.starting) and st.live.get("s2") == 0
              and instrState(3) == Discarded)

  // A bound Claude launch that ran as a background session of an earlier
  // version: ended at the daemon's start, and its session set rc off.
  action initLegacy: bool =
    st' = { ...LAUNCHED,
            launches: LAUNCHED.launches.set(1,
              { ...LAUNCHED.launches.get(1), owned: false, held: Released, runs: 0, latestRun: 0, firstRun: 0 }),
            live: LAUNCHED.live.set("s1", 0) }

  run legacyLaunchTest =
    initLegacy
      .expect(ok)
      .then(restart)
      .expect(ok and L1.state == Ended and sess(st, "s1").status == Active and not(sess(st, "s1").rc))

  // End: the turn is stopped, rc off, the launch ends and its process is let
  // go of: the conversation is `releasing` until the process has exited.
  // What the process still reports ends the turn.
  run claudeEndTest =
    claudeLaunchTest
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.state == Ended and L1.held == Releasing and L1.releasingTo == Released
              and not(sess(st, "s2").rc) and sess(st, "s2").turn == Stopping and st.live.get("s2") == 1)
      .then(stopConfirmed("s2"))
      .then(idleClose("s2"))
      .expect(ok and sess(st, "s2").status == Closed)

  // A process of a launch that ended exits with its interrupted turn
  // unreported: the conversation is free, and the turn is over.
  run claudeEndExitTest =
    claudeLaunchTest
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 2
      .then(receiveChannel("d1"))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released and sess(st, "s2").turn == Idle and reachEndedExit and reachEndedFree)

  // rc off from the process itself (`/clear`): the launch ends too, and the
  // conversation is free once the process has exited.
  run claudeClearTest =
    claudeIdleTest
      .then(rcOffPc("s2"))
      .expect(ok and L1.state == Ended and L1.held == Releasing and not(sess(st, "s2").rc))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released and st.live.get("s2") == 0)

  // End of a conversation let go of already: `released` at once.
  run claudeEndReleasedTest =
    claudeReleasedTest
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.state == Ended and L1.held == Released)

  // End of one being let go of to the Mac: it stays so, and goes to the Mac
  // once the process has exited.
  run claudeEndWhileReleasingTest =
    claudeIdleTest
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.state == Ended and L1.held == Releasing and L1.releasingTo == Mac)
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac)

  // End of a conversation open at the Mac: it stays the Mac's, with no
  // command for the Mac, until the watcher sees it closed there (it follows
  // the ended launch while its session shows it).
  run claudeEndAtMacTest =
    claudeIdleTest
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac)
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.state == Ended and L1.held == Mac and reachEndedAtMac and st.seenOpen.get("s2"))
      .then(macTerminal("s2"))
      .then(macCloses("s2"))
      .expect(ok and L1.held == Released and not(st.seenOpen.get("s2")))
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .expect(ok and L1.held == Mac)

  // End during a turn while the conversation is open at the Mac: the
  // process goes, and the conversation then is the Mac's.
  run claudeEndMacOpenTest =
    claudeLaunchTest
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .expect(ok and L1.macOpen)
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Mac)
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac)

  // A release with `interrupt` while the conversation is open at the Mac:
  // the process goes, to the Mac.
  run releaseInterruptAtMacTest =
    claudeLaunchTest
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .then(send("d1", Release, false, { ...C, interrupt: true }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Mac)
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac and noReleasedNotice and st.freeTold == Set())

  // End while the next process waits to start: `releasing` until that one,
  // checked right before its start, doesn't start.
  run claudeEndWhileStarting =
    releaseThenInstruction
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 4
      .then(receiveChannel("d1"))
      .expect(ok and L1.state == Ended and L1.held == Releasing and L1.starting and instrState(3) == Discarded)
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Releasing and L1.starting)

  run claudeEndWhileStartingTest =
    claudeEndWhileStarting
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and L1.held == Released and st.live.get("s2") == 0 and not(L1.starting) and reachStartRefused)

  run claudeEndNotStartedTest =
    claudeEndWhileStarting
      .then(ownedObserves(1)).then(ownedStarts(1, false))
      .expect(ok and L1.held == Released and not(L1.starting) and st.live.get("s2") == 0)

  // A resume binds the session again at once, in a new epoch; not while
  // another launch of it is bound, nor while the process of one that ended
  // is still being let go of. Its process then starts.
  run claudeResumeWhileReleasingTest =
    claudeEndTest
      .then(send("d1", LaunchStart, false, C))   // 3
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(2).state == Unused and not(st.effects.keys().contains(3)))

  run claudeResumed =
    claudeEndTest
      .then(ownedExited("s2"))
      .then(send("d1", LaunchStart, false, C))   // 3
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(2).state == Bound and sess(st, "s2").epoch == 2
              and sess(st, "s2").queue == List(3) and st.launches.get(2).held == Daemon and reachResumeBound
              and st.launches.get(2).starting and st.launches.get(2).latestRun == 2)

  run claudeResumeTest =
    claudeResumed
      .then(ownedObserves(2)).then(ownedStarts(2, true))
      .then(deliver("s2"))
      .expect(ok and instrState(3) == Delivered)

  run claudeResumeWhileBoundTest =
    claudeLaunchTest
      .then(send("d1", LaunchStart, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(2).state == Unused and not(st.effects.keys().contains(2)))

  // A daemon that was killed during a turn: its process may still run. Known
  // by its pid and start time, it is a leftover: the conversation is
  // `releasing` until the driver has ended it. The turn is over and reported
  // interrupted, as at any restart. A release meanwhile answers `releasing`;
  // devices are told once the leftover is gone.
  run killedRestart =
    claudeLaunchTest
      .then(restartKilled(true))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Released and L1.leftover
              and L1.latestRun == 0 and st.live.get("s2") == 0 and sess(st, "s2").turn == Idle
              and reachTurnInterrupted and reachLeftover)

  run killedRestartRelease =
    killedRestart
      .then(confirm("d1"))
      .then(send("d1", Release, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing and st.freeTold == Set())

  // Settling reads the session records before it shows `released`.
  run killedRestartTest =
    killedRestartRelease
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Released and not(L1.leftover) and reachLeftoverGone and not(L1.unscanned)
              and noReleasedNotice and st.freeTold == Set())
      .then(ownedScan("s2").fail())

  // The records can't be read: `releasing` until the watcher's next look,
  // which waits for them to be readable.
  run killedRestartUnreadable =
    killedRestartRelease
      .then(recordsReadable("s2"))
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Released and L1.unscanned and reachUnreadable
              and noReleasedNotice and st.freeTold == Set() and not(shownReleased(st, "s2")))

  run killedRestartUnreadableWaitsTest = killedRestartUnreadable.then(ownedScan("s2").fail())

  run killedRestartUnreadableTest =
    killedRestartUnreadable
      .then(recordsReadable("s2"))
      .then(ownedScan("s2"))
      .expect(ok and reachScanReleased and st.freeTold == Set())

  // Another process has the conversation open when it settles: the Mac's,
  // with no notice.
  run killedRestartFoundOpenTest =
    killedRestartRelease
      .then(macTerminal("s2"))
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Mac and reachFoundOpen
              and noReleasedNotice and st.freeTold == Set())

  // One the driver couldn't end isn't the daemon's any more: the
  // conversation is the Mac's.
  // One the driver couldn't end (or couldn't tell is that process) holds the
  // conversation: `leftover`, with its pid and start time kept. Instructions
  // are refused, a release answers `leftover` with no command, End leaves it
  // so, and a resume is refused. A later check that finds it gone frees the
  // conversation.
  run killedRestartStays =
    killedRestart
      .then(leftoverDone(1, false))
      .expect(ok and L1.held == Leftover and L1.leftover and not(L1.leftoverDue) and reachLeftoverStays
              and not(st.terminal.get("s2")))

  run killedRestartStaysOnceTest = killedRestartStays.then(leftoverDone(1, false).fail())

  run killedRestartStaysTest =
    killedRestartStays
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, C))    // 2: refused (busy)
      .then(send("d1", Release, false, C))   // 3: `leftover`, with no command
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .expect(ok and not(st.instrs.keys().contains(2)) and st.effects.get(3) == 1 and st.freeTold == Set()
              and L1.held == Leftover and not(L1.starting))
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Released and not(L1.leftover) and reachLeftoverGoneLater and not(L1.unscanned))
      .then(send("d1", Release, false, C))   // 4
      .then(receiveChannel("d1"))
      .expect(ok and st.freeTold == Set(("s2", true)))

  run killedRestartStaysEndTest =
    killedRestartStays
      .then(confirm("d1"))
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.state == Ended and L1.held == Leftover and not(sess(st, "s2").rc))
      .then(send("d1", LaunchStart, false, C))   // 3: refused, the conversation is held
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(2).state == Unused)
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Released)
      .then(send("d1", LaunchStart, false, C))   // 4
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(2).state == Bound)

  // A further restart deals with it again.
  run killedRestartStaysRestartTest =
    killedRestartStays
      .then(restart)
      .expect(ok and L1.held == Releasing and L1.leftover and L1.leftoverDue)
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Released and reachLeftoverGone)

  // An instruction meanwhile is queued, and asks for no process: it waits
  // for the leftover to be dealt with. Gone, it starts a process, which takes
  // it.
  run killedRestartInstruction =
    killedRestart
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing and not(L1.starting) and L1.latestRun == 0 and L1.leftoverDue
              and sess(st, "s2").queue == List(2) and reachQueuedForLeftover)

  run killedRestartInstructionWaitsTest = killedRestartInstruction.then(ownedObserves(1).fail())

  run killedRestartInstructionTest =
    killedRestartInstruction
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Daemon and L1.starting and reachStartAfterLeftover and noReleasedNotice)
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered)

  // Not ended: the conversation is held by the leftover, and the instruction
  // is dropped.
  run killedRestartInstructionStaysTest =
    killedRestartInstruction
      .then(leftoverDone(1, false))
      .expect(ok and L1.held == Leftover and instrState(2) == Discarded and not(L1.starting))

  // Opened at the Mac meanwhile: the instruction is dropped once the
  // leftover is gone, and the Mac has the conversation.
  run killedRestartInstructionMacTest =
    killedRestartInstruction
      .then(macTerminal("s2"))
      .then(ownedScan("s2"))
      .expect(ok and L1.releasingTo == Mac and not(L1.unscanned))
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Mac and instrState(2) == Queued and not(L1.starting))

  // A release meanwhile drops what is queued; an instruction after it is
  // the one that counts (the release is done with).
  run killedRestartReleaseThenInstructionTest =
    killedRestart
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, C))    // 2
      .then(send("d1", Release, false, C))   // 3
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .expect(ok and instrState(2) == Discarded)
      .then(send("d1", Prompt, false, C))    // 4
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").queue == List(4))
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Daemon and noReleasedNotice and st.freeTold == Set())

  // Killed, with a process whose start time isn't known: it isn't signalled.
  // The conversation is `released`, and the process runs on as one that
  // isn't the daemon's; right before the next start it is found open there,
  // and the instruction waits.
  run killedRestartUnknownTest =
    claudeIdleTest
      .then(restartKilled(false))
      .expect(ok and L1.held == Released and not(L1.leftover) and st.terminal.get("s2"))
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .expect(ok and L1.held == Mac and instrState(2) == Queued)

  // A leftover of a launch that ended (the daemon was killed after End,
  // before the process exited): `releasing` until it is dealt with.
  run killedAfterEndTest =
    claudeEndTest
      .then(restartKilled(true))
      .expect(ok and L1.state == Ended and L1.held == Releasing and L1.leftover)
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Released and not(L1.leftover))

  // Ended during a turn, and the daemon restarted before the process exited:
  // nothing reports the turn's end, so it is over once the leftover is dealt
  // with, gone or not, and the session can be closed then.
  run endedMidTurn =
    claudeLaunchTest
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 2
      .then(receiveChannel("d1"))
      .then(confirm("d1"))
  run killedAfterEndMidTurnTest =
    endedMidTurn
      .then(restartKilled(true))
      .expect(ok and sess(st, "s2").turn == Stopping)
      .then(send("d1", Close, false, C))   // 3: refused
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").status == Active)
      .then(confirm("d1"))
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Released and sess(st, "s2").turn == Idle)
      .then(send("d1", Close, false, C))   // 4
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").status == Closed)
  run killedAfterEndMidTurnStaysTest =
    endedMidTurn
      .then(restartKilled(true))
      .then(leftoverDone(1, false))
      .expect(ok and L1.held == Leftover and sess(st, "s2").turn == Idle)

  // With nothing of the process left to deal with, it is over at once.
  run restartAfterEndMidTurnTest =
    endedMidTurn
      .then(restart)
      .expect(ok and L1.held == Released and sess(st, "s2").turn == Idle)
  run killedAfterEndMidTurnUnknownTest =
    endedMidTurn
      .then(restartKilled(false))
      .expect(ok and L1.held == Released and sess(st, "s2").turn == Idle)

  // A resume is refused while the leftover isn't known to be gone, and binds
  // once it is.
  run killedAfterEndResumeTest =
    claudeEndTest
      .then(restartKilled(true))
      .then(confirm("d1"))
      .then(send("d1", LaunchStart, false, C))   // 3: refused
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(2).state == Unused)
      .then(leftoverDone(1, true))
      .then(send("d1", LaunchStart, false, C))   // 4
      .then(receiveChannel("d1"))
      .then(ownedObserves(2)).then(ownedStarts(2, true))
      .then(deliver("s2"))
      .expect(ok and instrState(4) == Delivered and L1.held == Released)

  // A leftover not yet dealt with at a further restart is one again.
  run leftoverAcrossRestartsTest =
    killedRestart
      .then(restart)
      .expect(ok and L1.leftover and L1.held == Releasing)

  // ------------------------------------------- offering and claiming an instruction

  // The driver of the daemon's process is offered the queued instruction,
  // and claims it: delivered. It isn't offered again meanwhile.
  run claudeOffered =
    claudeIdleTest
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(ownedOffer("s2"))
      .expect(ok and sess(st, "s2").offered == 2 and instrState(2) == Queued and sess(st, "s2").stopWaiting)

  run claudeOfferOnceTest = claudeOffered.then(ownedOffer("s2").fail())
  run claudeOfferNoDeliverTest = claudeOffered.then(deliver("s2").fail())

  run claudeClaimTest =
    claudeOffered
      .then(ownedClaim("s2"))
      .expect(ok and instrState(2) == Delivered and sess(st, "s2").turn == Running and sess(st, "s2").offered == 0)

  // A stop between the offer and the claim drops what is queued: the claim
  // fails, and the waiter with it. The driver waits again, and the next
  // instruction is delivered.
  run claudeStopBeforeClaimTest =
    claudeOffered
      .then(send("d1", Stop, false, C))     // 3
      .then(receiveChannel("d1"))
      .expect(ok and instrState(2) == Discarded)
      .then(ownedClaim("s2"))
      .expect(ok and not(sess(st, "s2").stopWaiting) and sess(st, "s2").rewaitRun == 1 and reachClaimFailed)
      .then(send("d1", Prompt, false, C))   // 4
      .then(receiveChannel("d1"))
      .then(deliver("s2").fail())

  run claudeRewaitTest =
    claudeOffered
      .then(send("d1", Stop, false, C))     // 3
      .then(receiveChannel("d1"))
      .then(ownedClaim("s2"))
      .then(send("d1", Prompt, false, C))   // 4
      .then(receiveChannel("d1"))
      .then(ownedRewait("s2"))
      .expect(ok and sess(st, "s2").stopWaiting and sess(st, "s2").rewaitRun == 0 and reachRewaited)
      .then(ownedOffer("s2"))
      .then(ownedClaim("s2"))
      .expect(ok and instrState(4) == Delivered)

  // A release during the offer counts the process busy: the instruction is
  // dropped, and the process is to go after its turn. The claim fails, and
  // with no turn coming the driver lets the process go as it waits again.
  run claudeReleaseBeforeClaimTest =
    claudeOffered
      .then(send("d1", Release, false, C))   // 3
      .then(receiveChannel("d1"))
      .expect(ok and L1.releaseAfterTurn and instrState(2) == Discarded)
      .then(ownedClaim("s2"))
      .expect(ok and L1.releaseAfterTurn and L1.held == Daemon)
      .then(ownedRewait("s2"))
      .expect(ok and L1.held == Releasing and not(L1.releaseAfterTurn) and reachReleaseAfterTurn)

  // The conversation opened at the Mac during the offer: the claim fails,
  // the instruction stays queued, and the process goes to the Mac as its
  // driver waits again; closed there, the instruction starts the next one,
  // which takes it.
  run claudeMacBeforeClaimTest =
    claudeOffered
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .expect(ok and L1.macOpen and L1.held == Daemon)
      .then(recordsReadable("s2"))   // unreadable: the claim itself checks
      .then(ownedClaim("s2"))
      .expect(ok and instrState(2) == Queued and reachClaimAtMac and sess(st, "s2").turn == Idle)
      .then(ownedRewait("s2"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Mac and sess(st, "s2").queue == List(2))
      .then(recordsReadable("s2"))
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Mac and instrState(2) == Queued)
      .then(macTerminal("s2"))
      .then(macCloses("s2"))
      .expect(ok and L1.held == Daemon and L1.starting)
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered and noTurnAtMac)

  // ...and if a stop withdrew it, the process goes to the Mac as its driver
  // waits again.
  run claudeMacStopBeforeClaimTest =
    claudeOffered
      .then(macTerminal("s2"))
      .then(macOpens("s2"))
      .then(send("d1", Stop, false, C))     // 3
      .then(receiveChannel("d1"))
      .then(ownedClaim("s2"))
      .then(ownedRewait("s2"))
      .expect(ok and L1.held == Releasing and L1.releasingTo == Mac and not(L1.macOpen))

  // A claim of a process let go of meanwhile fails, and its driver doesn't
  // wait again.
  run claudeClaimAfterLetGoTest =
    claudeOffered
      .then(send("d1", Release, false, { ...C, interrupt: true }))   // 3
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing)
      .then(ownedClaim("s2"))
      .then(ownedRewait("s2"))
      .expect(ok and L1.held == Releasing and not(sess(st, "s2").stopWaiting))

  // ------------------------------------------- settings put back as they were

  // A refusal that puts back the settings the launch showed before that
  // change, whatever came after it: with a second change sent before the
  // first is refused, the launch then shows settings the process doesn't run
  // with once the second is taken.
  action ownedSettingsRefusedLiterally(l: int): bool = {
    val L = st.launches.get(l)
    all {
      L.changes.length() > 0,
      st' = setL(st, l, { ...L, settings: L.changes.head()._2, changes: L.changes.tail() }),
    }
  }

  run claudeSettingsRefusedLiterallyTest =
    claudeIdleTest
      .then(send("d1", Settings, false, C))                      // 2: 1
      .then(send("d1", Settings, false, { ...C, settings: 2 }))  // 3: 2
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(ownedSettingsRefusedLiterally(1))
      .then(ownedSettingsTaken(1))
      .expect(not(settingsRollback) and L1.settings == 0 and L1.taken == 2)

  // ---------------------------------------------------------------------------
  // Handing a conversation to a terminal at the Mac (`denrei resume`)
  // ---------------------------------------------------------------------------

  // Handed to a terminal while idle: the process goes, and the conversation
  // is kept for the process that asked for it. An instruction meanwhile
  // waits, and starts nothing; so it does while that process's agent runs
  // without its session record, once it is seen open at the Mac, and once it
  // is closed there, until the process is gone. Then it starts the daemon's
  // process, which takes it.
  run handoffHoldsTest =
    claudeIdleTest
      .then(handOff("s2", true))
      .expect(ok and L1.held == Releasing and st.reserved.get("s2") == 1 and st.handTerm.get("s2") == 1
              and reachHandedOff)
      .then(ownedExited("s2"))
      .expect(ok and L1.held == Released and shownReleased(st, "s2") and toldFree(st, "s2"))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and instrState(2) == Queued and reachQueuedForHandoff and not(L1.starting) and L1.held == Released)
      .then(handedStarts("s2"))
      // (the hand-off doesn't end: its process lives)
      .expect(ok and st.handTerm.get("s2") == 2 and st.reserved.get("s2") == 1 and handedAlone)
      .then(handedRegisters("s2"))
      .then(macOpens("s2"))
      .expect(ok and L1.held == Mac and st.reserved.get("s2") == 1)
      .then(handedExits("s2"))
      .then(macCloses("s2"))
      .expect(ok and L1.held == Released and not(L1.starting) and instrState(2) == Queued and handedAlone)
      .then(handoffEnds("s2"))
      .expect(ok and L1.held == Daemon and L1.starting and reachHandoffTakenUp)
      .then(ownedObserves(1)).then(ownedStarts(1, true))
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered)

  // While the agent runs without its session record, the records show
  // nothing, and a launch that would start a process for the conversation
  // doesn't start it: the hand-off is checked right before.
  run handoffBeforeRecordTest =
    claudeIdleTest
      .then(handOff("s2", true))
      .then(ownedExited("s2"))
      .then(handedStarts("s2"))
      .expect(ok and not(openElsewhere(st, "s2")) and st.handTerm.get("s2") == 2)
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and not(L1.starting) and st.live.get("s2") == 0 and handedAlone)

  // A hand-off kept for a time: once it is up, `denrei resume` is told
  // nothing is kept for it, and doesn't run the agent.
  run handoffTimeUpTest =
    claudeIdleTest
      .then(handOff("s2", false))
      .then(ownedExited("s2"))
      .then(handoffEnds("s2"))
      .expect(ok and st.reserved.get("s2") == 0)
      .then(handedStarts("s2").fail())

  // Kept for a time, a terminal seen open at the Mac ends it.
  run handoffSeenEndsTimerTest =
    claudeIdleTest
      .then(handOff("s2", false))
      .then(ownedExited("s2"))
      .then(handedStarts("s2"))
      .then(handedRegisters("s2"))
      .then(macOpens("s2"))
      .expect(ok and L1.held == Mac and st.reserved.get("s2") == 0)

  // During a turn nothing is handed off.
  run handoffBusyTest =
    claudeLaunchTest
      .then(handOff("s2", true).fail())

  // A hand-off while the next process is still to start, after what comes
  // before the start (the catch-up): the start, checked again right before,
  // doesn't happen.
  run handoffDuringCatchUpTest =
    claudeReleasedTest
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Daemon and L1.starting)
      .then(ownedObserves(1))
      .then(handOff("s2", true))
      .expect(ok and L1.held == Releasing and L1.starting and st.reserved.get("s2") == 1)
      .then(ownedStarts(1, true))
      .expect(ok and L1.held == Released and st.live.get("s2") == 0 and not(L1.starting) and reachStartRefused
              and toldFree(st, "s2"))
      .then(handedStarts("s2"))
      .expect(ok and handedAlone)

  // The hand-off's own agent seen with the conversation open: the hand-off
  // is over, the conversation the Mac's; closed there, what waited starts the
  // daemon's process (whatever runs the agent may stay).
  run handoffTakenTest =
    claudeIdleTest
      .then(handOff("s2", true))
      .then(ownedExited("s2"))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .then(handedStarts("s2"))
      .then(handedRegisters("s2"))
      .then(macOpens("s2"))
      .then(handoffTaken("s2"))
      .expect(ok and L1.held == Mac and st.reserved.get("s2") == 0 and reachHandoffTaken and instrState(2) == Queued)
      .then(handedExits("s2"))
      .then(macCloses("s2"))
      .expect(ok and L1.held == Daemon and L1.starting and handedAlone)

  // Ended and resumed from a device while the terminal's agent runs without
  // its session record: the resume binds, but its process, checked right
  // before, doesn't start.
  run handoffResumeTest =
    claudeIdleTest
      .then(handOff("s2", true))
      .then(ownedExited("s2"))
      .then(handedStarts("s2"))
      .then(send("d1", End, false, { ...C, launch: 1 }))   // 2
      .then(receiveChannel("d1"))
      .then(send("d1", LaunchStart, false, C))   // 3
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(2).state == Bound and st.launches.get(2).starting)
      .then(ownedObserves(2)).then(ownedStarts(2, true))
      .expect(ok and st.live.get("s2") == 0 and reachStartRefused and handedAlone)

  // Handed off while a leftover of a killed daemon is still to be dealt
  // with: an instruction waits for the hand-off, and is dropped once the
  // leftover is found to stay; found gone, it waits on for the hand-off.
  run handoffLeftover =
    killedRestart
      .then(confirm("d1"))
      .then(handOff("s2", true))
      .then(send("d1", Prompt, false, C))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.held == Releasing and L1.leftoverDue and reachQueuedForHandoff
              and sess(st, "s2").queue == List(2))

  run handoffLeftoverStaysTest =
    handoffLeftover
      .then(leftoverDone(1, false))
      .expect(ok and L1.held == Leftover and instrState(2) == Discarded)

  run handoffLeftoverGoneTest =
    handoffLeftover
      .then(leftoverDone(1, true))
      .expect(ok and L1.held == Released and not(L1.starting) and instrState(2) == Queued)
      .then(handedExits("s2"))
      .then(handoffEnds("s2"))
      .expect(ok and L1.held == Daemon and L1.starting and reachHandoffTakenUp)

  // A daemon restart forgets the hand-off: instructions start the daemon's
  // process again (which is why `handedAlone` is for one asked for since the
  // last restart).
  run handoffRestartTest =
    claudeIdleTest
      .then(handOff("s2", true))
      .then(ownedExited("s2"))
      .then(restart)
      .expect(ok and st.reserved.get("s2") == 0)
}
