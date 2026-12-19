use super::*;
use denrei_proto::Decision;

const S: &str = "claude:s1";

fn ev(seq: i64, body: EventBody) -> Event {
    Event {
        s: S.into(),
        seq,
        at: 1_765_700_000_000,
        body,
    }
}

fn approval(seq: i64, n: i64) -> Event {
    ev(
        seq,
        EventBody::ApprovalRequested {
            n,
            tool: "Bash".into(),
            summary: "rm -rf dist".into(),
            input: json!({"command": "rm -rf dist"}),
            diff: Some("x".repeat(100)),
            diff_partial: false,
            diff_detail: None,
            command: Some("rm -rf dist".into()),
            cwd: None,
            options: vec![Decision::Allow, Decision::Deny],
            wait_until: 1_765_700_300_000,
            displayable: true,
            session_rules: None,
            session_rules_partial: false,
            digest: Some("d".into()),
        },
    )
}

fn resolved(seq: i64, n: i64) -> Event {
    ev(
        seq,
        EventBody::ApprovalResolved {
            n,
            decision: ApprovalResolution::Allow,
            by: Some("iPhone".into()),
        },
    )
}

fn turn(seq: i64, state: TurnState, origin: Origin, generation: i64) -> Event {
    ev(
        seq,
        EventBody::TurnUpdated {
            state,
            generation,
            origin,
        },
    )
}

fn reply(seq: i64, text: &str) -> Event {
    ev(
        seq,
        EventBody::MessageAssistant {
            is_final: true,
            markdown: text.into(),
        },
    )
}

fn session() -> AlertSession {
    AlertSession {
        agent: Agent::Claude,
        label: Some("Session 1".into()),
        dir: "my-repo".into(),
        rc: true,
        rc_epoch: 3,
        turn_gen: 1,
        running: true,
    }
}

fn kinds(p: &mut Planner, events: &[Event]) -> Vec<AlertKind> {
    events
        .iter()
        .filter_map(|e| p.observe(e, true))
        .map(|t| t.kind)
        .collect()
}

#[test]
fn a_finished_turn_alerts_once_and_a_question_instead_of_it() {
    let mut p = Planner::default();
    let done = [
        turn(1, TurnState::Running, Origin::Device, 1),
        reply(2, "Done. All tests pass."),
        turn(3, TurnState::Idle, Origin::Device, 1),
        ev(
            4,
            EventBody::notice(
                denrei_proto::NoticeLevel::Info,
                "agent.idle_prompt",
                denrei_proto::Text::plain("Claude is waiting for your input"),
                None,
            ),
        ),
    ];
    // The idle prompt's question goes only to devices the turn alert didn't (below).
    assert_eq!(
        kinds(&mut p, &done),
        vec![AlertKind::Turn, AlertKind::Question]
    );
    let asked = [
        turn(5, TurnState::Running, Origin::Pc, 2),
        reply(6, "Shall I also update the docs？ "),
        turn(7, TurnState::Idle, Origin::Pc, 2),
    ];
    assert_eq!(kinds(&mut p, &asked), vec![AlertKind::Question]);
    // A turn without a reply (the one answering `on`) doesn't alert.
    let silent = [
        turn(8, TurnState::Running, Origin::Pc, 3),
        turn(9, TurnState::Idle, Origin::Pc, 3),
    ];
    assert!(kinds(&mut p, &silent).is_empty());
}

#[test]
fn the_turn_alert_carries_the_reply_and_who_started_the_turn() {
    let mut p = Planner::default();
    p.observe(&turn(1, TurnState::Running, Origin::Pc, 4), true);
    p.observe(&reply(2, "Done."), true);
    let t = p
        .observe(&turn(3, TurnState::Idle, Origin::Pc, 4), true)
        .unwrap();
    assert_eq!(t.event.seq, 2);
    assert_eq!(t.turn_gen, 4);
    assert!(!t.device_turn);
    let prefs = PushPrefs::default();
    assert!(!t.wanted(&prefs), "turn: device by default");
    assert!(t.wanted(&PushPrefs {
        turn: TurnPref::All,
        ..prefs
    }));
}

