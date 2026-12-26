//! Codex threads another Codex than the resident app-server has open: what devices are told
//! of them, and what `launch.start` makes of one.

use super::launching::{CSID, Lab, THREAD, launch_id, opened};
use super::*;
use crate::launch::writers::Elsewhere;

fn app(busy: bool) -> Elsewhere {
    Elsewhere {
        app: Some("ChatGPT".into()),
        since: Some(1),
        busy: Some(busy),
    }
}

/// The lab, with the rollout of `THREAD`.
fn lab() -> Lab {
    let lab = Lab::new();
    let meta = json!({"type": "session_meta", "payload": {"id": THREAD, "cwd": lab.repo}});
    let rollout = format!("codex/sessions/2026/12/15/rollout-2026-12-15T00-00-00-{THREAD}.jsonl");
    std::fs::write(lab.root.join(rollout), format!("{meta}\n")).unwrap();
    lab
}

fn start(lab: &Lab, copy: bool) -> Command {
    cmd(CommandOp::LaunchStart {
        agent: Agent::Codex,
        path: lab.repo.clone(),
        worktree: false,
        prompt: Some("go on".into()),
        attachments: vec![],
        model: None,
        effort: None,
        mode: None,
        resume: Some(THREAD.into()),
        take_over: None,
        copy,
        read: false,
    })
}

/// Runs `c` with what was read of who has `THREAD`.
fn command(lab: &Lab, e: &mut Engine, c: &Command, by: Option<Elsewhere>) -> CommandResult {
    let (resume, history) = Engine::launch_history_wanted(c);
    let (agent, path) = Engine::launch_reads_wanted(c).unwrap();
    let mut r = crate::launch::read(agent, path.as_deref(), &lab.locations()).with_history(
        resume.as_deref(),
        None,
        &lab.locations(),
        std::time::Instant::now() + Duration::from_secs(60),
    );
    if history.is_some() {
        let past = |id: &str| crate::launch::history::Past {
            id: id.into(),
            title: Some("Fix the build".into()),
            updated_at: 1,
            empty: false,
            rollout: None,
        };
        let other = "019b2c4d-0000-7000-8000-00000000abcd";
        r.conversations = Some(Ok(Some((vec![past(THREAD), past(other)], None))));
    }
    r.elsewhere.extend(by.map(|by| (THREAD.to_owned(), by)));
    e.set_launch_reads(Some(r));
    e.command("phone", c)
}

