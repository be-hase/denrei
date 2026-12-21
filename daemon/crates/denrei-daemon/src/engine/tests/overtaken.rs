//! Work a device sent that its later commands, or its revocation, take back: a reply a stop
//! from the same device overtook (docs/spec/03-session-lifecycle.md#ordering-and-freshness)
//! and a revoked device's queued instructions (docs/spec/06-security.md#revocation).

use super::*;
use crate::relay::tests::Device;

fn at(op: CommandOp, sent_at: i64) -> Command {
    Command { sent_at, ..cmd(op) }
}

fn reply(e: &Engine, text: &str, sent_at: i64) -> Command {
    let s = &e.sessions[SID].rec;
    at(
        CommandOp::PromptSend {
            s: SID.into(),
            text: text.into(),
            attachments: vec![],
            epoch: Some(s.rc_epoch),
            after_seq: Some(s.last_seq),
            command: None,
        },
        sent_at,
    )
}

fn stop(e: &Engine, sent_at: i64) -> Command {
    at(
        CommandOp::TurnStop {
            s: SID.into(),
            generation: Some(e.sessions[SID].rec.turn_gen),
        },
        sent_at,
    )
}

/// A paired device, and the session rc on with a device's turn running.
fn running(e: &mut Engine) -> (Device, StopWait) {
    let d = Device::new("phone");
    e.add_device(d.rec.clone()).unwrap();
    let mut w = on_and_wait(e);
    deliver(e, &mut w, "go");
    assert_eq!(turn(e), TurnState::Running);
    (d, w)
}

#[test]
fn a_reply_a_later_stop_overtook_is_refused() {
    let mut e = engine();
    let (d, _w) = running(&mut e);
    let t = now_ms();
    // Sent as sealed commands, the reply first: the stop arrives first.
    let late = reply(&e, "and then this", t);
    let r = e.sealed_command(&d.rec, &stop(&e, t + 1_000), now_ms());
    assert!(r.ok, "{r:?}");
    assert_eq!(turn(&e), TurnState::Stopping);
    let mut events = e.subscribe();
    let r = e.sealed_command(&d.rec, &late, now_ms());
    assert_eq!(r.code.as_deref(), Some("stopped"), "{r:?}");
    assert_eq!(e.session(SID).unwrap().queue, 0);
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::PromptState {
            state: PromptState::Rejected,
            ..
        }
    )));
    // Sent after the stop, from the same device: queued for the turn after it.
    let r = e.sealed_command(&d.rec, &reply(&e, "after", t + 2_000), now_ms());
    assert!(r.ok, "{r:?}");
    assert_eq!(e.session(SID).unwrap().queue, 1);
    // Another sender's clock says nothing about this one's: arrival order decides.
    let r = e.command("pad", &reply(&e, "from the pad", t));
    assert!(r.ok, "{r:?}");
    assert_eq!(e.session(SID).unwrap().queue, 2);
}

#[test]
fn a_stop_for_a_turn_already_over_takes_nothing_back() {
    let mut e = engine();
    let (d, _w) = running(&mut e);
    let t = now_ms();
    let late = reply(&e, "continue", t);
    let old = stop(&e, t + 1_000);
    // The turn ends before either arrives; the stop names it, so it does nothing.
    hook(&mut e, "Stop", json!({"last_assistant_message": "done"}));
    let r = e.sealed_command(&d.rec, &old, now_ms());
    assert_eq!(r.message.as_deref(), Some("nothing is running"));
    let r = e.sealed_command(&d.rec, &late, now_ms());
    assert!(r.ok, "{r:?}");
}

#[test]
fn an_overtaking_stop_is_kept_across_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("denrei.db");
    let (d, late) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        let (d, _w) = running(&mut e);
        let t = now_ms();
        let late = reply(&e, "late", t);
        assert!(e.sealed_command(&d.rec, &stop(&e, t + 1_000), now_ms()).ok);
        e.shutdown();
        (d, late)
    };
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    // Synced again by the stopped turn's `Stop`.
    let _ = hook(&mut e, "Stop", json!({"last_assistant_message": "stopped"}));
    assert!(e.session(SID).unwrap().synced);
    let late = Command {
        op: match late.op {
            CommandOp::PromptSend { s, text, .. } => CommandOp::PromptSend {
                s,
                text,
                attachments: vec![],
                epoch: Some(e.sessions[SID].rec.rc_epoch),
                after_seq: Some(e.sessions[SID].rec.last_seq),
                command: None,
            },
            _ => unreachable!(),
        },
        ..late
    };
    let r = e.sealed_command(&d.rec, &late, now_ms());
    assert_eq!(r.code.as_deref(), Some("stopped"), "{r:?}");
}

