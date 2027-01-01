//! What devices are told of when work stands still until their user does something
//! (docs/spec/03-session-lifecycle.md#notifications): the events, whether what one says still
//! holds, and where each device wants it. `crate::notify` sends them.

use denrei_proto::notify::{Reason, cut_title};
use denrei_proto::rng::OsRng;
use denrei_proto::signed::Signed;
use hmac::{Hmac, KeyInit, Mac};
use rand_core::Rng;
use sha2::Sha256;

use super::*;
use crate::notify::{Group, Settings};
use crate::store::DeviceRec;
use crate::util::now_secs;

/// The secret behind what a notification replaces, in `meta`.
const SECRET: &str = "notify_secret";

/// Something a device's user is needed for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// The same in every try, and for every device.
    pub event: [u8; 16],
    /// When it happened. Unix time, milliseconds.
    pub at: i64,
    pub sid: String,
    why: Why,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Why {
    /// Approval `n` waits.
    Approval(i64),
    /// Turn `generation` ended.
    Turn { generation: i64, reason: Reason },
    /// Instructions of device `owner` were discarded.
    Undelivered { owner: String },
}

impl Notice {
    fn new(sid: &str, why: Why) -> Self {
        let mut event = [0; 16];
        OsRng.fill_bytes(&mut event);
        Self {
            event,
            at: now_ms(),
            sid: sid.to_owned(),
            why,
        }
    }

    pub fn reason(&self) -> Reason {
        match &self.why {
            Why::Approval(_) => Reason::Approval,
            Why::Turn { reason, .. } => *reason,
            Why::Undelivered { .. } => Reason::Undelivered,
        }
    }
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TurnEnd {
    Normal,
    Failed,
    /// Interrupted by someone, or it isn't known how.
    Unknown,
}

impl TurnEnd {
    /// As the driver tells it with the turn's `Stop` (`denrei_end`).
    pub(super) fn of(stop: &Value) -> Self {
        match s_str(stop, "denrei_end") {
            None => Self::Normal,
            Some("failed") => Self::Failed,
            Some(_) => Self::Unknown,
        }
    }
}

/// A device to tell, as it was paired at the time: another pairing isn't told of what came
/// before it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct To {
    pub device: String,
    pub enrollment: i64,
}

/// Where one device wants a notification, and what it says.
pub struct Target {
    pub settings: Settings,
    pub device: DeviceRec,
    /// What it replaces on the device.
    pub replaces: [u8; 16],
    pub title: Option<String>,
}

/// The events on their way to the sender.
#[derive(Default)]
pub(super) struct Notices {
    /// Those of the current operation: sent once it is stored.
    new: Vec<Notice>,
    out: Option<Out>,
    /// There is no sender, and none will come.
    off: bool,
}

struct Out {
    tx: mpsc::UnboundedSender<Notice>,
    /// This Mac's host signing key, as an address names it.
    host: String,
    secret: Vec<u8>,
}

impl Notices {
    /// Whether the Mac takes notification addresses.
    pub(super) fn takes(&self) -> bool {
        self.out.is_some()
    }

    /// What was made is stored: it goes to the sender. One made while the daemon recovers
    /// waits for it.
    pub(super) fn send(&mut self) {
        if let Some(out) = &self.out {
            for n in self.new.drain(..) {
                let _ = out.tx.send(n);
            }
        } else if self.off {
            self.new.clear();
        }
    }

    pub(super) fn drop_new(&mut self) {
        self.new.clear();
    }
}

impl Engine {
    /// Notifications can be sent: `tx` takes what devices are to be told of, and `host` is this
    /// Mac's signing key. What the restart discarded goes first.
    pub fn set_notices(
        &mut self,
        tx: mpsc::UnboundedSender<Notice>,
        host: &[u8],
    ) -> anyhow::Result<()> {
        let kept = self
            .store
            .meta(SECRET)?
            .and_then(|s| denrei_proto::ids::unb64(&s).ok())
            .filter(|s| s.len() == 32);
        let secret = match kept {
            Some(s) => s,
            None => {
                let mut s = vec![0; 32];
                OsRng.fill_bytes(&mut s);
                self.store.set_meta(SECRET, &denrei_proto::ids::b64(&s))?;
                s
            }
        };
        self.notices.out = Some(Out {
            tx,
            host: denrei_proto::ids::b64(host),
            secret,
        });
        self.notices.send();
        Ok(())
    }

