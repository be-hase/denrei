// Scenarios for lifecycle.qnt: each drives one path of the lifecycle step by step
// and checks the invariants on the way. Run with `quint test lifecycle_test.qnt`.
//
// Command ids count from 1 in the order commands are sent, and approval numbers
// from 1. `ok` checks every invariant (allInvariants).
module lifecycle_test {
  import lifecycle.* from "./lifecycle"

  // A command's fields, all optional ones left out.
  pure val V: View = {
    session: "s1", launch: 1, epoch: -1, afterAt: -1, gen: -1,
    n: 0, digest: -1, allow: true, claude: true, settings: 1,
  }

  val ok: bool = allInvariants

  def instrState(id: int): InstrState = st.instrs.get(id).state

  // rc on, and the one-line turn after `on` ends: the Stop hook waits.
  run onAndWaitingTest =
    init
      .then(rcOn("s1")).expect(ok)
      .then(finishTurn("s1", false))
      .expect(ok and sess(st, "s1").stopWaiting and sess(st, "s1").epoch == 1)

  // An instruction is queued and handed to the waiting Stop hook: a device turn.
  run deliverTest =
    onAndWaitingTest
      .then(send("d1", Prompt, false, V)).expect(ok)
      .then(receiveChannel("d1")).expect(ok and instrState(1) == Queued)
      .then(deliver("s1"))
      .expect(ok and instrState(1) == Delivered and sess(st, "s1").turn == Running)
      .then(preToolUse("s1", false))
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