#[test]
fn only_rc_on_sessions_alert_except_for_endings() {
    let mut p = Planner::default();
    assert!(p.observe(&approval(1, 1), false).is_none());
    assert_eq!(
        p.observe(&resolved(2, 1), false).map(|t| t.kind),
        Some(AlertKind::Resolved)
    );
    let off = ev(
        3,
        EventBody::disconnected(Origin::Pc, denrei_proto::Text::unsafe_mode()),
    );
    assert_eq!(
        p.observe(&off, false).map(|t| t.kind),
        Some(AlertKind::Connection)
    );
}

#[test]
fn alerts_to_a_collapse_id_are_coalesced_to_the_latest() {
    let mut p = Planner::default();
    let mut t = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &t, 100);
    let due = p.take_due(100);
    assert_eq!(due.len(), 1);
    p.sent("d", &due[0].1, 100);
    // Within 10 s: waits, and only the latest goes.
    t = p.observe(&approval(2, 2), true).unwrap();
    p.enqueue("d", &t, 103);
    t = p.observe(&approval(3, 3), true).unwrap();
    p.enqueue("d", &t, 104);
    assert_eq!(p.next_due(), Some(110));
    assert!(p.take_due(109).is_empty());
    let due = p.take_due(110);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].1.n(), Some(3));
}

#[test]
fn a_withdrawal_replaces_a_waiting_approval_and_follows_a_sent_one() {
    let mut p = Planner::default();
    // Resolved before its alert left: nothing is sent.
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let first = p.take_due(100).remove(0).1;
    p.sent("d", &first, 100);
    let b = p.observe(&approval(2, 2), true).unwrap();
    p.enqueue("d", &b, 102);
    let w = p.observe(&resolved(3, 2), true).unwrap();
    p.enqueue("d", &w, 103);
    assert_eq!(p.next_due(), None);
    // The withdrawal of the one shown is sent, after the 10 s.
    let w1 = p.observe(&resolved(4, 1), true).unwrap();
    p.enqueue("d", &w1, 104);
    let due = p.take_due(110);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].1.kind, AlertKind::Resolved);
    p.sent("d", &due[0].1, 110);
    // A device that wasn't shown the approval gets no withdrawal.
    p.enqueue("other", &w1, 111);
    assert_eq!(p.next_due(), None);
}

#[test]
fn a_held_alert_waits_unless_a_newer_one_came() {
    let mut p = Planner::default();
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let t = p.take_due(100).remove(0).1;
    p.hold("d", t, 130);
    assert_eq!(p.next_due(), Some(130));
    let due = p.take_due(130);
    assert_eq!(due[0].1.n(), Some(1));
    // A newer alert meanwhile is the one kept.
    let b = p.observe(&approval(2, 2), true).unwrap();
    p.enqueue("d", &b, 131);
    p.hold("d", due[0].1.clone(), 160);
    let due = p.take_due(160);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].1.n(), Some(2));
}

#[test]
fn sixty_alerts_an_hour_per_device() {
    let mut p = Planner::default();
    let t = p.observe(&approval(1, 1), true).unwrap();
    for i in 0..60 {
        assert!(!p.over_limit("d", 1000 + i, 60));
        p.sent("d", &t, 1000 + i);
    }
    assert!(p.over_limit("d", 1100, 60));
    assert!(!p.over_limit("other", 1100, 60));
    assert!(p.over_limit("d", 1100, 5), "the configured limit");
    assert!(!p.over_limit("d", 1000 + HOUR, 60));
}

#[test]
fn session_tags_are_26_lowercase_base32_characters() {
    assert_eq!(base32(b"foobar"), "mzxw6ytboi");
    assert_eq!(base32(b"f"), "my");
    let tag = session_tag("aG9zdA", S);
    assert_eq!(tag.len(), 26);
    assert!(
        tag.bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
    );
    assert_ne!(tag, session_tag("aG9zdA", "claude:s2"));
}

