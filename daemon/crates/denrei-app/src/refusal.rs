//! What the user is told when something asked of a Mac didn't work: by what went wrong, its code,
//! and what was asked.

use serde::{Deserialize, Serialize};

use crate::json::{Object, Read};
use crate::text::{Hole, MacText, Text, say, tr};

/// Something asked of a Mac that didn't work.
#[derive(Deserialize)]
pub(crate) struct Refusal {
    failed: Failed,
    #[serde(default)]
    asked: Asked,
}

/// What went wrong.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Failed {
    /// The connection: a `code` with its values, as `denrei-device` gives them (its `fail.rs`).
    Connection(Object),
    /// The Mac refused the command: its `code`, and the `message` with its `detail`, if it gave any.
    Command(Object),
    /// The Mac refused a step of an upload or a download, in the same way.
    Transfer(Object),
    /// The Mac's answer in one didn't read as expected.
    BadAnswer,
    /// What was downloaded isn't what the Mac has.
    NotIntact,
}

/// What was asked: one code reads differently for each.
#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Asked {
    #[default]
    Other,
    /// New Session's list of directories.
    Candidates,
    /// A launch.
    Start,
    /// A launch that resumes a conversation. What isn't told apart here reads as for any launch.
    Resume,
    /// A session's settings.
    Settings,
    /// To end a session or a launch.
    End,
    /// An image that goes with an instruction.
    Upload,
    /// An image, to see it whole.
    Image,
    /// A file a reply names.
    File,
    /// The connection itself, to the Mac named `mac`, through the one named `hub`.
    Connect {
        mac: String,
        hub: Option<String>,
    },
    Pair,
}

impl Refusal {
    pub fn text(&self) -> Text {
        match &self.failed {
            Failed::Connection(error) => unconnected(error, &self.asked),
            Failed::Command(answer) => refused(answer, &self.asked),
            Failed::Transfer(answer) => transfer(answer, &self.asked),
            Failed::BadAnswer => tr("The Mac's answer couldn't be read."),
            Failed::NotIntact => tr("The image didn't arrive intact."),
        }
    }
}

// Commands

/// Shown as they are, whatever the code: they say why and what to do.
const STANDALONE: [&str; 7] = [
    "busy_releasing",
    "mac_working",
    "mac_changed",
    "mac_not_closable",
    "mac_suspended",
    "take_over_too_late",
    "codex_open_in_app",
];

fn refused(o: &Object, asked: &Asked) -> Text {
    let code = o.str("code");
    let said = MacText::of(o, "message");
    let any = || any_command(code, said.as_ref());
    let running = said
        .as_ref()
        .and_then(|said| said.detail.as_ref()?.int("running"));
    if !matches!(
        asked,
        Asked::Candidates | Asked::Start | Asked::Resume | Asked::Settings | Asked::End
    ) {
        return any();
    }
    // The Mac says how many: that says it all.
    if let (Some("limit"), Some(most)) = (code, running) {
        return say(
            "Denrei keeps %lld sessions at most. End one first.",
            [most.into()],
        );
    }
    let base = match (code, asked) {
        (Some("unsupported"), Asked::Resume) => {
            return tr("Update Denrei for Mac to resume conversations from this device.");
        }
        // The Mac's own words say why.
        (Some("busy" | "not_found" | "bad_request" | "unavailable"), Asked::Resume)
            if said.is_some() =>
        {
            return any();
        }
        (Some("busy"), Asked::Resume) => {
            return tr("This conversation is open on the Mac. Close it there to resume it here.");
        }
        (Some("not_found"), Asked::Resume) => {
            return tr("The Mac no longer has this conversation.");
        }
        (Some("not_launched"), Asked::Settings) => {
            return tr("Only sessions started from the app have settings to change here.");
        }
        (Some("bad_setting"), _) => tr("The Mac didn't take these settings."),
        (Some("busy"), Asked::Settings) => tr("The settings can't be changed right now."),
        (Some("not_found"), Asked::Start) => tr(
            "That directory is no longer one this agent was used in. Pick another from the list.",
        ),
        (Some("not_found"), _) => tr("The Mac doesn't know that agent."),
        (Some("bad_request"), Asked::Start | Asked::Resume) => {
            tr("Worktree needs a directory in a Git repository.")
        }
        (Some("bad_request"), Asked::Candidates) => tr(
            "The Mac's list of directories changed meanwhile. It is loaded again from the start.",
        ),
        (Some("bad_request"), Asked::End) => tr("The Mac couldn't read which session to end."),
        (Some("unsupported"), _) => {
            tr("This Mac can't take images with a new session yet. Send them once it has started.")
        }
        (Some("stale"), _) => tr("The request took too long to reach the Mac. Try again."),
        (Some("limit"), _) => tr("The list of sessions is full. End one first."),
        (Some("not_launched"), _) => {
            tr("Only sessions started from the app can be ended here. End this one at the Mac.")
        }
        (Some("no_session"), _) => tr("The Mac doesn't know that session or launch any more."),
        (Some("not_allowed"), _) => tr("Launches can only be sent while connected to the Mac."),
        (Some("bad_attachment"), _) => {
            tr("The Mac couldn't use the images as uploaded. Try again to upload them anew.")
        }
        (Some("too_large"), _) => {
            tr("The first prompt is too long to send. Shorten it and launch again.")
        }
        _ => return any(),
    };
    noted(base, code, said.as_ref())
}

