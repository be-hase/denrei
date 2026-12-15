//! Attachments: uploads, their use in instructions, reads by the agents, the agents' images
//! and retention (docs/spec/05-protocol.md#attachments).
#![allow(clippy::result_large_err)]

use super::*;
use crate::attach::{self, tests::png};

/// An engine with an attachments directory, and the directory.
fn with_dir() -> (Engine, tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = attach::ensure_dir(&tmp.path().join("attachments")).unwrap();
    let mut e = engine();
    e.set_attachments_dir(dir.clone());
    (e, tmp, dir)
}

/// Uploads `data` as `owner`'s (a device id) as the channel does, chunk by chunk.
pub(super) fn upload(e: &mut Engine, owner: &str, data: &[u8]) -> Result<String, CommandResult> {
    let begin = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: data.len() as u64,
        sha256: attach::sha256_hex(data),
    });
    let r = e.device_command("phone", owner, &begin);
    if !r.ok {
        return Err(r);
    }
    let aid = r.data.unwrap()["attachment_id"]
        .as_str()
        .unwrap()
        .to_owned();
    for (i, part) in data.chunks(1000).enumerate() {
        chunk(e, owner, &aid, (i * 1000) as u64, part)?;
    }
    end(e, owner, &aid)?;
    Ok(aid)
}

fn chunk(
    e: &mut Engine,
    owner: &str,
    aid: &str,
    offset: u64,
    part: &[u8],
) -> Result<u64, CommandResult> {
    let c = cmd(CommandOp::AttachChunk {
        attachment_id: aid.into(),
        offset,
        data: data_encoding::BASE64.encode(part),
    });
    let plan = match e.attach_chunk_plan(owner, &c) {
        Ok(p) => p,
        Err(r) if r.ok => return Ok(r.data.unwrap()["received"].as_u64().unwrap()),
        Err(r) => return Err(r),
    };
    let written = attach::write_chunk(&plan.path, plan.offset, &plan.data, plan.fresh);
    let r = e.attach_chunk_done(&c.command_id, &plan, written);
    if r.ok {
        Ok(r.data.unwrap()["received"].as_u64().unwrap())
    } else {
        Err(r)
    }
}

fn end(e: &mut Engine, owner: &str, aid: &str) -> Result<rca_proto::AttachmentRef, CommandResult> {
    let c = cmd(CommandOp::AttachEnd {
        attachment_id: aid.into(),
    });
    let r = match e.attach_end_plan(owner, &c) {
        Ok(plan) => {
            let checked =
                attach::finish_upload(&plan.part, &plan.done, plan.bytes, &plan.sha256, &plan.mime);
            let r = e.attach_end_done(&c.command_id, &plan, checked);
            if r.ok {
                std::fs::remove_file(&plan.part).unwrap();
            }
            r
        }
        Err(r) => r,
    };
    if r.ok {
        Ok(serde_json::from_value(r.data.unwrap()["attachment"].clone()).unwrap())
    } else {
        Err(r)
    }
}

fn send_with(e: &mut Engine, owner: &str, text: &str, ids: &[String]) -> CommandResult {
    e.device_command(
        "phone",
        owner,
        &cmd(CommandOp::PromptSend {
            s: SID.into(),
            text: text.into(),
            attachments: ids.to_vec(),
            epoch: None,
            after_seq: None,
        }),
    )
}

fn read_hook(e: &mut Engine, session: &str, path: &str) -> Option<Value> {
    done(hook(
        e,
        "PreToolUse",
        json!({"session_id": session, "tool_name": "Read", "tool_input": {"file_path": path}, "tool_use_id": "r1"}),
    ))
}

fn decision(out: &Option<Value>) -> Option<&str> {
    out.as_ref()?
        .pointer("/hookSpecificOutput/permissionDecision")?
        .as_str()
}