#[test]
fn alert_content_is_shortened_in_order() {
    let mut p = Planner::default();
    let t = p.observe(&approval(7, 4), true).unwrap();
    let s = session();
    let whole = content(&t, &s, "time-sensitive", 0);
    assert_eq!(whole["t"], "alert");
    assert_eq!(whole["kind"], "approval");
    assert_eq!(whole["title"], "Claude · my-repo needs approval");
    assert_eq!(whole["body"], "Bash: rm -rf dist");
    assert_eq!(whole["event"]["seq"], 7);
    assert_eq!(whole["event"]["digest"], "d");
    assert_eq!(whole["complete"], true);
    assert_eq!(whole["epoch"], 3);
    assert_eq!(whole["label"], "Session 1");
    let no_diff = content(&t, &s, "time-sensitive", 1);
    assert!(no_diff["event"].get("diff").is_none());
    assert_eq!(
        no_diff["complete"], false,
        "the diff isn't shown: no inline Allow"
    );
    let no_input = content(&t, &s, "time-sensitive", 2);
    assert_eq!(no_input["event"]["input"], json!({}));
    assert!(no_input["event"].get("command").is_none());
    assert_eq!(no_input["complete"], false);
    let bare = content(&t, &s, "time-sensitive", MAX_STEP);
    assert!(bare.get("event").is_none());
    assert_eq!(bare["complete"], false);
    assert_eq!(
        (&bare["n"], &bare["seq"]),
        (&json!(4), &json!(7)),
        "kept for ordering and de-duplication"
    );
}

/// A diff that stands for one not shown goes with its detail, and the two go together.
#[test]
fn a_diffs_detail_goes_with_it() {
    let mut p = Planner::default();
    let mut e = approval(7, 4);
    if let EventBody::ApprovalRequested {
        diff, diff_detail, ..
    } = &mut e.body
    {
        *diff = Some("/w/a.txt: (diff not available)".into());
        *diff_detail = Some(json!({"code": "diff_unavailable", "path": "/w/a.txt"}));
    }
    let t = p.observe(&e, true).unwrap();
    let s = session();
    let whole = content(&t, &s, "time-sensitive", 0);
    assert_eq!(whole["event"]["diff"], "/w/a.txt: (diff not available)");
    assert_eq!(whole["event"]["diff_detail"]["code"], "diff_unavailable");
    let no_diff = content(&t, &s, "time-sensitive", 1);
    assert!(no_diff["event"].get("diff").is_none());
    assert!(no_diff["event"].get("diff_detail").is_none());
}

#[test]
fn masked_session_rules_take_away_the_inline_allow() {
    let mut p = Planner::default();
    let mut e = approval(7, 4);
    if let EventBody::ApprovalRequested {
        session_rules,
        session_rules_partial,
        ..
    } = &mut e.body
    {
        *session_rules = Some(json!([{"toolName": "Bash", "ruleContent": "[REDACTED]"}]));
        *session_rules_partial = true;
    }
    let t = p.observe(&e, true).unwrap();
    let c = content(&t, &session(), "time-sensitive", 0);
    assert_eq!(c["event"]["session_rules_partial"], true);
    assert_eq!(c["complete"], false);
}

#[test]
fn bodies_are_one_line_and_at_most_200_characters() {
    let mut p = Planner::default();
    p.observe(&turn(1, TurnState::Running, Origin::Device, 1), true);
    let long = format!("Line one\n\n{}", "word ".repeat(100));
    p.observe(&reply(2, &long), true);
    let t = p
        .observe(&turn(3, TurnState::Idle, Origin::Device, 1), true)
        .unwrap();
    let c = content(&t, &session(), "active", 0);
    let body = c["body"].as_str().unwrap();
    assert!(body.starts_with("Line one word"));
    assert!(body.chars().count() <= MAX_BODY);
    assert_eq!(c["title"], "Claude · my-repo finished");
    assert!(c.get("complete").is_none());
    let cut = content(&t, &session(), "active", 3);
    assert!(cut["event"]["markdown"].as_str().unwrap().chars().count() <= SHORT_TEXT);
}

