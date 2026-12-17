//! Live Activities: `liveactivity.token` and `liveactivity.end`, and what the engine keeps
//! for them (docs/spec/05-protocol.md#live-activities).

use super::*;
use crate::keys::HostKeys;
use crate::push::tests::{Device, binding};
use crate::store::LiveStartRec;
use denrei_proto::ids::b64;
use denrei_proto::push::{Address, BINDING_LIFETIME, Purpose};
use rand_core::OsRng;
use std::sync::Arc;

/// An engine with host keys and a paired device, and the session rc on.
struct Setup {
    e: Engine,
    keys: Arc<HostKeys>,
    d: Device,
    _dir: tempfile::TempDir,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(HostKeys::create(dir.path()).unwrap());
    let mut e = engine();
    e.set_host_keys(keys.clone());
    let d = Device::new("phone");
    e.add_device(d.rec.clone()).unwrap();
    let _w = on_and_wait(&mut e);
    Setup {
        e,
        keys,
        d,
        _dir: dir,
    }
}

impl Setup {
    /// An address of the device's for one activity's token.
    fn address(&self, generation: u64) -> Value {
        self.address_as(&self.d.sign, LIVE_APP, generation)
    }

    fn address_as(&self, owner: &p256::ecdsa::SigningKey, app: &str, generation: u64) -> Value {
        let now = crate::util::now_secs();
        let owner_text = b64(&denrei_proto::ids::pub_bytes(owner.verifying_key()));
        let a = Address::issue(
            owner,
            binding("ab".repeat(32).as_str(), app, &owner_text, now),
            self.keys.sign.verifying_key(),
            Purpose::Peer,
            generation,
            now + BINDING_LIFETIME,
        )
        .unwrap();
        serde_json::to_value(a).unwrap()
    }

    fn token(&mut self, activity: &str, generation: u64, reference: Option<&str>) -> CommandResult {
        let address = self.address(generation);
        self.token_with(activity, SID, address, reference)
    }

    fn token_with(
        &mut self,
        activity: &str,
        sid: &str,
        address: Value,
        reference: Option<&str>,
    ) -> CommandResult {
        let id = self.d.rec.id.clone();
        self.e.device_command(
            "phone",
            &id,
            &cmd(CommandOp::LiveActivityToken {
                activity: activity.into(),
                s: sid.into(),
                address,
                reference: reference.map(str::to_owned),
            }),
        )
    }
}

fn code(r: &CommandResult) -> &str {
    r.code.as_deref().unwrap_or("ok")
}

#[test]
fn a_token_is_kept_by_activity_with_its_highest_generation() {
    let mut s = setup();
    let mut live = s.e.watch_live();
    let r = s.token("A-1", 3, None);
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data, Some(json!({"activity": "A-1", "gen": 3})));
    assert!(live.has_changed().unwrap());
    live.mark_unchanged();
    let rows = s.e.live_activities();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].session_id.as_str(), rows[0].generation), (SID, 3));
    assert!(rows[0].sent.is_none());

    // An older one changes nothing and is answered with the one held; the same one again.
    let older = s.token("A-1", 2, None);
    assert_eq!(older.data, Some(json!({"activity": "A-1", "gen": 3})));
    let same = s.token("A-1", 3, None);
    assert_eq!(same.data, Some(json!({"activity": "A-1", "gen": 3})));
    assert!(!live.has_changed().unwrap());
    // A newer one replaces it; what was sent stays (with the address it went to, so the
    // new token still gets it all).
    s.e.set_live_sent(
        &s.d.rec.id,
        "A-1",
        &rows[0].address.as_ref().unwrap().sig,
        "{}",
    );
    assert!(s.token("A-1", 4, None).ok);
    let rows = s.e.live_activities();
    assert_eq!(
        (rows[0].generation, rows[0].sent.as_deref()),
        (4, Some("{}"))
    );
}

#[test]
fn a_token_is_refused_unless_it_checks_out() {
    let mut s = setup();
    for bad in ["", "a b", &"x".repeat(65), "é"] {
        assert_eq!(code(&s.token(bad, 1, None)), "bad_request", "{bad:?}");
    }
    assert_eq!(
        code(&s.token_with("A", "claude:nope", s.address(1), None)),
        "no_session"
    );
    // Another app's binding, another owner's address, something else.
    let app = s.address_as(&s.d.sign.clone(), "ios", 1);
    assert_eq!(code(&s.token_with("A", SID, app, None)), "bad_request");
    let stranger = p256::ecdsa::SigningKey::random(&mut OsRng);
    let other = s.address_as(&stranger, LIVE_APP, 1);
    assert_eq!(code(&s.token_with("A", SID, other, None)), "bad_request");
    assert_eq!(
        code(&s.token_with("A", SID, json!("x"), None)),
        "bad_request"
    );
    // Not from a paired device.
    let r = s.e.command(
        "dev",
        &cmd(CommandOp::LiveActivityToken {
            activity: "A".into(),
            s: SID.into(),
            address: s.address(1),
            reference: None,
        }),
    );
    assert_eq!(code(&r), "not_paired");
    assert!(s.e.live_activities().is_empty());
}