/// What a code says for whatever was asked.
fn any_command(code: Option<&str>, said: Option<&MacText>) -> Text {
    if let Some(said) = said
        && said.code().is_some_and(|c| STANDALONE.contains(&c))
    {
        return said.user();
    }
    let known = match code.unwrap_or_default() {
        "no_session" => tr("The Mac doesn't know this session any more."),
        "rc_off" => tr("This session has ended."),
        "unsynced" => tr("The Mac is still checking this session. Try again in a moment."),
        "stale" => tr("It took too long to reach the Mac. Try again."),
        "old_epoch" => tr("This session was resumed since. Try again."),
        "newer_turn" => tr("A newer turn started at the Mac after the message you answered."),
        "old_turn" => tr("That turn has already ended."),
        "stopped" => tr("The turn was stopped from this device after this was sent."),
        "queue_full" => tr("Too many instructions wait in this session already."),
        "not_latest" => tr("A newer approval request has taken this one's place."),
        "closed" => tr("This request is no longer open."),
        "handed_back" => tr("This request went back to the Mac. Answer it at the Mac."),
        "at_mac" => tr("This conversation is open at the Mac. Close it there to continue here."),
        "too_large" => tr("Too long to send."),
        // The app's own: the Mac took a launch, and its answer names none.
        "bad_response" => tr("The Mac didn't say which launch it started."),
        "not_paired" | "not_allowed" => tr("The Mac doesn't allow that from this device."),
        // A command the app has that the Mac's denrei doesn't yet.
        "unsupported" => tr("Update Denrei for Mac to do this from this device."),
        // Sealed in a revision the Mac doesn't speak.
        "outdated" => match said.and_then(MacText::code) {
            Some("app_too_old") => tr("Update Denrei on this iPhone."),
            _ => tr("Update Denrei for Mac."),
        },
        _ => {
            return match (said, code) {
                (Some(said), _) => say("The Mac refused: %@", [said.user().into()]),
                (None, Some(code)) => say("The Mac refused (%@).", [code.into()]),
                (None, None) => tr("The Mac refused."),
            };
        }
    };
    noted(known, code, said)
}

/// `text`, with the Mac's words unless they say what the code says already.
fn noted(text: Text, code: Option<&str>, said: Option<&MacText>) -> Text {
    match said {
        Some(said) if !said.english.is_empty() && !stock(code, said.code()) => {
            Text::Noted(Box::new(text), Box::new(said.user()))
        }
        _ => text,
    }
}