  // Before this epoch began, stale, unsynced, or the queue full: rejected.
  // (`confirm` brings the results to the device, so its outbox sends nothing again.)
  run rejectTest =
    init
      .then(send("d1", Prompt, false, V))   // 1: before the epoch began
      .then(rcOn("s1"))
      .then(receiveChannel("d1")).expect(ok and not(st.instrs.keys().contains(1)))
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, V))   // 2
      .then(tick).then(tick).then(tick).then(tick)
      .then(receiveChannel("d1")).expect(ok and not(st.instrs.keys().contains(2)))  // stale
      .then(restart)
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, V))   // 3: unsynced
      .then(receiveChannel("d1")).expect(ok and not(st.instrs.keys().contains(3)))
      .then(resyncIdle("s1", false))
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, V))   // 4
      .then(send("d1", Prompt, false, V))   // 5
      .then(send("d1", Prompt, false, V))   // 6: over queueLimit
      .then(receiveChannel("d1")).then(receiveChannel("d1")).then(receiveChannel("d1"))
      .expect(ok and sess(st, "s1").queue == List(4, 5) and not(st.instrs.keys().contains(6)))

  // An approval allowed from a device with its digest; a wrong digest first.
  run deviceAllowTest =
    init
      .then(rcOn("s1"))
      .then(permissionRequest("s1", true))
      .expect(ok and sess(st, "s1").turn == AwaitingApproval)
      .then(send("d1", Decide, true, { ...V, n: 1, digest: 0 }))
      .then(receiveSealedId(1))
      .expect(ok and st.approvals.get(1).state == Pending)
      .then(send("d1", Decide, true, { ...V, n: 1, digest: digestOf(1) }))
      .then(receiveSealedId(2))
      .expect(ok and st.approvals.get(1).state == Allowed and st.approvals.get(1).answer == "allow"
              and sess(st, "s1").turn == Running)
      .then(postToolUse("s1"))
      .expect(ok and st.approvals.get(1).ran and st.approvals.get(1).by == "d1")

  // A device allows, but the daemon's last check before applying it fails
  // (the files changed, the sandbox isn't what was shown): the request is
  // handed back to the PC, still pending.
  run deviceAllowCheckFailsTest =
    init
      .then(rcOn("s1"))
      .then(permissionRequest("s1", true))
      .then(send("d1", Decide, false, { ...V, n: 1, digest: digestOf(1) }))
      .then(receiveChannelWith("d1", false))
      .expect(ok and st.approvals.get(1).state == Pending and not(st.approvals.get(1).deviceOpen)
              and sess(st, "s1").turn == AwaitingApproval)

  // Handed back to the PC, then a stop from a device: stop_requested. The PC
  // allows, the tool runs, and the stop takes effect at the next PreToolUse; a
  // late device decision changes nothing.
  run handedBackStopTest =
    init
      .then(rcOn("s1"))
      .then(permissionRequest("s1", true))
      .then(approvalDeviceClose("s1"))
      .then(send("d1", Stop, false, V))
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s1").stopRequested and sess(st, "s1").turn == AwaitingApproval)
      .then(send("d1", Decide, false, { ...V, n: 1, digest: digestOf(1), allow: false }))
      .then(receiveChannel("d1"))
      .expect(ok and st.approvals.get(1).state == Pending)
      .then(terminalAllow("s1"))
      .expect(ok and st.approvals.get(1).by == "pc" and sess(st, "s1").turn == Running
              and sess(st, "s1").stopRequested)
      .then(preToolUse("s1", false))
      .expect(ok and sess(st, "s1").turn == Stopping and not(sess(st, "s1").stopRequested))
      .then(stopConfirmed("s1", false, false))
      .expect(ok and sess(st, "s1").turn == Idle)

  // Denied at the PC: seen only at the next UserPromptSubmit.
  run pcDenyTest =
    init
      .then(rcOn("s1"))
      .then(permissionRequest("s1", true))
      .then(approvalDeviceClose("s1"))
      .then(localTurnStart("s1"))
      .expect(ok and st.approvals.get(1).state == DecidedAtPc and sess(st, "s1").turn == Running)

  // A stop discards what is queued; one sent after it on the channel stays.
  run stopTest =
    init
      .then(rcOn("s1"))
      .then(send("d1", Prompt, false, V))   // 1
      .then(send("d1", Stop, false, { ...V, gen: 1 }))   // 2
      .then(send("d1", Prompt, false, V))   // 3
      .then(receiveChannel("d1")).then(receiveChannel("d1")).then(receiveChannel("d1"))
      .expect(ok and noQueuedAfterStop and instrState(1) == Discarded and sess(st, "s1").queue == List(3)
              and sess(st, "s1").turn == Stopping)

  // A device launches a session: starting, then bound by its marked first
  // prompt. The prompt is queued at the bind and delivered only after the
  // check turn.
  run launchTest =
    init
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(1).state == Starting and instrState(1) == Held)
      .then(launchBind(1, "s2", true))
      .expect(ok and sess(st, "s2").checkTurn and sess(st, "s2").queue == List(1)
              and st.launches.get(1).state == Bound)
      .then(finishTurn("s2", false))
      .then(deliver("s2"))
      .expect(ok and instrState(1) == Delivered)

  // maxLaunched (2) launches count: the next launch.start is refused.
  run launchLimitTest =
    init
      .then(send("d1", LaunchStart, false, V))
      .then(send("d1", LaunchStart, false, V))
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(launchBind(1, "s1", true))
      .then(receiveChannel("d1"))
      .expect(ok and countingLaunches(st) == 2 and st.launches.get(3).state == Unused)
      // rc off of the bound one frees a place.
      .then(rcOffPc("s1"))
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(3).state == Starting)

  // End of a bound launch: the turn is stopped, rc off, then the agent's
  // SessionEnd closes the session. End of a starting launch cancels it.
  run endTest =
    launchTest
      .then(send("d1", End, false, { ...V, launch: 1 }))
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(1).state == Ended and sess(st, "s2").turn == Stopping
              and not(sess(st, "s2").rc))
      .then(localSessionEnd("s2"))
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

  run resumeWhileBoundTest = resumeStarted.then(launchBind(2, "s2", true).fail())

  run resumeBindTest =
    resumeStarted
      .then(send("d1", End, false, { ...V, launch: 1 }))
      .then(receiveChannel("d1"))
      .then(localSessionEnd("s2"))
      .expect(ok and sess(st, "s2").status == Closed)
      .then(launchBind(2, "s2", true))
      .expect(ok and sess(st, "s2").status == Active and sess(st, "s2").rc
              and sess(st, "s2").epoch == 2 and sess(st, "s2").queue == List(2)
              and st.launches.get(2).state == Bound)

  // A launched session that ends at the PC takes its bound launch with it, so
  // a resume of the conversation binds it again with no End from a device.
  run resumeAfterSessionEndTest =
    resumeStarted
      .then(localSessionEnd("s2"))
      .expect(ok and sess(st, "s2").status == Closed and st.launches.get(1).state == Ended)
      .then(launchBind(2, "s2", true))
      .expect(ok and sess(st, "s2").status == Active and sess(st, "s2").rc
              and st.launches.get(2).state == Bound)

  // A launched session closed for being idle and off keeps its launch until its
  // process ends: its SessionEnd then ends the launch, and a resume binds.
  run resumeAfterIdleCloseTest =
    resumeStarted
      .then(finishTurn("s2", false))
      .then(rcOffPc("s2"))
      .then(idleClose("s2"))
      .expect(ok and sess(st, "s2").status == Closed and st.launches.get(1).state == Bound)
      .then(localSessionEnd("s2"))
      .expect(ok and st.launches.get(1).state == Ended)
      .then(launchBind(2, "s2", true))
      .expect(ok and st.launches.get(2).state == Bound)

  // session.close: refused while rc is on, while its launch runs and while its
  // turn is stopping; once the launch ended and the stop is over, it closes, and
  // an rc on opens it again. A turn still running at the PC doesn't keep it.
  run closeTest =
    launchTest
      .then(send("d1", Close, false, { ...V, session: "s2" }))   // 2: rc on
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").status == Active)
      .then(rcOffPc("s2"))
      .then(send("d1", Close, false, { ...V, session: "s2" }))   // 3: its launch runs
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").status == Active and st.launches.get(1).state == Bound)
      .then(rcOn("s2"))
      .then(send("d1", End, false, { ...V, launch: 1 }))   // 4
      .then(receiveChannel("d1"))
      .then(send("d1", Close, false, { ...V, session: "s2" }))   // 5: stopping
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").status == Active and sess(st, "s2").turn == Stopping)
      .then(stopConfirmed("s2", false, true))
      .then(send("d1", Close, false, { ...V, session: "s2" }))   // 6
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").status == Closed and st.effects.get(6) == 1)
      .then(rcOn("s2"))
      .expect(ok and sess(st, "s2").status == Active and sess(st, "s2").rc)
      .then(rcOffPc("s2"))
      .then(localTurnStart("s2"))
      .then(send("d1", Close, false, { ...V, session: "s2" }))   // 7: its turn runs
      .then(receiveChannel("d1"))
      .expect(ok and sess(st, "s2").status == Closed and sess(st, "s2").turn == Idle)

  // Claude: the first prompt binds before `claude --bg` printed the short id.
  // The prompt stays held and devices are refused until the bind is confirmed.
  run unconfirmedBindTest =
    init
      .then(send("d1", LaunchStart, false, V))   // 1
      .then(receiveChannel("d1"))
      .then(launchBind(1, "s2", false))
      .expect(ok and instrState(1) == Held and sess(st, "s2").awaitingConfirm)
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and not(st.instrs.keys().contains(2)))
      .then(launchConfirm(1))
      .expect(ok and instrState(1) == Queued and sess(st, "s2").queue == List(1))

  // The short id names another session: the bound one goes rc off, the launch
  // fails and its prompt is dropped.
  run mismatchTest =
    init
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1"))
      .then(launchBind(1, "s2", false))
      .then(launchMismatch(1))
      .expect(ok and st.launches.get(1).state == Failed and instrState(1) == Discarded
              and not(sess(st, "s2").rc))

  // End by session of a launch bound but not confirmed: cancelled, its
  // session only leaves it and goes rc off.
  run endUnconfirmedTest =
    init
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1"))
      .then(launchBind(1, "s2", false))
      .then(send("d1", End, false, { ...V, session: "s2", launch: 0 }))
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(1).state == Cancelled and not(sess(st, "s2").rc)
              and sess(st, "s2").turn == Running and sess(st, "s2").launch == 0)

  // A session bound by a launch not yet confirmed ends and is purged: the
  // launch ends and its held prompt is dropped.
  run purgeUnconfirmedTest =
    init
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1"))
      .then(launchBind(1, "s2", false))
      .then(localSessionEnd("s2"))
      .then(purge("s2"))
      .expect(ok and st.launches.get(1).state == Ended and instrState(1) == Discarded)

  // An End by launch sent before the session's current epoch began is rejected.
  run endOldEpochTest =
    launchTest
      .then(send("d1", End, false, { ...V, launch: 1 }))
      .then(rcOffPc("s2"))
      .then(rcOn("s2"))
      .then(receiveChannel("d1"))
      .expect(ok and st.launches.get(1).state == Bound and sess(st, "s2").rc)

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
  // fails, the stop stays, devices are refused until the next hook.
  run restartTestStopped =
    init
      .then(rcOn("s1"))
      .then(send("d1", Stop, false, V))
      .then(send("d1", LaunchStart, false, V))
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(restart)

  run restartTest =
    restartTestStopped
      .expect(ok and sess(st, "s1").turn == Stopping and not(sess(st, "s1").synced)
              and st.launches.get(1).state == Failed)
      .then(preToolUse("s1", false))
      .expect(ok and sess(st, "s1").turn == Stopping and not(sess(st, "s1").synced))
      .then(stopConfirmed("s1", false, false))
      .expect(ok and sess(st, "s1").synced and sess(st, "s1").turn == Idle)

  // A session purged and made again: its counters start above the old ones.
  run recreateTest =
    init
      .then(rcOn("s1"))
      .then(localSessionEnd("s1"))
      .then(purge("s1"))
      .then(rcOn("s1"))
      .expect(ok and sess(st, "s1").epoch == 2 and sess(st, "s1").gen == 2)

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

  // Codex: after a restart, a hook naming a newer turn ends the stopping turn
  // and its stop; a Stop of the same turn keeps its generation.
  run codexNewerTurnTest =
    restartTestStopped
      .then(codexNewerTurn("s1", true))
      .expect(ok and sess(st, "s1").synced and sess(st, "s1").turn == Running and sess(st, "s1").gen == 2)

  run codexSameTurnStopTest =
    restartTestStopped
      .then(stopConfirmed("s1", false, true))
      .expect(ok and sess(st, "s1").synced and sess(st, "s1").turn == Idle and sess(st, "s1").gen == 1)

  // A sealed reply and a sealed stop from the same device arrive the other
  // way round (sealed messages keep no order): the reply, sent first, is refused as
  // `stopped`.
  run sealedStopOvertakesReplyTest =
    init
      .then(rcOn("s1"))
      .then(send("d1", Prompt, true, { ...V, epoch: 1, afterAt: 2 }))   // 1
      .then(send("d1", Stop, true, { ...V, gen: 1 }))                   // 2
      .then(receiveSealedId(2))
      .then(receiveSealedId(1))
      .expect(ok and not(st.instrs.keys().contains(1)) and reachStoppedRefusal)

  // A stop that changes nothing (the turn is already stopping) still records
  // its send time; one naming a turn that has ended records nothing.
  run noOpStopRecordsTest =
    init
      .then(rcOn("s1"))
      .then(send("d2", Stop, false, V))                                  // 1: stops the turn
      .then(receiveChannel("d2"))
      .then(send("d1", Prompt, true, { ...V, epoch: 1, afterAt: 2 }))   // 2
      .then(send("d1", Stop, true, { ...V, gen: 1 }))                   // 3: already stopping
      .then(receiveSealedId(3))
      .expect(ok and st.stopWindows.get("s1").contains(("d1", 2, 3)))
      .then(receiveSealedId(2))
      .expect(ok and not(st.instrs.keys().contains(2)))
      .then(stopConfirmed("s1", false, false))
      .then(send("d1", Stop, true, { ...V, gen: 1 }))                   // 4: the turn has ended
      .then(receiveSealedId(4))
      .expect(ok and st.stopWindows.get("s1").filter(w => w._1 == "d1") == Set(("d1", 2, 3)))

  // Once a stop's window ended, its time isn't compared: a reply sent before
  // it is let in (by then, outside the model, it would be stale).
  run stopWindowTest =
    init
      .then(rcOn("s1"))
      .then(send("d1", Prompt, true, { ...V, epoch: 1, afterAt: 2 }))   // 1
      .then(send("d1", Stop, true, { ...V, gen: 1 }))                   // 2
      .then(receiveSealedId(2))
      .then(stopWindowEnds)
      .then(receiveSealedId(1))
      .expect(ok and instrState(1) == Queued)

  // A restart compares the latest stop again, for a window from the restart,
  // even one whose window had ended.
  run stopWindowRestartTest =
    init
      .then(rcOn("s1"))
      .then(send("d1", Prompt, true, { ...V, epoch: 1, afterAt: 2 }))   // 1
      .then(send("d1", Stop, true, { ...V, gen: 1 }))                   // 2
      .then(receiveSealedId(2))
      .then(stopWindowEnds)
      .then(restart)
      .then(stopConfirmed("s1", false, true))
      .then(receiveSealedId(1))
      .expect(ok and not(st.instrs.keys().contains(1)) and reachStoppedRefusal)

  // The same across a restart with the device's clock set back below 0: the
  // stop is still stored, and the instruction sent before it refused.
  run stopWindowRestartClockBackTest =
    onAndWaitingTest
      .then(sendAt("d1", Stop, false, { ...V, session: "s1" }, -1))     // 1: sent_at -1
      .then(receiveChannel("d1"))
      .then(restart)
      .then(resyncIdle("s1", false))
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
      .then(send("d2", LaunchStart, false, V))  // 3: launch 2
      .then(receiveChannel("d2")).then(receiveChannel("d2")).then(receiveChannel("d2"))
      .then(launchBind(1, "s2", true))
      .then(send("d1", Prompt, false, V))       // 4
      .then(receiveChannel("d1"))
      .then(revoke("d2"))
      .expect(ok and instrState(1) == Discarded and sess(st, "s1").queue == List(4)
              and st.launches.get(2).state == Cancelled and instrState(3) == Discarded
              and st.launches.get(1).state == Bound and instrState(2) == Discarded
              and sess(st, "s2").rc)

  // A session id purged and reused by a launch: the stops recorded for the old
  // session went with it, so the launch's prompt, sent before them, is queued.
  run purgeReuseTest =
    init
      .then(rcOn("s1"))
      .then(send("d1", LaunchStart, false, V))   // 1: launch 1
      .then(send("d1", Stop, false, V))          // 2
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(stopConfirmed("s1", false, false))
      .then(localSessionEnd("s1"))
      .then(purge("s1"))
      .then(launchBind(1, "s1", true))
      .expect(ok and sess(st, "s1").queue == List(1))

  // A Claude launch bound before its short id arrived, and its device revoked
  // then: the launch stays bound, and loses its held prompt; the confirmation
  // queues nothing.
  run revokeDuringUnconfirmedBindTest =
    init
      .then(send("d2", LaunchStart, false, V))   // 1
      .then(receiveChannel("d2"))
      .then(launchBind(1, "s2", false))
      .then(revoke("d2"))
      .expect(ok and instrState(1) == Discarded and st.launches.get(1).state == Bound)
      .then(launchConfirm(1))
      .expect(ok and instrState(1) == Discarded and sess(st, "s2").queue == List())

  // ------------------------------------------------------- launch settings

  def L1: Launch = st.launches.get(1)

  // A Claude launch bound to s2, its prompt delivered and its turn over: idle,
  // its Stop hook waiting.
  run claudeIdleTest =
    launchTest
      .then(finishTurn("s2", false))
      .expect(ok and sess(st, "s2").turn == Idle and sess(st, "s2").stopWaiting)

  // launch.settings restarts it. An instruction sent meanwhile is queued and
  // not delivered, though the Stop hook still waits; the stopped process's
  // SessionEnd closes nothing. The resumed session binds back in the same
  // epoch, with the new settings, and its check turn's Stop delivers what was
  // queued.
  run restartQueuedTest =
    claudeIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2" }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.restart == BeforeStop and L1.settings == 0)
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))     // 3
      .then(receiveChannel("d1"))
      .expect(ok and instrState(3) == Queued and st.instrs.get(3).restart == 1
              and sess(st, "s2").stopWaiting)

  run restartHoldsDeliveryTest = restartQueuedTest.then(deliver("s2").fail())

  // `claude stop` ran; the Stop hook's wait ends with the process.
  run restartStoppedTest =
    restartQueuedTest
      .then(restartStopped(1))
      .then(stopWaitEnds("s2"))
      .expect(ok and L1.restart == AfterStop and not(sess(st, "s2").stopWaiting))

  run restartSessionEndTest = restartStoppedTest.then(localSessionEnd("s2").fail())

  // Before its stop ran, the session's SessionEnd is its own end: the session
  // closes, and the restart is withdrawn.
  run restartSessionEndBeforeStopTest =
    restartQueuedTest
      .then(localSessionEnd("s2"))
      .expect(ok and sess(st, "s2").status == Closed and L1.restart == NoRestart
              and reachRestartWithdrawn)

  run claudeRestartTest =
    restartStoppedTest
      .then(launchRebind(1))
      .expect(ok and L1.settings == 1 and L1.restart == NoRestart and sess(st, "s2").epoch == 1
              and sess(st, "s2").checkTurn and sess(st, "s2").queue == List(3) and reachRebound)
      .then(finishTurn("s2", false))
      .then(deliver("s2"))
      .expect(ok and instrState(3) == Delivered and reachDeliveredAfterRebind)

  // `claude stop` fails: the session keeps its settings, and the waiting Stop
  // hook gets what was queued.
  run restartStopFailsTest =
    claudeIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2" }))   // 2
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))     // 3
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(restartStopFails(1))
      .expect(ok and L1.settings == 0 and reachRestartKept)
      .then(deliver("s2"))
      .expect(ok and instrState(3) == Delivered)

  // The resume fails past the stop: rc off, what was queued discarded, and no
  // rebind; only rc on at the PC (a new epoch) connects it again.
  run restartFailsAfterStopTest =
    claudeIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2" }))   // 2
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))     // 3
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(restartStopped(1))
      .then(restartFails(1))
      .expect(ok and not(sess(st, "s2").rc) and instrState(3) == Discarded and L1.lostEpoch == 1
              and L1.settings == 0 and reachRestartFailed and L1.restart == NoRestart)
      .then(rcOn("s2"))
      .expect(ok and sess(st, "s2").epoch == 2)

  // rc off withdraws the restart: after rc on again, the resumed session
  // can't bind back into the new epoch.
  run rcOffWithdrawsRestartTest =
    claudeIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2" }))   // 2
      .then(receiveChannel("d1"))
      .then(restartStopped(1))
      .then(rcOffPc("s2"))
      .expect(ok and L1.restart == NoRestart)
      .then(rcOn("s2"))
      .then(launchRebind(1).fail())

  // End during a restart: the launch ends, and the restart is withdrawn
  // with rc off.
  run endWithdrawsRestartTest =
    claudeIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2" }))   // 2
      .then(send("d1", End, false, { ...V, launch: 1 }))            // 3
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .expect(ok and L1.state == Ended and L1.restart == NoRestart and not(sess(st, "s2").rc))

  // rc on again at the PC while the restart is under way: a new epoch, the
  // queue discarded, the restart withdrawn.
  run rcOnWithdrawsRestartTest =
    restartStoppedTest
      .then(rcOn("s2"))
      .expect(ok and sess(st, "s2").rc and sess(st, "s2").epoch == 2 and L1.restart == NoRestart
              and instrState(3) == Discarded and reachRestartWithdrawn)

  // A daemon restart during the check turn after a rebind: the daemon no
  // longer knows the launch was bound back, so a SessionEnd closes the
  // session.
  run reboundForgottenTest =
    restartStoppedTest
      .then(launchRebind(1))
      .then(restart)
      .then(localSessionEnd("s2"))
      .expect(ok and sess(st, "s2").status == Closed)

  // A daemon restart during a restart whose stop ran: rc off.
  run daemonRestartDuringRestartTest =
    claudeIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2" }))   // 2
      .then(receiveChannel("d1"))
      .then(restartStopped(1))
      .then(restart)
      .expect(ok and L1.restart == NoRestart and not(sess(st, "s2").rc))

  // One before its stop ran: nothing was stopped, and the session runs on
  // with rc on (unsynced, as after any daemon restart).
  run daemonRestartBeforeRestartStopTest =
    claudeIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2" }))   // 2
      .then(receiveChannel("d1"))
      .then(restart)
      .expect(ok and L1.restart == NoRestart and sess(st, "s2").rc
              and not(sess(st, "s2").synced) and reachRestartKept)

  // ------------------------------------------------------- Claude wakes

  // The daemon restarts: the idle Claude session is unsynced, and an
  // instruction is refused. A wake restarts it with its own settings; the
  // rebind's check turn re-syncs it, and the next instruction is delivered.
  run claudeUnsyncedTest =
    claudeIdleTest
      .then(restart)
      .expect(ok and sess(st, "s2").rc and not(sess(st, "s2").synced))
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))     // 2: refused
      .then(receiveChannel("d1"))
      .expect(ok and st.seen.keys().contains(2) and not(st.instrs.keys().contains(2)))

  run claudeWakeTest =
    claudeUnsyncedTest
      .then(claudeWake(1))
      .expect(ok and L1.restart == BeforeStop and L1.wake and L1.restartTo == L1.settings)
      .then(restartStopped(1))
      .then(launchRebind(1))
      .expect(ok and sess(st, "s2").synced and sess(st, "s2").checkTurn and sess(st, "s2").epoch == 1
              and L1.restart == NoRestart and reachWakeRebound)
      .then(finishTurn("s2", false))
      .then(confirm("d1"))
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))     // 3
      .then(receiveChannel("d1"))
      .then(deliver("s2"))
      .expect(ok and instrState(3) == Delivered)

  // Not while a Stop hook waits, nor during a restart with new settings.
  run claudeWakeNotWhileWaitingTest =
    claudeIdleTest
      .then(claudeWake(1).fail())

  run claudeWakeNotDuringRestartTest =
    restartQueuedTest
      .then(claudeWake(1).fail())

  // A Stop hook's wait ended with nothing to take, and an instruction comes:
  // queued, held by the wake, delivered after its rebind.
  run claudeWakeQueuedTest =
    claudeIdleTest
      .then(stopWaitEnds("s2"))
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))     // 2
      .then(receiveChannel("d1"))
      .expect(ok and instrState(2) == Queued)
      .then(claudeWake(1))
      .expect(ok and st.instrs.get(2).restart == L1.restartId and not(sess(st, "s2").stopWaiting))
      .then(restartStopped(1))
      .then(launchRebind(1))
      .then(finishTurn("s2", false))
      .then(deliver("s2"))
      .expect(ok and instrState(2) == Delivered and reachDeliveredAfterWake)

  // A daemon restart during a wake forgets it: rc stays on, unsynced, and
  // what it resumed can't bind back; another wake can follow.
  run claudeWakeForgottenTest =
    claudeUnsyncedTest
      .then(claudeWake(1))
      .then(restart)
      .expect(ok and sess(st, "s2").rc and not(sess(st, "s2").synced) and L1.restart == NoRestart
              and not(L1.wakeLeft) and reachWakeForgotten)

  run claudeWakeForgottenNoRebindTest = claudeWakeForgottenTest.then(launchRebind(1).fail())

  run claudeWakeAgainTest =
    claudeWakeForgottenTest
      .then(claudeWake(1))
      .expect(ok and L1.restart == BeforeStop)

  // A daemon restart once the wake's stop ran: the session stays rc on, its
  // old process's SessionEnd closes nothing, and the resumed session binds
  // back.
  run claudeWakeLeftTest =
    claudeUnsyncedTest
      .then(claudeWake(1))
      .then(restartStopped(1))
      .then(restart)
      .expect(ok and sess(st, "s2").rc and not(sess(st, "s2").synced) and L1.wakeLeft)

  run claudeWakeLeftNoEndTest = claudeWakeLeftTest.then(localSessionEnd("s2").fail())

  run claudeWakeLeftReboundTest =
    claudeWakeLeftTest
      .then(launchRebind(1))
      .expect(ok and sess(st, "s2").synced and not(L1.wakeLeft) and reachWakeLeftRebound)

  // Once the session re-synced, its end closes it, and the left wake is over.
  run claudeWakeLeftEndsTest =
    claudeWakeLeftTest
      .then(localTurnStart("s2"))
      .then(finishTurn("s2", false))
      .then(localSessionEnd("s2"))
      .expect(ok and sess(st, "s2").status == Closed and not(L1.wakeLeft))

  // Nothing may have been resumed: the next wake tries again, and keeps the
  // left one: the old process's end still closes nothing.
  run claudeWakeLeftAgainTest =
    claudeWakeLeftTest
      .then(claudeWake(1))
      .expect(ok and L1.restart == BeforeStop and L1.wakeLeft)

  run claudeWakeLeftAgainNoEndTest = claudeWakeLeftAgainTest.then(localSessionEnd("s2").fail())

  // Refused before its stop: the left wake still stands.
  run claudeWakeLeftAgainKeptTest =
    claudeWakeLeftAgainTest
      .then(restartStopFails(1))
      .expect(ok and L1.restart == NoRestart and L1.wakeLeft)
      .then(localSessionEnd("s2").fail())

  // What the left wake resumed binds back while the retry checks the agent:
  // the retry is withdrawn (kept), and the left wake is bound back.
  run claudeWakeLeftAgainReboundTest =
    claudeWakeLeftAgainTest
      .then(launchRebind(1))
      .expect(ok and sess(st, "s2").synced and L1.restart == NoRestart and not(L1.wakeLeft)
              and reachWakeLeftRebound
              and st.restartEnds.get(L1.restartId) == "kept")

  // A daemon restart after the rebind, before the check turn ended: still
  // stored as waking, so the old process's end closes nothing.
  run claudeWakeReboundRestartTest =
    claudeUnsyncedTest
      .then(claudeWake(1))
      .then(restartStopped(1))
      .then(launchRebind(1))
      .then(restart)
      .expect(ok and L1.wakeLeft and not(sess(st, "s2").synced) and sess(st, "s2").rc)
      .then(localSessionEnd("s2").fail())

  // Once the check turn ended, a daemon restart leaves nothing stored.
  run claudeWakeOverRestartTest =
    claudeUnsyncedTest
      .then(claudeWake(1))
      .then(restartStopped(1))
      .then(launchRebind(1))
      .then(finishTurn("s2", false))
      .then(restart)
      .expect(ok and not(L1.wakeLeft))

  // A turn that starts before the wake's stop runs: the stop isn't let run,
  // and the wake ends before it.
  run claudeWakeTurnSinceTest =
    claudeUnsyncedTest
      .then(claudeWake(1))
      .then(localTurnStart("s2"))
      .then(restartStopped(1).fail())

  run claudeWakeWithdrawnTest =
    claudeUnsyncedTest
      .then(claudeWake(1))
      .then(localTurnStart("s2"))
      .then(restartStopFails(1))
      .expect(ok and L1.restart == NoRestart and sess(st, "s2").rc)

  // A turn the daemon last saw running stays running across a daemon restart;
  // the session is unsynced, and a wake may come (the agent may have ended it).
  run restartKeepsRunningTurnTest =
    claudeIdleTest
      .then(localTurnStart("s2"))
      .then(restart)
      .expect(ok and sess(st, "s2").turn == Running and not(sess(st, "s2").synced))
      .then(claudeWake(1))
      .expect(ok and L1.restart == BeforeStop)

  // A wake that fails past the stop: rc off, as for a restart.
  run claudeWakeFailsTest =
    claudeUnsyncedTest
      .then(claudeWake(1))
      .then(restartStopped(1))
      .then(restartFails(1))
      .expect(ok and not(sess(st, "s2").rc) and L1.lostEpoch == 1)

  // Not while a turn runs (busy).
  run settingsBusyTest =
    launchTest
      .then(send("d1", Settings, false, { ...V, session: "s2" }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.restart == NoRestart and not(st.effects.keys().contains(2)))

  // A Codex launch bound to s2, its prompt delivered and its turn over.
  run codexIdleTest =
    init
      .then(send("d1", LaunchStart, false, { ...V, claude: false }))   // 1
      .then(receiveChannel("d1"))
      .then(launchBind(1, "s2", true))
      .then(finishTurn("s2", false))
      .then(deliver("s2"))
      .then(finishTurn("s2", false))
      .expect(ok and not(L1.claude) and sess(st, "s2").turn == Idle and sess(st, "s2").stopWaiting)

  // Codex: the settings show at once, still to apply, and the waiting Stop
  // hook is released. A second change before they apply keeps the fallback
  // at the settings Codex took last. The settings wake's turn doesn't start:
  // back to them, and once its `exec` has exited an ordinary wake delivers
  // what is queued.
  run codexRollbackTest =
    codexIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 1 }))   // 2
      .then(receiveChannel("d1"))
      .expect(ok and L1.settings == 1 and L1.pending and L1.prev == 0 and not(sess(st, "s2").stopWaiting))
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 2 }))   // 3
      .then(receiveChannel("d1"))
      .expect(ok and L1.settings == 2 and L1.prev == 0)
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))                 // 4
      .then(receiveChannel("d1"))
      .then(codexSettingsWake(1))
      .then(codexSettingsFails(1))
      .expect(ok and L1.settings == 0 and not(L1.pending) and L1.settingsExec and reachCodexRollback)
      .then(codexSettingsExecExits(1))
      .then(codexWakeTurn(1))
      .then(finishTurn("s2", false))
      .then(deliver("s2"))
      .expect(ok and instrState(4) == Delivered)

  // The settings wake's turn runs: Codex takes the settings, and they become
  // the fallback. The wake's Stop returns at once, the session's SessionEnd
  // closes nothing while its `exec` runs, and after the `exec` an ordinary
  // wake delivers what is queued. A later change whose settings wake fails
  // (its `exec` exits before its turn) goes back to those.
  run codexSettingsTest =
    codexRollbackTest
      .then(finishTurn("s2", false))
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 2 }))   // 5
      .then(send("d1", Prompt, false, { ...V, session: "s2" }))                 // 6
      .then(receiveChannel("d1")).then(receiveChannel("d1"))
      .then(codexSettingsWake(1))
      .then(codexSettingsTurn(1))
      .expect(ok and L1.taken == 2 and L1.prev == 2 and not(L1.pending) and sess(st, "s2").checkTurn
              and reachCodexSettingsTaken)
      .then(finishTurn("s2", false))
      .expect(ok and not(sess(st, "s2").stopWaiting))
      .then(codexSettingsExecExits(1))
      .then(codexWakeTurn(1))
      .then(finishTurn("s2", false))
      .then(deliver("s2"))
      .expect(ok and instrState(6) == Delivered)
      .then(finishTurn("s2", false))
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 1 }))   // 7
      .then(receiveChannel("d1"))
      .then(codexSettingsWake(1))
      .then(codexSettingsExecExits(1))
      .expect(ok and L1.settings == 2 and not(L1.pending) and st.rollbackTo.contains(2))

  run codexExecSessionEndTest =
    codexRollbackTest
      .then(finishTurn("s2", false))
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 2 }))   // 5
      .then(receiveChannel("d1"))
      .then(codexSettingsWake(1))
      .then(localSessionEnd("s2").fail())

  // A daemon restart while a settings wake's `exec` runs: forgotten, and the
  // settings stay to apply; the re-sync wake carries them.
  run codexRestartDuringSettingsWakeTest =
    codexIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 1 }))   // 2
      .then(receiveChannel("d1"))
      .then(codexSettingsWake(1))
      .then(restart)
      .expect(ok and not(L1.settingsExec) and not(L1.settingsWake) and L1.pending and L1.settings == 1)
      .then(codexSettingsWake(1))
      .then(codexSettingsTurn(1))
      .expect(ok and L1.taken == 1 and sess(st, "s2").synced)

  // rc off withdraws a settings wake's marker; its `exec` exiting later
  // leaves the settings to apply.
  run codexRcOffTest =
    codexIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 1 }))   // 2
      .then(receiveChannel("d1"))
      .then(codexSettingsWake(1))
      .then(rcOffPc("s2"))
      .expect(ok and not(L1.settingsWake) and L1.pending and L1.settings == 1 and L1.prev == 0)
      .then(codexSettingsExecExits(1))
      .expect(ok and L1.pending and L1.settings == 1 and L1.prev == 0 and not(L1.settingsExec))

  run codexRcOffNoTurnTest =
    codexIdleTest
      .then(send("d1", Settings, false, { ...V, session: "s2", settings: 1 }))   // 2
      .then(receiveChannel("d1"))
      .then(codexSettingsWake(1))
      .then(rcOffPc("s2"))
      .then(codexSettingsTurn(1).fail())

  // ------------------------------------------------- an earlier reading of 03

  // Restart step 2 as an earlier wording could be read: a session that had
  // stop_requested keeps it, though its approval expires. 03 now says it
  // becomes Stopping.
  action restartLiterally: bool = st' = restartState(st, true)

  run restartKeepingStopRequestedTest =
    init
      .then(rcOn("s1"))
      .then(permissionRequest("s1", true))
      .then(approvalDeviceClose("s1"))
      .then(send("d1", Stop, false, V))
      .then(receiveChannel("d1"))
      .then(restartLiterally)
      .expect(not(unsyncedInert) and not(awaitingIffPending))
}