#[test]
fn withdrawal_text_says_what_happened() {
    let mut p = Planner::default();
    let t = p.observe(&resolved(2, 1), true).unwrap();
    let c = content(&t, &session(), "passive", 0);
    assert_eq!(c["body"], "Allowed from iPhone");
    assert_eq!(c["kind"], "approval.resolved");
    assert_eq!((&c["n"], &c["seq"]), (&json!(1), &json!(2)));
    let bare = content(&t, &session(), "passive", MAX_STEP);
    assert_eq!((&bare["n"], &bare["seq"]), (&json!(1), &json!(2)));
    assert!(bare.get("complete").is_none());
    assert_eq!(AlertKind::Resolved.shape(), ("passive", 5));
    assert_eq!(
        AlertKind::Resolved.collapse(),
        AlertKind::Approval.collapse()
    );
}

#[test]
fn questions_end_with_a_question_mark() {
    assert!(asks("Proceed?"));
    assert!(asks("続けますか？\n"));
    assert!(!asks("Done. (Really?) Yes."));
}

fn idle_prompt(seq: i64) -> Event {
    ev(
        seq,
        EventBody::notice(
            denrei_proto::NoticeLevel::Info,
            "agent.idle_prompt",
            denrei_proto::Text::plain("Claude is waiting for your input"),
            None,
        ),
    )
}

#[test]
fn a_question_read_late_keeps_the_generation_of_its_turn() {
    let mut p = Planner::default();
    // Following starts while generation 5 runs; the session has since moved on to 6.
    p.track(S, 5);
    let t = p.observe(&reply(10, "Shall I go on?"), true).unwrap();
    assert_eq!(
        t.turn_gen, 5,
        "the turn it was asked in, not the session's latest"
    );
    p.observe(&turn(11, TurnState::Running, Origin::Pc, 6), true);
    let t = p.observe(&reply(12, "And now?"), true).unwrap();
    assert_eq!(t.turn_gen, 6);
    // A session not followed from the start: likewise.
    let other = Event {
        s: "claude:s2".into(),
        ..reply(1, "Ready?")
    };
    assert!(p.observe(&other, true).is_none());
}

#[test]
fn an_idle_prompt_after_a_turn_alert_goes_only_where_that_did_not() {
    let mut p = Planner::default();
    p.observe(&turn(1, TurnState::Running, Origin::Pc, 1), true);
    p.observe(&reply(2, "Done."), true);
    let finished = p
        .observe(&turn(3, TurnState::Idle, Origin::Pc, 1), true)
        .unwrap();
    let q = p.observe(&idle_prompt(4), true).unwrap();
    assert_eq!(q.kind, AlertKind::Question);
    assert_eq!(q.after_turn, Some(false));
    let defaults = PushPrefs::default();
    let all = PushPrefs {
        turn: TurnPref::All,
        ..PushPrefs::default()
    };
    // Turn alerts for device turns only (the default): this PC turn's wasn't sent there.
    assert!(!finished.wanted(&defaults) && q.wanted(&defaults));
    assert!(finished.wanted(&all) && !q.wanted(&all));
    // Only once per turn.
    assert!(p.observe(&idle_prompt(5), true).is_none());
}

#[test]
fn a_withdrawal_displaced_by_a_newer_approval_goes_if_that_one_is_cancelled() {
    let mut p = Planner::default();
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let sent = p.take_due(100).remove(0).1;
    assert_eq!(p.sent("d", &sent, 100), Some(Some(1)));
    // A is resolved, then B asks and is resolved, all within the 10 s.
    let wa = p.observe(&resolved(2, 1), true).unwrap();
    p.enqueue("d", &wa, 101);
    let b = p.observe(&approval(3, 2), true).unwrap();
    p.enqueue("d", &b, 102);
    let wb = p.observe(&resolved(4, 2), true).unwrap();
    p.enqueue("d", &wb, 103);
    let due = p.take_due(110);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].1.kind, AlertKind::Resolved);
    assert_eq!(due[0].1.n(), Some(1), "A's notification is withdrawn");
    assert_eq!(p.sent("d", &due[0].1, 110), Some(None));
    assert!(p.shown_approvals().is_empty());
}