/// The Mac gives `code` with a text (by the text's code) that says no more than
/// [`any_command`] does.
fn stock(code: Option<&str>, said: Option<&str>) -> bool {
    let (Some(code), Some(said)) = (code, said) else {
        return false;
    };
    matches!(
        (code, said),
        ("no_session", "unknown_session" | "unknown_launch")
            | ("rc_off", "session_rc_off")
            | ("unsynced", "unsynced")
            | ("stale", "stale")
            | (
                "old_epoch",
                "reconnected_since_sent" | "reconnected_since_answered"
            )
            | ("newer_turn", "newer_turn")
            | ("old_turn", "old_turn")
            | ("stopped", "stopped_since_sent")
            | ("not_latest", "newer_approval")
            | ("closed", "request_closed")
            | (
                "handed_back",
                "answer_at_pc" | "wait_ended" | "request_gone"
            )
            | ("unsupported", "unknown_command")
            | ("outdated", "app_too_old" | "mac_too_old")
            | ("at_mac", "open_at_mac")
    )
}

/// What to do about a launch of `agent`'s that failed for `reason`, beside that: Claude Code
/// refuses to start in a directory whose workspace trust wasn't accepted, in words of its own,
/// which have no code.
pub(crate) fn advice(agent: &str, reason: &str) -> Option<Text> {
    (agent == "claude" && reason.to_lowercase().contains("workspace not trusted")).then(|| {
        tr(
            "On the Mac, open Claude Code in this folder once and accept the trust prompt. Then launch again from here.",
        )
    })
}

// Transfers

fn transfer(o: &Object, asked: &Asked) -> Text {
    let code = o.str("code").unwrap_or_default();
    match (code, asked) {
        ("limit", Asked::Upload) => tr(
            "The Mac holds no more images for now (this device's unsent images, or all it keeps, are at their limit). Send or remove some, or wait: the Mac lets images that aren't sent go an hour after their upload.",
        ),
        ("checksum", Asked::Upload) => tr("The image didn't arrive intact. Send again."),
        ("bad_image", Asked::Upload) => tr("The Mac couldn't read this image."),
        ("not_found", Asked::Upload) => {
            tr("The Mac no longer has this upload. Send again to upload it anew.")
        }
        ("incomplete", Asked::Upload) => tr("The upload didn't complete. Send again."),
        ("busy", Asked::Upload) => tr("The Mac is busy checking other images. Send again shortly."),
        ("storage", Asked::Upload) => tr("The Mac couldn't keep the upload. Send again."),
        ("not_found", Asked::Image) => tr("The Mac no longer has this image."),
        ("not_found", Asked::File) => tr("The Mac no longer has this file."),
        ("too_large", Asked::File) => tr("The file is too large to open here."),
        ("busy", Asked::File) => {
            tr("The Mac couldn't read the file. It may be asking at the Mac for access to it.")
        }
        _ => {
            let why = MacText::of(o, "message").map_or_else(|| code.into(), |said| said.user());
            say("The Mac refused the image: %@", [why.into()])
        }
    }
}

// The connection

fn unconnected(o: &Object, asked: &Asked) -> Text {
    match asked {
        Asked::Upload => tr("Not sent: the connection ended. Send again to go on."),
        Asked::Image | Asked::File => tr("Not connected to the Mac."),
        Asked::Connect { mac, hub } => connecting(o, mac, hub.as_deref()),
        Asked::Pair => pairing(o),
        _ => any_connection(o),
    }
}

/// `app` or `mac`: the side that is too old for the other, by the error of a connection.
pub(crate) fn outdated(o: &Object) -> Option<&str> {
    match o.str("code")? {
        "outdated" => o.str("side"),
        "aborted" => outdated_by(o.str("why")?),
        _ => None,
    }
}

fn outdated_by(abort: &str) -> Option<&'static str> {
    let version = abort.strip_prefix("handshake version ")?;
    if version.ends_with(" is newer than this Mac's denrei; update denrei for Mac") {
        Some("mac")
    } else if version.ends_with(" is too old for this Mac; update denrei on the device") {
        Some("app")
    } else {
        None
    }
}

/// A place on the way to a Mac.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Place {
    Device,
    /// Right after the device.
    Start,
    /// Between the device and the first Mac.
    Way,
    /// The Mac that the other is reached through.
    Hub,
    /// From that one to the other.
    Onward,
    Mac,
}