#[test]
fn an_upload_is_resumed_checked_and_sent() {
    let (mut e, _tmp, dir) = with_dir();
    let mut w = on_and_wait(&mut e);
    let data = png(64, 48, false);
    let begin = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: data.len() as u64,
        sha256: attach::sha256_hex(&data),
    });
    let r = e.device_command("phone", "dev1", &begin);
    let aid = r.data.unwrap()["attachment_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(attach::is_id(&aid));
    assert_eq!(chunk(&mut e, "dev1", &aid, 0, &data[..100]).unwrap(), 100);
    // Ahead of what the daemon has: refused, with where to go on.
    let r = chunk(&mut e, "dev1", &aid, 200, &data[200..300]).unwrap_err();
    assert_eq!(r.code.as_deref(), Some("bad_offset"));
    assert_eq!(r.data.unwrap()["received"], 100);
    // Another device can't touch it; ending early is refused.
    assert_eq!(
        chunk(&mut e, "dev2", &aid, 100, &data[100..])
            .unwrap_err()
            .code
            .as_deref(),
        Some("not_found")
    );
    assert_eq!(
        end(&mut e, "dev1", &aid).unwrap_err().code.as_deref(),
        Some("incomplete")
    );
    // After a reconnect: begun again, the same upload, from where it was.
    let again = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: data.len() as u64,
        sha256: attach::sha256_hex(&data),
    });
    let r = e.device_command("phone", "dev1", &again);
    assert_eq!(r.data.as_ref().unwrap()["attachment_id"], aid.as_str());
    assert_eq!(r.data.unwrap()["received"], 100);
    // Overlapping what it has: only the rest is written.
    assert_eq!(
        chunk(&mut e, "dev1", &aid, 50, &data[50..]).unwrap(),
        data.len() as u64
    );
    let obj = end(&mut e, "dev1", &aid).unwrap();
    assert_eq!(
        (obj.width, obj.height, obj.mime.as_str()),
        (64, 48, "image/png")
    );
    assert!(obj.thumb.is_some());
    let file = dir.join(format!("{aid}.png"));
    assert_eq!(std::fs::read(&file).unwrap(), data);
    assert!(!dir.join(format!("{aid}.part")).exists());
    // Ended again: the same object.
    assert_eq!(end(&mut e, "dev1", &aid).unwrap(), obj);

    // Sent with an instruction: the block lists its file, and the message shows it.
    let mut events = e.subscribe();
    assert!(send_with(&mut e, "dev1", "what is this?", std::slice::from_ref(&aid)).ok);
    // Other devices get it only once an event names it.
    let get = || {
        cmd(CommandOp::AttachGet {
            attachment_id: aid.clone(),
            offset: 0,
        })
    };
    assert!(e.attach_get_plan("dev1", &get()).is_ok());
    assert_eq!(
        e.attach_get_plan("dev9", &get())
            .unwrap_err()
            .code
            .as_deref(),
        Some("not_found")
    );
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    assert!(
        d.text.ends_with(&format!(
            "\n\n[rca] Attached images (view them before answering):\n- {}",
            file.display()
        )),
        "{}",
        d.text
    );
    e.confirm_delivery(&d).unwrap();
    let shown = drain(&mut events).into_iter().find_map(|b| match b {
        EventBody::MessageUser { attachments, .. } => Some(attachments),
        _ => None,
    });
    assert_eq!(shown.unwrap(), [obj]);
    assert!(e.attach_get_plan("dev9", &get()).is_ok());
    // Ended: chunks are still checked.
    assert_eq!(
        chunk(&mut e, "dev1", &aid, data.len() as u64 + 5, b"x")
            .unwrap_err()
            .code
            .as_deref(),
        Some("bad_offset")
    );
    let _ = &mut w;
}