#[test]
fn a_hold_delays_every_alert_to_the_device() {
    let mut p = Planner::default();
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let t = p.take_due(100).remove(0).1;
    p.hold("d", t, 130);
    let off = ev(
        2,
        EventBody::disconnected(Origin::Pc, denrei_proto::Text::plain("turned off")),
    );
    let c = p.observe(&off, true).unwrap();
    p.enqueue("d", &c, 101);
    p.enqueue("other", &c, 101);
    assert_eq!(p.take_due(101).len(), 1, "only the other device's");
    assert_eq!(p.take_due(130).len(), 2);
}

#[test]
fn approvals_shown_before_a_restart_are_withdrawn() {
    let mut p = Planner::default();
    p.shown("d", S, 7);
    assert_eq!(p.shown_approvals(), vec![("d".into(), S.into(), 7)]);
    let w = p.observe(&resolved(9, 7), true).unwrap();
    p.enqueue("d", &w, 100);
    let due = p.take_due(100);
    assert_eq!(due.len(), 1);
    assert_eq!(p.sent("d", &due[0].1, 100), Some(None));
    assert!(p.shown_approvals().is_empty());
}

#[test]
fn a_dropped_approval_gives_back_the_withdrawal_it_displaced() {
    let mut p = Planner::default();
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let sent = p.take_due(100).remove(0).1;
    p.sent("d", &sent, 100);
    let wa = p.observe(&resolved(2, 1), true).unwrap();
    p.enqueue("d", &wa, 101);
    let b = p.observe(&approval(3, 2), true).unwrap();
    p.enqueue("d", &b, 102);
    let due = p.take_due(110);
    assert_eq!(due[0].1.n(), Some(2));
    // B doesn't go (the app came to the foreground): A's withdrawal does.
    p.not_sent("d", &due[0].1, 110);
    let due = p.take_due(110);
    assert_eq!(due.len(), 1);
    assert_eq!(
        (due[0].1.kind, due[0].1.n()),
        (AlertKind::Resolved, Some(1))
    );
    assert_eq!(p.shown_in("d", S), Some(1));
}

#[test]
fn an_approval_that_may_have_been_delivered_still_lets_the_withdrawal_it_displaced_go() {
    let mut p = Planner::default();
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let sent = p.take_due(100).remove(0).1;
    p.sent("d", &sent, 100);
    let wa = p.observe(&resolved(2, 1), true).unwrap();
    p.enqueue("d", &wa, 101);
    let b = p.observe(&approval(3, 2), true).unwrap();
    p.enqueue("d", &b, 102);
    let due = p.take_due(110);
    assert_eq!(due[0].1.n(), Some(2));
    // The gateway failed or didn't answer: B may be on the device, or A still is.
    assert_eq!(p.maybe_sent("d", &due[0].1, 110), Some(2));
    assert_eq!(p.shown_in("d", S), Some(2), "B is withdrawn when resolved");
    let due = p.take_due(110);
    assert_eq!(
        (due[0].1.kind, due[0].1.n()),
        (AlertKind::Resolved, Some(1)),
        "A's withdrawal goes"
    );
    p.sent("d", &due[0].1, 110);
    // It replaced B, if B was there: B is sent again.
    assert_eq!(p.next_due(), Some(110 + COALESCE));
    let due = p.take_due(110 + COALESCE);
    assert_eq!(
        (due[0].1.kind, due[0].1.n()),
        (AlertKind::Approval, Some(2))
    );

    // Resolved before it is sent again: nothing more goes (A's withdrawal replaced it).
    let mut p = Planner::default();
    p.shown("d", S, 1);
    let wa = p.observe(&resolved(2, 1), true).unwrap();
    p.enqueue("d", &wa, 100);
    let b = p.observe(&approval(3, 2), true).unwrap();
    p.enqueue("d", &b, 100);
    let t = p.take_due(100).remove(0).1;
    p.maybe_sent("d", &t, 100);
    let w = p.take_due(100).remove(0).1;
    p.sent("d", &w, 100);
    let wb = p.observe(&resolved(4, 2), true).unwrap();
    p.enqueue("d", &wb, 101);
    assert!(p.take_due(200).is_empty());
    assert!(p.shown_approvals().is_empty());
}