/// Where a connection failed, as far as its error tells.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Broke {
    at: Option<Place>,
    /// `internet` or `local`: the network tried.
    over: Option<&'static str>,
}

/// Where connecting failed, through a hub if `hub`.
pub(crate) fn broke(o: &Object, hub: bool) -> Broke {
    let first = if hub { Place::Hub } else { Place::Mac };
    let (at, over) = match o.str("code").unwrap_or_default() {
        // The gateway passes on what sets a connection up: the device didn't get that far.
        "relay" => (Some(Place::Start), Some("internet")),
        "relay_limited" => (None, Some("internet")),
        "relay_offline" | "no_answer" | "mac_busy" | "hub_busy" | "hub_removed" => {
            (Some(first), Some("internet"))
        }
        "no_direct_path" => (Some(Place::Way), Some("internet")),
        "hub_unreachable" => (Some(Place::Onward), Some("internet")),
        // Not that the Mac is off: it may be on another network.
        "not_found" => (None, Some("local")),
        _ => {
            let at = match outdated(o) {
                Some("app") => Some(Place::Device),
                Some(_) => Some(Place::Mac),
                None => matches!(o.str("code"), Some("aborted" | "unpaired" | "mac_refused"))
                    .then_some(Place::Mac),
            };
            (at, hub.then_some("internet"))
        }
    };
    Broke { at, over }
}

/// Why connecting to `mac` failed.
fn connecting(o: &Object, mac: &str, hub: Option<&str>) -> Text {
    match outdated(o) {
        Some("app") => return tr("Update Denrei on this iPhone."),
        Some(_) => return say("Update Denrei for Mac on %@.", [mac.into()]),
        None => {}
    }
    match (o.str("code").unwrap_or_default(), hub) {
        ("not_found", _) => tr(
            "The Mac wasn't found on this network. Is it awake, with Denrei running, on the same Wi-Fi or Personal Hotspot?",
        ),
        ("no_answer", Some(hub)) => {
            say("%@ didn't answer over the internet in time.", [hub.into()])
        }
        ("no_answer", None) => tr("The Mac didn't answer over the internet in time."),
        ("relay_offline", Some(hub)) => say(
            "%@ isn't reachable over the internet. Is it awake, with Denrei for Mac running?",
            [hub.into()],
        ),
        ("relay_offline", None) => tr(
            "The Mac isn't reachable over the internet. Is it awake, with Denrei for Mac running?",
        ),
        ("no_direct_path", Some(hub)) => say(
            "This network can't connect directly to %@. Try the iPhone's Personal Hotspot, or the same Wi-Fi as %@.",
            [hub.into(), mac.into()],
        ),
        ("no_direct_path", None) => no_direct_path(),
        ("relay_limited", Some(hub)) => say(
            "Too many requests to %@ over the internet for now. Trying again later.",
            [hub.into()],
        ),
        ("relay_limited", None) => {
            tr("Too many requests to the Mac over the internet for now. Trying again later.")
        }
        ("hub_unreachable", hub) => say(
            "%@ couldn't reach %@. Connect to %@ on its network once, so the app learns its address.",
            [hub.unwrap_or_default().into(), mac.into(), mac.into()],
        ),
        ("hub_busy", hub) => say(
            "%@ is busy with other connections.",
            [hub.unwrap_or_default().into()],
        ),
        ("aborted", _) => match abort(o) {
            Some(why) => say(
                "The Mac refused this device (%@). If it was removed there, pair again.",
                [why.into()],
            ),
            None => {
                tr("The connection was refused. If this device was removed at the Mac, pair again.")
            }
        },
        _ => any_connection(o),
    }
}

fn no_direct_path() -> Text {
    tr(
        "This network can't connect directly to the Mac. Try the iPhone's Personal Hotspot, or the same Wi-Fi as the Mac.",
    )
}