#[test]
fn revoking_a_device_discards_only_its_queued_instructions() {
    let mut e = engine();
    let (d, _w) = running(&mut e);
    let other = Device::new("pad");
    e.add_device(other.rec.clone()).unwrap();
    let send_as = |e: &mut Engine, who: &Device, text: &str| {
        e.device_command(
            &who.rec.name,
            &who.rec.id,
            &cmd(CommandOp::PromptSend {
                s: SID.into(),
                text: text.into(),
                attachments: vec![],
                epoch: None,
                after_seq: None,
                command: None,
            }),
        )
    };
    assert!(send_as(&mut e, &d, "one").ok);
    let kept = send_as(&mut e, &other, "two");
    assert!(kept.ok);
    assert!(send_as(&mut e, &d, "three").ok);
    // A result kept for the device's next channel.
    assert!(
        e.sealed_command(&d.rec, &stop(&e, 0), now_ms())
            .code
            .is_some()
    );
    assert_eq!(e.sealed_results(&d.rec.id).len(), 1);
    let mut events = e.subscribe();
    e.revoke_device("phone").unwrap();
    assert_eq!(e.session(SID).unwrap().queue, 1);
    let bodies = drain(&mut events);
    let discarded = bodies
        .iter()
        .filter(|b| {
            matches!(
                b,
                EventBody::PromptState {
                    state: PromptState::Discarded,
                    reason: Some(r),
                    ..
                } if r.contains("revoked")
            )
        })
        .count();
    assert_eq!(discarded, 2);
    // The other device's instruction moved up.
    assert!(bodies.iter().any(|b| matches!(
        b,
        EventBody::PromptState {
            command_id,
            state: PromptState::Queued,
            position: Some(1),
            ..
        } if *command_id == kept.command_id
    )));
    // The session itself carries on, and its stored queue says the same.
    assert_eq!(turn(&e), TurnState::Running);
    assert!(e.sealed_results(&d.rec.id).is_empty());
    let queued = e.store.queued_prompts().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].command_id, kept.command_id);
}

#[test]
fn an_instruction_being_handed_over_from_a_revoked_device_isnt_delivered() {
    let mut e = engine();
    let d = Device::new("phone");
    e.add_device(d.rec.clone()).unwrap();
    let mut w = on_and_wait(&mut e);
    let r = e.device_command(
        &d.rec.name,
        &d.rec.id,
        &cmd(CommandOp::PromptSend {
            s: SID.into(),
            text: "go".into(),
            attachments: vec![],
            epoch: None,
            after_seq: None,
            command: None,
        }),
    );
    assert!(r.ok);
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    let StopPoll::Deliver(handed) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    e.revoke_device("phone").unwrap();
    assert_eq!(e.confirm_delivery(&handed), None);
    assert_eq!(turn(&e), TurnState::Idle);
    assert_eq!(e.session(SID).unwrap().queue, 0);
}

#[test]
fn a_stop_is_compared_only_while_an_earlier_instruction_could_still_arrive() {
    let mut e = engine();
    let (d, _w) = running(&mut e);
    // A clock that ran a day ahead when the stop was sent, and was set back since.
    let ahead = now_ms() + 24 * 60 * 60 * 1000;
    let r = e.device_command(&d.rec.name, &d.rec.id, &stop(&e, ahead));
    assert!(r.ok, "{r:?}");
    let r = e.device_command(&d.rec.name, &d.rec.id, &reply(&e, "now", now_ms()));
    assert_eq!(r.code.as_deref(), Some("stopped"));
    // Stopped again on the corrected clock: that doesn't lengthen the first stop's window.
    let corrected = now_ms();
    let r = e.device_command(&d.rec.name, &d.rec.id, &stop(&e, corrected));
    assert!(r.ok, "{r:?}");
    let r = e.device_command(&d.rec.name, &d.rec.id, &reply(&e, "now", corrected));
    assert_eq!(r.code.as_deref(), Some("stopped"));
    // Once nothing sent before the stop could pass the freshness checks any more.
    let window = e.stop_window();
    let s = e.sessions.get_mut(SID).unwrap();
    s.stops.get_mut(&d.rec.id).unwrap()[0].1 -= window + 1;
    let r = e.device_command(&d.rec.name, &d.rec.id, &reply(&e, "now", corrected));
    assert!(r.ok, "{r:?}");
}