#[test]
fn images_are_not_masked() {
    // A pattern that matches inside any base64.
    let config = Config {
        redact_extra_patterns: vec!["[A-Za-z0-9+/]{6}".into()],
        ..Config::default()
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = attach::ensure_dir(&tmp.path().join("attachments")).unwrap();
    let mut e = Engine::new(config, Store::open_in_memory().unwrap()).unwrap();
    e.set_attachments_dir(dir);
    let w = on_and_wait(&mut e);
    let aid = upload(&mut e, "dev1", &png(64, 48, false)).unwrap();
    let obj = end(&mut e, "dev1", &aid).unwrap();
    assert!(obj.thumb.is_some());
    let mut events = e.subscribe();
    assert!(send_with(&mut e, "dev1", "secretword", std::slice::from_ref(&aid)).ok);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    e.confirm_delivery(&d).unwrap();
    let (text, shown) = drain(&mut events)
        .into_iter()
        .find_map(|b| match b {
            EventBody::MessageUser {
                text, attachments, ..
            } => Some((text, attachments)),
            _ => None,
        })
        .unwrap();
    assert!(!text.contains("secretword"), "{text}");
    assert_eq!(shown, [obj]);
}

#[test]
fn a_long_message_keeps_its_images() {
    // Masking makes the text longer than a message holds.
    let config = Config {
        // (Matching inside what it is masked with too.)
        redact_extra_patterns: vec!["x|[A-Z]".into()],
        ..Config::default()
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = attach::ensure_dir(&tmp.path().join("attachments")).unwrap();
    let mut e = Engine::new(config, Store::open_in_memory().unwrap()).unwrap();
    e.set_attachments_dir(dir);
    let w = on_and_wait(&mut e);
    let aid = upload(&mut e, "dev1", &png(64, 48, false)).unwrap();
    let mut events = e.subscribe();
    let text = "x".repeat(100_000);
    assert!(send_with(&mut e, "dev1", &text, std::slice::from_ref(&aid)).ok);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    // The agent gets all of it.
    assert!(d.text.contains(&text));
    e.confirm_delivery(&d).unwrap();
    let ev = drain(&mut events)
        .into_iter()
        .find(|b| matches!(b, EventBody::MessageUser { .. }))
        .unwrap();
    assert!(serde_json::to_string(&ev).unwrap().len() < 200 * 1024);
    let EventBody::MessageUser { attachments, .. } = ev else {
        unreachable!()
    };
    assert_eq!(attachments.len(), 1);
    assert_eq!(
        (attachments[0].id.as_str(), &attachments[0].thumb),
        (aid.as_str(), &None)
    );
}

#[test]
fn only_a_device_s_own_unused_uploads_are_sent() {
    let (mut e, _tmp, _dir) = with_dir();
    on_and_wait(&mut e);
    let a = upload(&mut e, "dev1", &png(8, 8, false)).unwrap();
    let r = send_with(&mut e, "dev2", "x", std::slice::from_ref(&a));
    assert_eq!(r.code.as_deref(), Some("bad_attachment"));
    let r = send_with(&mut e, "dev1", "x", &[a.clone(), a.clone()]);
    assert_eq!(r.code.as_deref(), Some("bad_request"));
    let seven: Vec<String> = (0..7).map(|_| a.clone()).collect();
    assert_eq!(
        send_with(&mut e, "dev1", "x", &seven).code.as_deref(),
        Some("bad_request")
    );
    // Images alone are an instruction.
    assert!(send_with(&mut e, "dev1", "", std::slice::from_ref(&a)).ok);
    // Used by this session: again here, but never elsewhere.
    assert!(send_with(&mut e, "dev1", "again", std::slice::from_ref(&a)).ok);
    let launch = cmd(CommandOp::LaunchStart {
        agent: Agent::Claude,
        path: "/tmp".into(),
        worktree: false,
        prompt: None,
        attachments: vec![a],
    });
    e.set_launch_reads(None);
    let r = e.device_command("phone", "dev1", &launch);
    assert_ne!(r.code.as_deref(), None);
}

#[test]
fn uploads_per_device_are_limited() {
    let (mut e, _tmp, _dir) = with_dir();
    let begin = |n: u64| {
        cmd(CommandOp::AttachBegin {
            mime: "image/jpeg".into(),
            bytes: 1000 + n,
            sha256: attach::sha256_hex(&n.to_be_bytes()),
        })
    };
    for n in 0..12 {
        assert!(e.device_command("phone", "dev1", &begin(n)).ok);
    }
    assert_eq!(
        e.device_command("phone", "dev1", &begin(12))
            .code
            .as_deref(),
        Some("limit")
    );
    assert!(e.device_command("phone", "dev2", &begin(12)).ok);
    let big = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: attach::MAX_UPLOAD + 1,
        sha256: attach::sha256_hex(b"b"),
    });
    assert_eq!(
        e.device_command("phone", "dev2", &big).code.as_deref(),
        Some("too_large")
    );
    let heic = cmd(CommandOp::AttachBegin {
        mime: "image/heic".into(),
        bytes: 10,
        sha256: attach::sha256_hex(b"b"),
    });
    assert_eq!(
        e.device_command("phone", "dev2", &heic).code.as_deref(),
        Some("bad_request")
    );
}