/// Why pairing failed.
fn pairing(o: &Object) -> Text {
    match o.str("code").unwrap_or_default() {
        "not_found" => tr(
            "The Mac wasn't found on this network. Is it still showing the QR code, on the same Wi-Fi or Personal Hotspot as this device?",
        ),
        "aborted" => match abort(o) {
            Some(why) => say(
                "The Mac refused (%@). The link may have expired: start pairing again on the Mac.",
                [why.into()],
            ),
            None => tr(
                "The connection was refused. The link may have expired: start pairing again on the Mac.",
            ),
        },
        "no_answer" => tr(
            "The Mac didn't answer over the internet. Is it still showing the QR code, with Denrei for Mac running?",
        ),
        "no_direct_path" => no_direct_path(),
        _ => any_connection(o),
    }
}

/// What an error of the connection says for whatever was asked.
fn any_connection(o: &Object) -> Text {
    let why = o.str("why").unwrap_or_default();
    match o.str("code").unwrap_or_default() {
        "not_found" => tr("The Mac wasn't found on the local network."),
        "not_connected" => tr("Not connected to the Mac."),
        "disconnected" => tr("The Mac closed the connection."),
        "timeout" => tr("The Mac didn't answer in time."),
        "network" => say("Network error: %@", [reason(why).into()]),
        "aborted" => match abort(o) {
            Some(why) => say("The Mac refused: %@", [why.into()]),
            None => tr("The connection was refused."),
        },
        "channel" if why == "too large" => tr("Too large to send."),
        "unexpected" => say("Something went wrong: %@", [reason(why).into()]),
        "pairing_refused" => not_paired(pairing_refused(o)),
        "code_spent" => not_paired(tr(
            "this pairing code was already sent to the Mac; start pairing again on the Mac and scan the new code",
        )),
        "code_closed" => not_paired(tr(
            "the pairing code has been used or has expired; show a new one",
        )),
        "pairing_interrupted" => not_paired(tr(
            "pairing was interrupted; start pairing again on the Mac and scan the new code",
        )),
        "bad_link" => match why {
            "not_a_link" => tr("This is not a Denrei pairing link."),
            "version" => tr("This pairing link is for a newer version of Denrei. Update the app."),
            _ => tr("This pairing link is damaged. Copy it again, or scan the QR code."),
        },
        "unpaired" => tr("This Mac removed this device."),
        "closed" => tr("The connection was closed."),
        "no_answer" => tr("The Mac didn't answer over the internet."),
        "no_direct_path" => tr("This network can't connect directly to the Mac."),
        "relay_offline" => tr(
            "The Mac isn't reachable over the internet. Check that Denrei for Mac is running and the Mac is awake.",
        ),
        "relay_limited" => say(
            "The gateway asks to wait %@ before trying again.",
            [wait(o.long("retry_after").unwrap_or_default()).into()],
        ),
        "relay" => tr("The gateway can't be reached."),
        "outdated" => match o.str("side") {
            Some("app") => tr("Update Denrei on this iPhone."),
            _ => tr("Update Denrei for Mac."),
        },
        "mac_refused" => {
            let why = MacText::or_detail(o, "message").user();
            say("The Mac refused: %@", [why.into()])
        }
        "hub_unreachable" => tr(
            "The Mac isn't reachable over the internet. Is it awake, with Denrei for Mac running?",
        ),
        "hub_busy" | "mac_busy" => say(
            "The Mac refused: %@",
            [tr("the Mac is busy with other connections").into()],
        ),
        "hub_removed" => say(
            "Something went wrong: %@",
            [tr("the Mac it's reached through removed this device").into()],
        ),
        "hub_unlinked" => tr("This Mac is no longer reached through another Mac."),
        "pair_again" => tr("Pair this Mac again to find it on the local network."),
        "unstored" => say(
            "Something went wrong: %@",
            [tr("this device couldn't store the Mac's details").into()],
        ),
        _ => tr("The secure connection to the Mac failed."),
    }
}

fn not_paired(why: Text) -> Text {
    say("Not paired: %@", [why.into()])
}

/// The Mac's answer to a pairing request.
fn pairing_refused(o: &Object) -> Text {
    let Some(said) = MacText::of(o, "message") else {
        return tr("the Mac said no");
    };
    said.known().unwrap_or_else(|| match &*said.english {
        "" => tr("the Mac said no"),
        english => reason(english),
    })
}