#[test]
fn a_decision_that_never_reached_the_agent_corrects_its_withdrawal_once() {
    let mut p = Planner::default();
    p.shown("d", S, 1);
    let w = p.observe(&resolved(2, 1), true).unwrap();
    p.enqueue("d", &w, 100);
    let t = p.take_due(100).remove(0).1;
    p.sent("d", &t, 100);
    // "Allowed from iPhone" was sent; the hook was gone.
    let expired = ev(
        3,
        EventBody::ApprovalResolved {
            n: 1,
            decision: ApprovalResolution::Expired,
            by: None,
        },
    );
    let c = p.observe(&expired, true).unwrap();
    p.enqueue("d", &c, 101);
    let due = p.take_due(200);
    assert_eq!(due.len(), 1, "the correction goes");
    p.sent("d", &due[0].1, 200);
    // Nothing more for it.
    p.enqueue("d", &c, 201);
    assert!(p.take_due(300).is_empty());
    // Behind a newer approval that is resolved before it leaves, it still goes.
    let mut p = Planner::default();
    p.shown("d", S, 1);
    p.enqueue("d", &w, 100);
    let t = p.take_due(100).remove(0).1;
    p.sent("d", &t, 100);
    let b = p.observe(&approval(4, 2), true).unwrap();
    p.enqueue("d", &b, 101);
    p.enqueue("d", &c, 102);
    let wb = p.observe(&resolved(5, 2), true).unwrap();
    p.enqueue("d", &wb, 103);
    let due = p.take_due(200);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].1.event.seq, 3, "the correction");
    // Nor after a newer approval was shown.
    let mut p = Planner::default();
    p.shown("d", S, 1);
    p.enqueue("d", &w, 100);
    let t = p.take_due(100).remove(0).1;
    p.sent("d", &t, 100);
    let b = p.observe(&approval(4, 2), true).unwrap();
    p.enqueue("d", &b, 120);
    let t = p.take_due(120).remove(0).1;
    p.sent("d", &t, 120);
    p.enqueue("d", &c, 121);
    assert!(p.take_due(300).is_empty());
}

#[test]
fn a_withdrawal_that_failed_is_tried_again_unless_replaced() {
    let mut p = Planner::default();
    p.shown("d", S, 1);
    let w = p.observe(&resolved(2, 1), true).unwrap();
    p.enqueue("d", &w, 100);
    let t = p.take_due(100).remove(0).1;
    p.retry("d", t, 160);
    assert_eq!(p.next_due(), Some(160));
    assert_eq!(p.take_due(160)[0].1.n(), Some(1));
}

#[test]
fn an_approval_stays_complete_only_while_nothing_it_shows_is_dropped() {
    let mut p = Planner::default();
    let mut ev = approval(7, 4);
    if let EventBody::ApprovalRequested {
        diff,
        session_rules,
        ..
    } = &mut ev.body
    {
        *diff = None;
        *session_rules = Some(json!([{"type": "addRules", "destination": "session"}]));
    }
    let t = p.observe(&ev, true).unwrap();
    let s = session();
    let whole = content(&t, &s, "time-sensitive", 0);
    assert!(whole["event"]["session_rules"].is_array());
    assert_eq!(whole["complete"], true);
    // No diff to drop: still all there.
    assert_eq!(content(&t, &s, "time-sensitive", 1)["complete"], true);
    let no_input = content(&t, &s, "time-sensitive", 2);
    assert!(no_input["event"].get("session_rules").is_none());
    assert_eq!(no_input["complete"], false);
}