#[test]
fn a_thread_an_app_has_opens_to_be_read_and_follows_it() {
    let lab = lab();
    let mut e = lab.engine(Config::default());
    let mut events = e.subscribe();
    let r = command(&lab, &mut e, &start(&lab, false), Some(app(true)));
    launch_id(&r);
    // Bound, but never opened: Codex isn't asked for it.
    assert!(e.take_owned_actions().is_empty());
    let mac = e.session(CSID).unwrap().launch.unwrap().mac.unwrap();
    assert_eq!(
        serde_json::to_value(&mac).unwrap(),
        json!({"place": "codex_app", "state": "busy", "app": "ChatGPT", "copy": true})
    );
    // What was sent with it goes back to the device.
    let mut told = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let EventBody::PromptState { state, detail, .. } = &ev.body {
            told.push((
                *state,
                detail
                    .as_ref()
                    .and_then(|d| d["code"].as_str().map(str::to_owned)),
            ));
        }
    }
    assert!(
        matches!(told.last(), Some((PromptState::Discarded, Some(c))) if c == "codex_open_in_app"),
        "{told:?}"
    );
    // What the app writes is shown as it comes.
    let rollout = lab.root.join(format!(
        "codex/sessions/2026/12/15/rollout-2026-12-15T00-00-00-{THREAD}.jsonl"
    ));
    let write = |lines: &[Value]| {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&rollout)
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    };
    let event =
        |kind: &str| json!({"type": "event_msg", "payload": {"type": kind, "turn_id": "t"}});
    let said = |role: &str, kind: &str, text: &str| {
        json!({"type": "response_item", "payload": {"type": "message", "role": role,
            "content": [{"type": kind, "text": text}]}})
    };
    let mut look = |e: &mut Engine, over: bool| {
        if let Some((run, mut want)) = e.follow_wanted(CSID, rollout.to_str(), over) {
            want.left = over;
            let read = want.read();
            e.caught_up(CSID, run, want, Some(read));
        }
        let mut out = Vec::new();
        while let Ok(ev) = events.try_recv() {
            match ev.body {
                EventBody::MessageUser { text, .. } => out.push(format!("> {text}")),
                EventBody::MessageAssistant {
                    markdown, is_final, ..
                } => {
                    out.push(format!("{markdown}{}", if is_final { "." } else { "" }));
                }
                _ => {}
            }
        }
        out
    };
    write(&[
        event("task_started"),
        said("user", "input_text", "fix the build"),
        said("assistant", "output_text", "looking"),
        said("assistant", "output_text", "fixed"),
    ]);
    assert_eq!(look(&mut e, false), ["> fix the build", "looking"]);
    write(&[event("task_complete")]);
    assert_eq!(look(&mut e, false), ["fixed."]);
    assert!(look(&mut e, false).is_empty());
    // Two prompts in one turn: neither has its reply yet. The app quits during it: what it said
    // last is shown.
    write(&[
        event("task_started"),
        said("user", "input_text", "the tests"),
        said("assistant", "output_text", "running them"),
        said("user", "input_text", "quickly"),
        said("assistant", "output_text", "nearly there"),
    ]);
    assert_eq!(
        look(&mut e, false),
        ["> the tests", "running them", "> quickly"]
    );
    assert!(e.codex_follow_owed(CSID));
    assert_eq!(look(&mut e, true), ["nearly there."]);
    assert!(!e.codex_follow_owed(CSID));
    // A turn with nothing but an image isn't shown under the prompt before it.
    write(&[
        event("task_started"),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user",
            "content": [{"type": "input_image", "image_url": "data:"}]}}),
        said("assistant", "output_text", "a cat"),
        event("task_complete"),
    ]);
    assert_eq!(look(&mut e, false), ["a cat."]);
    // The app crashes during a turn that wasn't looked at yet: what there is of it is shown, once.
    write(&[
        event("task_started"),
        said("user", "input_text", "and the lints"),
        said("assistant", "output_text", "running those"),
    ]);
    assert_eq!(look(&mut e, true), ["> and the lints", "running those."]);
    assert!(look(&mut e, true).is_empty());
    assert!(!e.codex_follow_owed(CSID));
    // Free: the next instruction opens it here.
    e.codex_seen_elsewhere(CSID, None, None);
    let c = cmd(CommandOp::PromptSend {
        s: CSID.into(),
        text: "and the docs".into(),
        attachments: vec![],
        command: None,
        after_seq: None,
        epoch: None,
    });
    assert!(e.command("phone", &c).ok);
    assert!(e.follow_wanted(CSID, rollout.to_str(), false).is_none());
    assert_eq!(opened(&mut e).conversation, THREAD);
}

#[test]
fn a_session_whose_thread_is_archived_says_so_and_takes_nothing() {
    let lab = lab();
    let mut e = lab.engine(Config::default());
    launch_id(&command(&lab, &mut e, &start(&lab, false), None));
    let run = opened(&mut e).run;
    let mut events = e.subscribe();
    // Codex refuses to open it.
    e.codex_seen_archived(CSID, Some(run), true);
    e.owned_exited(CSID, run, Some(Text::codex_archived()));
    assert!(e.session(CSID).unwrap().launch.unwrap().archived);
    let mut told = Vec::new();
    while let Ok(ev) = events.try_recv() {
        match ev.body {
            EventBody::PromptState { state, detail, .. } => {
                told.push(format!("{state:?} {}", detail.unwrap()["code"]))
            }
            EventBody::Notice { code, .. } => told.push(code),
            _ => {}
        }
    }
    // The instruction comes back with why, and nothing else is said of it.
    assert_eq!(told, ["Discarded \"codex_archived\""]);
    let send = cmd(CommandOp::PromptSend {
        s: CSID.into(),
        text: "and the docs".into(),
        attachments: vec![],
        command: None,
        after_seq: None,
        epoch: None,
    });
    let r = e.command("phone", &send);
    assert_eq!(r.detail.unwrap()["code"], "codex_archived");
    // Out of the archive again, it goes on.
    assert_eq!(e.unarchive_wanted(CSID).unwrap(), THREAD);
    assert!(e.unarchive_wanted("codex:none").is_err());
    e.codex_seen_archived(CSID, None, false);
    assert!(!e.session(CSID).unwrap().launch.unwrap().archived);
    let send = Command {
        command_id: "again".into(),
        ..send
    };
    assert!(e.command("phone", &send).ok);
    assert_eq!(opened(&mut e).conversation, THREAD);
}