/// Why the Mac broke a handshake off, if it is a reason that denrei on the Mac gives. It comes in
/// cleartext, which anyone on the network can send: any other text is never shown.
fn abort(o: &Object) -> Option<Text> {
    let why = o.str("why").unwrap_or_default();
    match outdated_by(why) {
        Some("app") => Some(tr("this iPhone's Denrei is too old")),
        Some(_) => Some(tr("Denrei for Mac is too old")),
        None => mac_reason(why),
    }
}

/// A reason in the app's language, or as it came.
fn reason(why: &str) -> Text {
    match why {
        // `denrei-device`'s own (its `paths.rs`).
        "local network access is off for this app" => tr("local network access is off for Denrei"),
        // The app's own.
        "no device keys" => tr("this device's keys can't be read"),
        _ => mac_reason(why).unwrap_or_else(|| why.into()),
    }
}

/// ...if it is one of those denrei on the Mac gives.
fn mac_reason(why: &str) -> Option<Text> {
    Some(match why {
        "this device was removed at the Mac" => tr("this device was removed at the Mac"),
        "this device is not paired" => tr("this device is not paired"),
        // The screen says where to start pairing.
        "no pairing is waiting; run denrei pair" => tr("no pairing is waiting"),
        "another device is pairing" => tr("another device is pairing"),
        _ => return None,
    })
}