    /// Notifications can't be sent: nothing is kept for a sender.
    pub fn no_notices(&mut self) {
        self.notices.off = true;
        self.notices.drop_new();
    }

    // ---------------------------------------------------------------- events

    /// Approval `n` of session `sid` opened.
    pub(super) fn note_approval(&mut self, sid: &str, n: i64) {
        if self.is_devices_turn(sid) {
            self.notices.new.push(Notice::new(sid, Why::Approval(n)));
        }
    }

    /// The agent was told that the next instruction answers its question.
    pub fn owned_asked(&mut self, sid: &str) {
        if let Some(s) = self.sessions.get_mut(sid) {
            s.asked = true;
        }
    }

    /// The turn that session `sid` showed ended, and nobody stopped it.
    pub(super) fn note_turn_end(&mut self, sid: &str, end: TurnEnd) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        let reason = match end {
            TurnEnd::Unknown => return,
            TurnEnd::Failed => Reason::Failed,
            TurnEnd::Normal if s.asked => Reason::Question,
            // The agent went on by itself, for its background work: what the user asked for was
            // told as done with the turn before.
            TurnEnd::Normal if s.own_turn => return,
            TurnEnd::Normal => Reason::Done,
        };
        if self.is_devices_turn(sid) {
            let generation = s.rec.turn_gen;
            let why = Why::Turn { generation, reason };
            self.notices.new.push(Notice::new(sid, why));
        }
    }

    /// `dropped`, instructions queued in session `sid`, were discarded, and not by the user:
    /// each device that sent some is told once.
    pub(super) fn note_undelivered(&mut self, sid: &str, dropped: &[PromptRec]) {
        let mut told: Vec<&str> = Vec::new();
        for p in dropped {
            if !told.contains(&p.owner.as_str()) {
                told.push(&p.owner);
                self.note_undelivered_of(sid, &p.owner);
            }
        }
    }

    pub(super) fn note_undelivered_of(&mut self, sid: &str, owner: &str) {
        let owner = owner.to_owned();
        self.notices
            .new
            .push(Notice::new(sid, Why::Undelivered { owner }));
    }

    /// Whether the latest turn of session `sid` came from a device: started by an instruction,
    /// or by the agent itself after one that was.
    fn is_devices_turn(&self, sid: &str) -> bool {
        self.sessions
            .get(sid)
            .is_some_and(|s| s.rec.turn_origin == Some(Origin::Device))
    }

    // ---------------------------------------------------------------- sending

    /// Whether what `n` says is still so. With the database failed, what is in memory may
    /// never have been.
    fn notice_holds(&self, n: &Notice) -> bool {
        if self.stopped || self.store_failed {
            return false;
        }
        let session = self.sessions.get(&n.sid);
        let on = session.filter(|s| s.rec.rc && s.rec.status == SessionStatus::Active);
        match &n.why {
            Why::Approval(a) => on.is_some_and(|s| s.approvals.iter().any(|x| x.n == Some(*a))),
            Why::Turn { generation, .. } => on.is_some_and(|s| {
                s.rec.turn_gen == *generation && s.rec.turn == TurnState::Idle && s.queue.is_empty()
            }),
            Why::Undelivered { .. } => true,
        }
    }

    /// The paired devices that want to be told of `n`, while it holds.
    pub fn notice_devices(&self, n: &Notice) -> Vec<To> {
        if !self.notice_holds(n) {
            return Vec::new();
        }
        let group = Group::of(n.reason());
        self.notify_settings()
            .into_iter()
            .filter(|(d, s)| {
                // A pairing made since isn't told of what came before it.
                s.on.contains(&group)
                    && d.added_at <= n.at
                    && match &n.why {
                        Why::Undelivered { owner } => *owner == d.id,
                        _ => true,
                    }
            })
            .map(|(d, _)| To {
                device: d.id,
                enrollment: d.added_at,
            })
            .collect()
    }

    /// What `device` said of its notifications, if it has, is still paired as it was then, and
    /// its address is still good.
    fn notify_settings(&self) -> Vec<(DeviceRec, Settings)> {
        let (devices, stored) = match (self.store.devices(), self.store.notify_settings()) {
            (Ok(d), Ok(s)) => (d, s),
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!(error = %e, "cannot read where notifications go");
                return Vec::new();
            }
        };
        let now = now_secs();
        stored
            .into_iter()
            .filter_map(|(id, enrollment, json)| {
                let d = devices.iter().find(|d| {
                    d.id == id
                        && d.added_at == enrollment
                        && d.revoked_at.is_none()
                        && !self.revoked_devices.contains(&id)
                })?;
                let s: Settings = serde_json::from_str(&json).ok()?;
                (s.expires > now).then(|| (d.clone(), s))
            })
            .collect()
    }

    /// Where a try to tell `to` of `n` goes now; `None` when it isn't to be told any more.
    pub fn notice_target(&self, n: &Notice, to: &To) -> Option<Target> {
        if !self.notice_holds(n) {
            return None;
        }
        let out = self.notices.out.as_ref()?;
        let (device, settings) = self.notify_settings().into_iter().find(|(d, s)| {
            d.id == to.device
                && d.added_at == to.enrollment
                && s.on.contains(&Group::of(n.reason()))
        })?;
        let title = self
            .sessions
            .get(&n.sid)
            .and_then(|s| s.rec.label.as_ref().or(s.rec.title.as_ref()))
            .map(|t| cut_title(&self.redactor.text(t)))
            .filter(|t| !t.trim().is_empty());
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&out.secret).expect("HMAC takes a key of any length");
        // A session's discarded instructions stand apart from its turns. The names have no
        // zero byte.
        let kind = match n.why {
            Why::Undelivered { .. } => "undelivered",
            _ => "turn",
        };
        mac.update([device.id.as_str(), kind, &n.sid].join("\0").as_bytes());
        let mut replaces = [0; 16];
        replaces.copy_from_slice(&mac.finalize().into_bytes()[..16]);
        Some(Target {
            settings,
            device,
            replaces,
            title,
        })
    }

    /// `notify.set` of paired device `device`, checked for its form (`crate::notify::settings`):
    /// `None` turns its notifications off.
    pub fn notify_set(
        &mut self,
        device: &str,
        command_id: &str,
        settings: Option<Settings>,
    ) -> CommandResult {
        let refuse = |code: &str, why: &str| CommandResult::err(command_id, code, Text::plain(why));
        if self.stopped || self.store_failed {
            return CommandResult::err(command_id, "storage", Text::db_unwritable());
        }
        let Some(out) = &self.notices.out else {
            return refuse("unavailable", "this Mac can't send notifications");
        };
        let Some(d) = self.active_device(device) else {
            return refuse("bad_request", "not a paired device");
        };
        let stored = match settings {
            None => self.store.drop_notify_settings(device),
            Some(s) => {
                let ours = s.address_for.device == denrei_proto::ids::b64(&d.sign_key)
                    && s.address_for.host == out.host
                    && s.address_for.enrollment == d.added_at;
                if !ours {
                    return refuse(
                        "bad_request",
                        "the address isn't this device's for this Mac and this pairing",
                    );
                }
                let json = serde_json::to_string(&s).expect("strings and numbers");
                self.store.put_notify_settings(device, d.added_at, &json)
            }
        };
        match stored {
            Ok(()) => CommandResult::ok(command_id, None),
            Err(e) => {
                tracing::warn!(error = %e, "cannot store where notifications go");
                CommandResult::err(command_id, "storage", Text::db_unwritable())
            }
        }
    }

    /// The gateway says that `address` of `device` is no longer good: it is dropped, unless the
    /// device gave another meanwhile.
    pub fn notify_gone(&mut self, device: &str, address: &Signed) {
        let current = self
            .notify_settings()
            .into_iter()
            .any(|(d, s)| d.id == device && s.address == *address);
        if self.stopped || !current {
            return;
        }
        tracing::info!(
            device,
            "the device's notification address is no longer good"
        );
        if let Err(e) = self.store.drop_notify_settings(device) {
            tracing::warn!(error = %e, "cannot drop a notification address");
        }
    }
}