#[test]
fn an_archived_thread_says_so() {
    let lab = Lab::new();
    let mut e = lab.engine(Config::default());
    let dir = lab.root.join("codex/archived_sessions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("rollout-2026-12-15T00-00-00-{THREAD}.jsonl")),
        "",
    )
    .unwrap();
    for copy in [false, true] {
        let r = command(&lab, &mut e, &start(&lab, copy), None);
        assert_eq!(r.code.as_deref(), Some("not_found"));
        assert_eq!(r.detail.unwrap()["code"], "codex_archived");
    }
}

#[test]
fn past_conversations_say_which_an_app_has() {
    let lab = lab();
    let mut e = lab.engine(Config::default());
    let history = cmd(CommandOp::LaunchHistory {
        agent: Agent::Codex,
        path: lab.repo.clone(),
        cursor: None,
    });
    let r = command(&lab, &mut e, &history, Some(app(false)));
    let list = r.data.unwrap()["conversations"].clone();
    // An older app shows it as open at the Mac, which can't be picked.
    assert_eq!(list[0]["running"], true);
    assert_eq!(list[0]["at_mac"], true);
    assert_eq!(
        list[0]["mac"],
        json!({"place": "codex_app", "state": "idle", "app": "ChatGPT", "copy": true})
    );
    assert!(list[1].get("running").is_none() && list[1].get("mac").is_none());
}

#[test]
fn a_copy_is_a_new_conversation_and_takes_the_place_of_its_original() {
    let lab = lab();
    let mut e = lab.engine(Config {
        max_launched: 1,
        ..Config::default()
    });
    launch_id(&command(&lab, &mut e, &start(&lab, false), None));
    let run = opened(&mut e).run;
    // While nobody else has the original, the copy would be one session too many.
    let r = command(&lab, &mut e, &start(&lab, true), None);
    assert_eq!(r.code.as_deref(), Some("limit"));
    e.codex_seen_elsewhere(CSID, Some(run), Some(app(false)));
    e.owned_exited(CSID, run, Some(Text::codex_open_in_app()));
    let mac = e.session(CSID).unwrap().launch.unwrap().mac.unwrap();
    assert_eq!((mac.app.as_deref(), mac.copy), (Some("ChatGPT"), true));
    let id = launch_id(&command(&lab, &mut e, &start(&lab, true), Some(app(false))));
    let spawn = opened(&mut e);
    assert_eq!(spawn.copy_of.as_deref(), Some(THREAD));
    assert!(!spawn.resume && spawn.conversation.is_empty());
    assert_eq!(e.launches[&id].rec.session_id, None);
    assert_eq!(e.launches[&id].rec.resume, None);
    // The original's session stays until there is a copy.
    assert!(e.session(CSID).unwrap().rc);
}

#[test]
fn only_a_codex_conversation_is_copied() {
    let lab = lab();
    let mut e = lab.engine(Config::default());
    let mut c = start(&lab, true);
    if let CommandOp::LaunchStart { resume, .. } = &mut c.op {
        *resume = None;
    }
    let r = lab.command(&mut e, &c);
    assert_eq!(r.code.as_deref(), Some("bad_request"));
}