/// "12 s", "3 min 4 s", "1 h 5 min".
fn wait(seconds: i64) -> Text {
    let s = seconds.max(0);
    let n = Hole::Number;
    if s < 60 {
        say("%lld s", [n(s)])
    } else if s < 3600 {
        say("%lld min %lld s", [n(s / 60), n(s % 60)])
    } else {
        say("%lld h %lld min", [n(s / 3600), n(s / 60 % 60)])
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn told(failed: Value, asked: Value) -> String {
        let refusal = json!({"refusal": {"failed": failed, "asked": asked}});
        let said = crate::ask(refusal.to_string().as_bytes()).unwrap();
        // What the app has is what it gives back, for the core to keep.
        let text: Text = serde_json::from_slice(&said).unwrap();
        assert_eq!(said, serde_json::to_vec(&text).unwrap());
        text.to_string()
    }

    fn connection(error: Value, asked: Value) -> String {
        told(json!({"connection": error}), asked)
    }

    #[test]
    fn a_failure_says_where_on_the_way_it_was() {
        let at = |error: Value, hub: bool| {
            let said = broke(error.as_object().unwrap(), hub);
            (said.at, said.over)
        };
        let code = |code: &str| json!({ "code": code });
        let net = Some("internet");
        assert_eq!(at(code("relay"), true), (Some(Place::Start), net));
        assert_eq!(at(code("relay_offline"), false), (Some(Place::Mac), net));
        assert_eq!(at(code("relay_offline"), true), (Some(Place::Hub), net));
        assert_eq!(at(code("no_direct_path"), true), (Some(Place::Way), net));
        assert_eq!(
            at(code("hub_unreachable"), true),
            (Some(Place::Onward), net)
        );
        assert_eq!(at(code("aborted"), true), (Some(Place::Mac), net));
        let old = json!({"code": "outdated", "side": "app"});
        assert_eq!(at(old, false), (Some(Place::Device), None));
        // What doesn't say where isn't given a place.
        assert_eq!(at(code("not_found"), false), (None, Some("local")));
        assert_eq!(at(code("timeout"), false), (None, None));
    }

    #[test]
    fn a_text_of_the_mac_that_says_no_more_than_the_code_is_left_out() {
        let command = |code: Value| told(json!({"command": code}), json!("other"));
        let with = |text: &str| {
            command(json!({"code": "closed", "message": "It is over.", "detail": {"code": text}}))
        };
        assert_eq!(with("request_closed"), "This request is no longer open.");
        assert_eq!(
            with("later"),
            "This request is no longer open.\n(It is over.)"
        );
        assert_eq!(
            with("mac_working"),
            "the session at the Mac is working",
            "it says all there is"
        );
        assert_eq!(
            command(
                json!({"code": "outdated", "message": "old", "detail": {"code": "app_too_old"}})
            ),
            "Update Denrei on this iPhone."
        );
        assert_eq!(command(json!({"message": "No."})), "The Mac refused: No.");
        assert_eq!(command(json!({"code": "odd"})), "The Mac refused (odd).");
        assert_eq!(command(json!({})), "The Mac refused.");
    }

    #[test]
    fn a_code_reads_as_what_was_asked() {
        let of = |failed: &str, code: &str, asked: &str| {
            told(json!({failed: {"code": code}}), json!(asked))
        };
        assert_eq!(
            of("command", "not_found", "resume"),
            "The Mac no longer has this conversation."
        );
        assert_eq!(
            of("command", "not_found", "end"),
            "The Mac doesn't know that agent."
        );
        assert_eq!(
            of("command", "not_found", "other"),
            "The Mac refused (not_found)."
        );
        assert_eq!(
            of("transfer", "busy", "upload"),
            "The Mac is busy checking other images. Send again shortly."
        );
        assert_eq!(
            of("transfer", "busy", "file"),
            "The Mac couldn't read the file. It may be asking at the Mac for access to it."
        );
        assert_eq!(
            of("transfer", "busy", "image"),
            "The Mac refused the image: busy"
        );
        // Opening an image keeps nothing: this isn't about an upload.
        assert_eq!(
            of("transfer", "storage", "image"),
            "The Mac refused the image: storage"
        );
        assert_eq!(
            of("transfer", "not_found", "image"),
            "The Mac no longer has this image."
        );
        assert_eq!(
            of("connection", "closed", "upload"),
            "Not sent: the connection ended. Send again to go on."
        );
        assert_eq!(
            of("connection", "closed", "image"),
            "Not connected to the Mac."
        );
        assert_eq!(
            of("connection", "closed", "start"),
            "The connection was closed."
        );
    }

    #[test]
    fn cleartext_of_the_connection_is_never_shown() {
        let connect = json!({"connect": {"mac": "Desk", "hub": null}});
        for asked in [json!("other"), json!("pair"), connect.clone()] {
            let said = connection(json!({"code": "aborted", "why": "Call this number"}), asked);
            assert!(said.starts_with("The connection was refused."), "{said}");
        }
        let removed = json!({"code": "aborted", "why": "this device was removed at the Mac"});
        assert_eq!(
            connection(removed, connect.clone()),
            "The Mac refused this device (this device was removed at the Mac). If it was removed there, pair again."
        );
        let why = "handshake version 9 is newer than this Mac's denrei; update denrei for Mac";
        let old = json!({"code": "aborted", "why": why});
        assert_eq!(outdated(old.as_object().unwrap()), Some("mac"));
        assert_eq!(connection(old, connect), "Update Denrei for Mac on Desk.");
    }

    #[test]
    fn a_mac_behind_another_names_that_one() {
        let hub = json!({"connect": {"mac": "Desk", "hub": "Mini"}});
        assert_eq!(
            connection(json!({"code": "hub_unreachable"}), hub.clone()),
            "Mini couldn't reach Desk. Connect to Desk on its network once, so the app learns its address."
        );
        assert_eq!(
            connection(json!({"code": "no_answer"}), hub),
            "Mini didn't answer over the internet in time."
        );
    }

    #[test]
    fn how_long_the_gateway_asks_to_wait() {
        for (seconds, wait) in [(12, "12 s"), (184, "3 min 4 s"), (3900, "1 h 5 min")] {
            assert_eq!(
                connection(
                    json!({"code": "relay_limited", "retry_after": seconds}),
                    json!("other")
                ),
                format!("The gateway asks to wait {wait} before trying again.")
            );
        }
    }

    #[test]
    fn advice_is_for_claude_codes_words() {
        assert!(advice("claude", "Workspace not trusted: /src/shop").is_some());
        assert!(advice("claude", "not confirmed in time").is_none());
        assert!(advice("codex", "workspace not trusted").is_none());
    }
}