#[test]
fn a_bad_upload_is_dropped() {
    let (mut e, _tmp, dir) = with_dir();
    let data = png(8, 8, false);
    let begin = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: data.len() as u64,
        sha256: attach::sha256_hex(b"something else"),
    });
    let aid = e.device_command("phone", "dev1", &begin).data.unwrap()["attachment_id"]
        .as_str()
        .unwrap()
        .to_owned();
    chunk(&mut e, "dev1", &aid, 0, &data).unwrap();
    assert_eq!(
        end(&mut e, "dev1", &aid).unwrap_err().code.as_deref(),
        Some("checksum")
    );
    assert_eq!(
        end(&mut e, "dev1", &aid).unwrap_err().code.as_deref(),
        Some("not_found")
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn reads_of_attachments_are_their_session_s_alone() {
    let (mut e, _tmp, dir) = with_dir();
    on_and_wait(&mut e);
    let aid = upload(&mut e, "dev1", &png(8, 8, false)).unwrap();
    let file = dir.join(format!("{aid}.png"));
    // Not used yet: no session's.
    assert_eq!(
        decision(&read_hook(&mut e, "s1", file.to_str().unwrap())),
        Some("deny")
    );
    assert!(send_with(&mut e, "dev1", "look", std::slice::from_ref(&aid)).ok);
    assert_eq!(
        decision(&read_hook(&mut e, "s1", file.to_str().unwrap())),
        Some("allow")
    );
    // Through a link, by its resolved path: the same file, and the tool reads that.
    let link = _tmp.path().join("link.png");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let out = read_hook(&mut e, "s1", link.to_str().unwrap());
    assert_eq!(decision(&out), Some("allow"));
    assert_eq!(
        out.unwrap()["hookSpecificOutput"]["updatedInput"],
        json!({"file_path": file.to_str().unwrap()})
    );
    // Another session, rc on or not, and other files there: denied.
    assert_eq!(
        decision(&read_hook(&mut e, "other", file.to_str().unwrap())),
        Some("deny")
    );
    std::fs::write(dir.join("x.png"), b"x").unwrap();
    assert_eq!(
        decision(&read_hook(
            &mut e,
            "s1",
            dir.join("x.png").to_str().unwrap()
        )),
        Some("deny")
    );
    // Files elsewhere: not rca's to decide.
    assert_eq!(read_hook(&mut e, "s1", "/etc/hosts"), None);
    // A path as the hook gave it, resolved off the lock.
    e.set_hook_read(Some(ReadPath {
        given: "/elsewhere/a.png".into(),
        resolved: Some(file.clone()),
    }));
    assert_eq!(
        decision(&read_hook(&mut e, "s1", "/elsewhere/a.png")),
        Some("allow")
    );
}

#[test]
fn the_agent_s_images_are_stored_and_shown() {
    let (mut e, _tmp, dir) = with_dir();
    on_and_wait(&mut e);
    assert!(send(&mut e, "go").ok);
    let shot = _tmp.path().join("shot.png");
    std::fs::write(&shot, png(1500, 300, true)).unwrap();
    let input = json!({"session_id": "s1", "cwd": "/tmp", "tool_name": "Read",
        "tool_input": {"file_path": shot.to_str().unwrap()}, "tool_use_id": "r1",
        "tool_response": {"type": "image"}});
    let Some(ImageSource::File { path, .. }) = e.image_wanted(Agent::Claude, "PostToolUse", &input)
    else {
        panic!("expected a file")
    };
    // As the control socket makes it.
    let made = |path: &str| {
        let img = attach::agent_image_from_file(std::path::Path::new(path)).unwrap();
        let id = attach::new_id();
        attach::write_new(&dir.join(format!("{id}.jpg")), &img.jpeg).unwrap();
        ImageRead {
            resolved: attach::resolve(path, None),
            made: Some((id, img)),
        }
    };
    let mut events = e.subscribe();
    e.set_hook_image(Some(made(&path)));
    done(hook(&mut e, "PostToolUse", input.clone()));
    let image = |evs: Vec<EventBody>| {
        evs.into_iter().find_map(|b| match b {
            EventBody::ToolFinished { image, .. } => image,
            _ => None,
        })
    };
    let first = image(drain(&mut events)).unwrap();
    assert_eq!(
        (first.width, first.height, first.mime.as_str()),
        (1024, 205, "image/jpeg")
    );
    assert!(e.take_unused_image().is_none());
    // Any device can get it.
    let get = cmd(CommandOp::AttachGet {
        attachment_id: first.id.clone(),
        offset: 0,
    });
    let plan = e.attach_get_plan("dev9", &get).unwrap();
    assert_eq!(plan.path, dir.join(format!("{}.jpg", first.id)));
    // The same content again: the same image, and the new copy isn't kept.
    e.set_hook_image(Some(made(&path)));
    done(hook(&mut e, "PostToolUse", input));
    assert_eq!(image(drain(&mut events)).unwrap(), first);
    assert!(e.take_unused_image().is_some());
    // Uploads of others aren't to be had.
    let aid = upload(&mut e, "dev1", &png(8, 8, false)).unwrap();
    let get = cmd(CommandOp::AttachGet {
        attachment_id: aid,
        offset: 0,
    });
    assert_eq!(
        e.attach_get_plan("dev9", &get).unwrap_err().code.as_deref(),
        Some("not_found")
    );
    assert!(e.attach_get_plan("dev1", &get).is_ok());
}

#[test]
fn attachments_go_with_their_time() {
    let (mut e, _tmp, _dir) = with_dir();
    on_and_wait(&mut e);
    let unused = upload(&mut e, "dev1", &png(8, 8, false)).unwrap();
    let used = upload(&mut e, "dev1", &png(9, 9, false)).unwrap();
    assert!(send_with(&mut e, "dev1", "x", std::slice::from_ref(&used)).ok);
    // An hour on: the unused upload goes, the session's stays.
    let later = now_ms() + attach::UNUSED_MS + 1000;
    let files = e.purge_attachments(later);
    assert_eq!(files, [format!("{unused}.png"), format!("{unused}.part")]);
    assert!(e.attachments.contains_key(&used));
    // 30 days at the latest.
    let files = e.purge_attachments(now_ms() + attach::KEEP_MS + 1000);
    assert!(files.contains(&format!("{used}.png")));
    assert!(e.attachments.is_empty());
}

#[test]
fn attachments_are_kept_across_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("rca.db");
    let dir = attach::ensure_dir(&tmp.path().join("attachments")).unwrap();
    let aid = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_attachments_dir(dir.clone());
        upload(&mut e, "dev1", &png(8, 8, false)).unwrap()
    };
    let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(e.attachment_files().contains(&format!("{aid}.png")));
}