#[test]
fn an_activity_keeps_its_session_and_a_second_one_replaces_the_first() {
    let mut s = setup();
    assert!(s.token("A", 1, None).ok);
    assert!(s.token("B", 2, None).ok);
    let rows = s.e.live_activities();
    let a = rows.iter().find(|r| r.activity == "A").unwrap();
    let b = rows.iter().find(|r| r.activity == "B").unwrap();
    assert!(a.replaced && !b.replaced);
    // A replaced activity's new token doesn't take the session back.
    assert!(s.token("A", 3, None).ok);
    let rows = s.e.live_activities();
    assert!(rows.iter().find(|r| r.activity == "A").unwrap().replaced);
    assert!(!rows.iter().find(|r| r.activity == "B").unwrap().replaced);
    // The same activity for another session is refused.
    let mut other = s.e.sessions[SID].rec.clone();
    other.id = "claude:s2".into();
    s.e.sessions.insert(other.id.clone(), Session::new(other));
    assert_eq!(
        code(&s.token_with("A", "claude:s2", s.address(5), None)),
        "bad_request"
    );
}

#[test]
fn a_device_has_at_most_16_activities() {
    let mut s = setup();
    for i in 0..MAX_LIVE_PER_DEVICE {
        assert!(s.token(&format!("A{i}"), i as u64 + 1, None).ok);
    }
    assert_eq!(code(&s.token("B", 100, None)), "limit");
    // One it has already is still renewed.
    assert!(s.token("A0", 101, None).ok);
}

#[test]
fn a_remotely_started_activity_needs_its_reference() {
    let mut s = setup();
    let now = crate::util::now_secs();
    let start = |ref_id: &str, sid: &str, created_at| LiveStartRec {
        device_id: String::new(),
        ref_id: ref_id.into(),
        session_id: sid.into(),
        created_at,
        activity: None,
    };
    let device = s.d.rec.id.clone();
    for (r, sid, at) in [
        ("r1", SID, now),
        ("old", SID, now - LIVE_REF_LIFETIME),
        ("r2", "claude:other", now),
    ] {
        assert!(s.e.put_live_start(&LiveStartRec {
            device_id: device.clone(),
            ..start(r, sid, at)
        }));
    }
    assert_eq!(code(&s.token("A", 1, Some("nope"))), "bad_ref");
    assert_eq!(code(&s.token("A", 1, Some("old"))), "bad_ref");
    assert_eq!(code(&s.token("A", 1, Some("r2"))), "bad_ref");
    assert!(s.token("A", 1, Some("r1")).ok);
    let used =
        s.e.live_starts()
            .into_iter()
            .find(|x| x.ref_id == "r1")
            .unwrap();
    assert_eq!(
        used.activity.as_deref(),
        Some("A"),
        "kept for the hourly limits"
    );
    // Sent again with its reference, it is answered again; another activity can't take it.
    assert!(s.token("A", 1, Some("r1")).ok);
    assert!(s.token("A", 2, Some("r1")).ok);
    assert_eq!(code(&s.token("B", 1, Some("r1"))), "bad_ref");
}

#[test]
fn a_token_for_a_session_rc_off_is_refused() {
    let mut s = setup();
    assert!(s.token("K", 1, None).ok);
    assert!(
        s.e.command("dev", &cmd(CommandOp::SessionRcOff { s: SID.into() }))
            .ok
    );
    assert_eq!(code(&s.token("A", 1, None)), "rc_off");
    // A known activity still takes a new token: its end may have to go there.
    let r = s.token("K", 2, None);
    assert_eq!(r.data, Some(json!({"activity": "K", "gen": 2})));
}

#[test]
fn liveactivity_end_ends_the_activity_for_good_and_is_idempotent() {
    let mut s = setup();
    assert!(s.token("A", 1, None).ok);
    let id = s.d.rec.id.clone();
    let end = |s: &mut Setup, a: &str| {
        s.e.device_command(
            "phone",
            &id,
            &cmd(CommandOp::LiveActivityEnd { activity: a.into() }),
        )
    };
    assert!(end(&mut s, "A").ok);
    let kept = s.e.live_activities();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].ended && kept[0].address.is_none());
    assert!(end(&mut s, "A").ok);
    assert!(end(&mut s, "unknown").ok);
    assert_eq!(code(&end(&mut s, "")), "bad_request");
    // A late token, or a newer one, doesn't bring an ended activity back, even one the
    // device ended before its first token came.
    assert_eq!(code(&s.token("A", 1, None)), "ended");
    assert_eq!(code(&s.token("A", 5, None)), "ended");
    assert_eq!(code(&s.token("unknown", 1, None)), "ended");
    assert!(s.e.live_activities().iter().all(|a| a.ended));
    // Ended ones don't count against the limit, and are forgotten with the others.
    for i in 0..16 {
        assert!(s.token(&format!("L{i}"), 1, None).ok);
    }
    s.e.prune_live(crate::util::now_secs() + LIVE_LIFETIME);
    assert!(s.e.live_activities().is_empty());
    assert!(s.token("A", 6, None).ok, "forgotten after 8 hours");
}