#[test]
fn an_approval_whose_diff_is_only_its_size_is_not_complete() {
    let mut p = Planner::default();
    let mut ev = approval(7, 4);
    if let EventBody::ApprovalRequested {
        diff, diff_partial, ..
    } = &mut ev.body
    {
        // As masking may have left it: only the flag tells.
        *diff = Some("/w/big.txt: +1 -40000 ****".into());
        *diff_partial = true;
    }
    let t = p.observe(&ev, true).unwrap();
    assert_eq!(
        content(&t, &session(), "time-sensitive", 0)["complete"],
        false
    );
}

#[test]
fn a_copy_of_a_shown_approval_resolved_before_it_leaves_is_withdrawn() {
    let mut p = Planner::default();
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let first = p.take_due(100).remove(0).1;
    p.sent("d", &first, 100);
    // Queued again after the worker fell behind, then resolved.
    p.enqueue("d", &a, 101);
    let w = p.observe(&resolved(2, 1), true).unwrap();
    p.enqueue("d", &w, 102);
    let due = p.take_due(110);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].1.kind, AlertKind::Resolved);
}

#[test]
fn one_alert_per_slot_is_sent_at_a_time_in_order() {
    let mut p = Planner::default();
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let first = p.take_due(100).remove(0).1;
    // A newer one comes while the first is being sent: it waits for its outcome.
    let b = p.observe(&approval(2, 2), true).unwrap();
    p.enqueue("d", &b, 101);
    assert!(p.take_due(200).is_empty());
    assert_eq!(p.next_due(), None);
    p.sent("d", &first, 102);
    assert_eq!(p.take_due(200)[0].1.n(), Some(2));
}

#[test]
fn an_unreachable_gateway_is_tried_again_soon_then_less_often() {
    assert_eq!(unreachable_wait(0), 5);
    assert_eq!(unreachable_wait(1), 10);
    assert_eq!(unreachable_wait(4), RETRY_AFTER);
    let mut p = Planner::default();
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let mut t = p.take_due(100).remove(0).1;
    t.attempts += 1;
    p.retry("d", t, 105);
    let due = p.take_due(105);
    assert_eq!(due[0].1.attempts, 1);
}

#[test]
fn a_withdrawal_follows_an_approval_resolved_while_it_was_being_sent() {
    let mut p = Planner::default();
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let sending = p.take_due(100).remove(0).1;
    let w = p.observe(&resolved(2, 1), true).unwrap();
    p.enqueue("d", &w, 101);
    p.sent("d", &sending, 102);
    let due = p.take_due(200);
    assert_eq!(
        (due[0].1.kind, due[0].1.n()),
        (AlertKind::Resolved, Some(1))
    );
    // One that didn't leave needs none.
    let mut p = Planner::default();
    p.enqueue("d", &a, 100);
    let sending = p.take_due(100).remove(0).1;
    p.enqueue("d", &w, 101);
    p.not_sent("d", &sending, 102);
    assert!(p.take_due(200).is_empty());
}

#[test]
fn an_approval_resolved_while_being_sent_keeps_its_withdrawal_behind_a_newer_one() {
    let mut p = Planner::default();
    let a = p.observe(&approval(1, 1), true).unwrap();
    p.enqueue("d", &a, 100);
    let sending = p.take_due(100).remove(0).1;
    let wa = p.observe(&resolved(2, 1), true).unwrap();
    p.enqueue("d", &wa, 101);
    let b = p.observe(&approval(3, 2), true).unwrap();
    p.enqueue("d", &b, 102);
    p.sent("d", &sending, 103);
    // B is resolved before it leaves: A's withdrawal goes.
    let wb = p.observe(&resolved(4, 2), true).unwrap();
    p.enqueue("d", &wb, 104);
    let due = p.take_due(200);
    assert_eq!(
        (due[0].1.kind, due[0].1.n()),
        (AlertKind::Resolved, Some(1))
    );

    // One that didn't reach the gateway, resolved meanwhile: neither goes again.
    let mut p = Planner::default();
    p.enqueue("d", &a, 100);
    let sending = p.take_due(100).remove(0).1;
    p.enqueue("d", &wa, 101);
    p.retry("d", sending, 105);
    assert!(p.take_due(200).is_empty());
}