#[test]
fn both_commands_may_come_sealed() {
    let mut s = setup();
    let d = s.d.rec.clone();
    let r = s.e.sealed_command(
        &d,
        &cmd(CommandOp::LiveActivityToken {
            activity: "A".into(),
            s: SID.into(),
            address: s.address(1),
            reference: None,
        }),
        now_ms(),
    );
    assert!(r.ok, "{r:?}");
    let r = s.e.sealed_command(
        &d,
        &cmd(CommandOp::LiveActivityEnd {
            activity: "A".into(),
        }),
        now_ms(),
    );
    assert!(r.ok, "{r:?}");
}

#[test]
fn a_revoked_device_leaves_its_activities_to_be_ended() {
    let mut s = setup();
    assert!(s.token("A", 1, None).ok);
    assert!(s.e.take_live_withdrawals().is_empty());
    s.e.revoke_device("phone").unwrap();
    let w = s.e.take_live_withdrawals();
    assert_eq!(w.len(), 1);
    assert_eq!(w[0].activity, "A");
    assert!(w[0].address.is_some());
    // Its address is gone; its generation stays, so the same token can't come back.
    let kept = s.e.live_activities();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].address.is_none());
    assert_eq!(kept[0].generation, 1);
    assert!(s.e.take_live_withdrawals().is_empty());
}

#[test]
fn live_activity_preferences() {
    let p =
        PushPrefs::parse(&json!({"live_activity": "off", "live_activity_start": true})).unwrap();
    assert_eq!(
        (p.live_activity.as_str(), p.live_activity_start),
        ("off", true)
    );
    let d = PushPrefs::parse(&json!({})).unwrap();
    assert_eq!(
        (d.live_activity.as_str(), d.live_activity_start),
        ("minimal", false)
    );
    assert!(PushPrefs::parse(&json!({"live_activity_start": "yes"})).is_err());
    // Preferences stored before the field existed still read.
    let old: PushPrefs = serde_json::from_value(json!({
        "approval": true, "question": true, "turn": "device", "connection": false,
        "problem": true, "quiet": null, "live_activity": "standard"
    }))
    .unwrap();
    assert_eq!(
        (old.live_activity.as_str(), old.live_activity_start),
        ("standard", false)
    );
}

#[test]
fn a_directory_is_masked_as_a_whole_path_first() {
    let cfg = Config {
        redact_extra_patterns: vec!["/work/client-[a-z]+".into(), "proj-[0-9]+".into()],
        ..Config::default()
    };
    let e = Engine::new(cfg, Store::open_in_memory().unwrap()).unwrap();
    // A rule for the path covers its last component, which alone wouldn't match.
    assert_eq!(e.masked_dir("/work/client-secret"), crate::redact::REDACTED);
    assert_eq!(e.masked_dir("/home/u/proj-42"), crate::redact::REDACTED);
    assert_eq!(e.masked_dir("/home/u/my-repo"), "my-repo");
}

#[test]
fn pairing_again_drops_only_the_addresses() {
    let mut s = setup();
    assert!(s.token("A", 3, None).ok);
    assert!(s.token("B", 1, None).ok);
    let id = s.d.rec.id.clone();
    let r = s.e.device_command(
        "phone",
        &id,
        &cmd(CommandOp::LiveActivityEnd {
            activity: "B".into(),
        }),
    );
    assert!(r.ok);
    s.e.keep_pairing_addresses(
        &id,
        &std::collections::BTreeMap::new(),
        crate::util::now_secs(),
        "pending_enrollment",
    )
    .unwrap();
    let a = s.e.live_activity(&id, "A").unwrap();
    assert!(a.address.is_none() && !a.ended && a.generation == 3);
    assert!(s.e.live_activity(&id, "B").unwrap().ended);
    // The end marker and the generation still hold; a newer token works.
    assert_eq!(code(&s.token("B", 9, None)), "ended");
    assert!(s.token("A", 3, None).ok);
    assert!(s.e.live_activity(&id, "A").unwrap().address.is_none());
    assert!(s.token("A", 4, None).ok);
    assert!(s.e.live_activity(&id, "A").unwrap().address.is_some());
}
