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
    upload_as(e, owner, data, "image/png")
}

fn upload_as(
    e: &mut Engine,
    owner: &str,
    data: &[u8],
    mime: &str,
) -> Result<String, CommandResult> {
    let begin = cmd(CommandOp::AttachBegin {
        mime: mime.into(),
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

fn end(
    e: &mut Engine,
    owner: &str,
    aid: &str,
) -> Result<denrei_proto::AttachmentRef, CommandResult> {
    let c = cmd(CommandOp::AttachEnd {
        attachment_id: aid.into(),
    });
    let r = match e.attach_end_plan(owner, &c) {
        Ok(plan) => {
            let checked = match &plan.video_tool {
                Some(tool) => attach::finish_video(
                    tool,
                    &plan.part,
                    &plan.done,
                    &plan.tmp,
                    plan.bytes,
                    &plan.sha256,
                    &|| true,
                ),
                None => attach::finish_upload(
                    &plan.part,
                    &plan.done,
                    &plan.tmp,
                    plan.bytes,
                    &plan.sha256,
                    &plan.mime,
                    &|| true,
                ),
            };
            let r = e.attach_end_done(&c.command_id, &plan, checked);
            if r.ok || matches!(r.code.as_deref(), Some("checksum" | "bad_image")) {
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
            command: None,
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
    let mut w = launched(&mut e);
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
            "\n\n[denrei] Attached images (view them before answering):\n- {}",
            file.display()
        )),
        "{}",
        d.text
    );
    assert!(e.confirm_delivery(&d));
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
    let w = launched(&mut e);
    let aid = upload(&mut e, "dev1", &png(64, 48, false)).unwrap();
    let obj = end(&mut e, "dev1", &aid).unwrap();
    assert!(obj.thumb.is_some());
    let mut events = e.subscribe();
    assert!(send_with(&mut e, "dev1", "secretword", std::slice::from_ref(&aid)).ok);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    assert!(e.confirm_delivery(&d));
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
    let w = launched(&mut e);
    let aid = upload(&mut e, "dev1", &png(64, 48, false)).unwrap();
    let mut events = e.subscribe();
    let text = "x".repeat(100_000);
    assert!(send_with(&mut e, "dev1", &text, std::slice::from_ref(&aid)).ok);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    // The agent gets all of it.
    assert!(d.text.contains(&text));
    assert!(e.confirm_delivery(&d));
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
    launched(&mut e);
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
        model: None,
        effort: None,
        mode: None,
        resume: None,
        take_over: None,
        copy: false,
        read: false,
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
    launched(&mut e);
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
    // Files elsewhere: not denrei's to decide.
    assert_eq!(read_hook(&mut e, "s1", "/etc/hosts"), None);
    // A path as checked off the lock.
    let (d, dir_id) = e.read_check_dir().unwrap();
    let mut check = attach::ReadCheck::new(file.to_str().unwrap(), None, &d, dir_id);
    check.stored = attach::lstat(&file);
    check.given = "/elsewhere/a.png".into();
    e.set_hook_read(Some(check));
    let out = read_hook(&mut e, "s1", "/elsewhere/a.png");
    assert_eq!(
        out.unwrap()["hookSpecificOutput"]["updatedInput"],
        json!({"file_path": file.to_str().unwrap()})
    );
}

#[test]
fn reads_are_told_apart_by_file_not_by_path() {
    let (mut e, tmp, dir) = with_dir();
    launched(&mut e);
    let aid = upload(&mut e, "dev1", &png(8, 8, false)).unwrap();
    assert!(send_with(&mut e, "dev1", "look", std::slice::from_ref(&aid)).ok);
    let file = dir.join(format!("{aid}.png"));
    let allowed = |e: &mut Engine, path: &str| {
        decision(&read_hook(e, "s1", path)).map(|d| if d == "allow" { "allow" } else { "deny" })
    };
    // Spelled another way: `..`, other case where the volume ignores it, the data volume's
    // prefix, the file's id.
    let dotted = format!(
        "{}/../{}/{aid}.png",
        dir.display(),
        dir.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(allowed(&mut e, &dotted), Some("allow"));
    let upper = file.to_str().unwrap().to_uppercase();
    if attach::stat(std::path::Path::new(&upper)).is_some() {
        assert_eq!(allowed(&mut e, &upper), Some("allow"));
        // Another session's, however spelled: denied.
        assert_eq!(decision(&read_hook(&mut e, "other", &upper)), Some("deny"));
    }
    let data_volume = format!("/System/Volumes/Data{}", file.display());
    if attach::stat(std::path::Path::new(&data_volume)).is_some() {
        assert_eq!(allowed(&mut e, &data_volume), Some("allow"));
    }
    let id = attach::stat(&file).unwrap().id;
    let by_id = format!("/.vol/{}/{}", id.dev, id.ino);
    if attach::stat(std::path::Path::new(&by_id)).is_some() {
        assert_eq!(allowed(&mut e, &by_id), Some("allow"));
        assert_eq!(decision(&read_hook(&mut e, "other", &by_id)), Some("deny"));
    }
    // A file id that leads nowhere, and a file in the directory that isn't there: denied.
    assert_eq!(allowed(&mut e, "/.vol/1/2"), Some("deny"));
    assert_eq!(
        allowed(&mut e, dir.join("nothing.png").to_str().unwrap()),
        Some("deny")
    );
    assert_eq!(
        allowed(
            &mut e,
            &format!("{}/NOTHING.png", dir.display()).to_uppercase()
        ),
        Some("deny")
    );
    // The directory itself, through a link to it.
    let dir_link = tmp.path().join("dir-link");
    std::os::unix::fs::symlink(&dir, &dir_link).unwrap();
    assert_eq!(
        allowed(&mut e, dir_link.join("x.png").to_str().unwrap()),
        Some("deny")
    );
    // A link elsewhere to a file there that is no attachment, or to an upload under way;
    // and a path that names the directory through `..` but leads nowhere.
    std::fs::write(dir.join("stray.png"), b"x").unwrap();
    let to_stray = tmp.path().join("to-stray.png");
    std::os::unix::fs::symlink(dir.join("stray.png"), &to_stray).unwrap();
    assert_eq!(allowed(&mut e, to_stray.to_str().unwrap()), Some("deny"));
    let data = png(8, 9, false);
    let begin = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: data.len() as u64,
        sha256: attach::sha256_hex(&data),
    });
    let partial = e.device_command("phone", "dev1", &begin).data.unwrap()["attachment_id"]
        .as_str()
        .unwrap()
        .to_owned();
    chunk(&mut e, "dev1", &partial, 0, &data[..10]).unwrap();
    let part_link = tmp.path().join("part-link.png");
    std::fs::hard_link(dir.join(format!("{partial}.part")), &part_link).unwrap();
    assert_eq!(allowed(&mut e, part_link.to_str().unwrap()), Some("deny"));
    let around = format!(
        "{}/nowhere/../{}/x.png",
        dir.parent().unwrap().display(),
        dir.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(allowed(&mut e, &around), Some("deny"));
    // A second name for the file: not as stored any more, so denied.
    let hard = tmp.path().join("hard.png");
    std::fs::hard_link(&file, &hard).unwrap();
    assert_eq!(allowed(&mut e, file.to_str().unwrap()), Some("deny"));
    assert_eq!(allowed(&mut e, hard.to_str().unwrap()), Some("deny"));
    std::fs::remove_file(&hard).unwrap();
    assert_eq!(allowed(&mut e, file.to_str().unwrap()), Some("allow"));
    // Another file put in its place: not the attachment.
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, png(8, 8, false)).unwrap();
    assert_eq!(allowed(&mut e, file.to_str().unwrap()), Some("deny"));
}

#[test]
fn an_instruction_whose_images_are_gone_is_rejected() {
    let (mut e, _tmp, _dir) = with_dir();
    let w = launched(&mut e);
    let gone = upload(&mut e, "dev1", &png(8, 8, false)).unwrap();
    assert!(send_with(&mut e, "dev1", "first", std::slice::from_ref(&gone)).ok);
    assert!(send(&mut e, "second").ok);
    e.attachments.remove(&gone);
    let mut events = e.subscribe();
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    assert!(d.text.ends_with("second"), "{}", d.text);
    let rejected = drain(&mut events).into_iter().find_map(|b| match b {
        EventBody::PromptState {
            state: PromptState::Rejected,
            reason,
            detail,
            ..
        } => Some((reason, detail)),
        _ => None,
    });
    assert_eq!(
        rejected,
        Some((
            Some("an image of it is no longer kept".into()),
            Some(json!({"code": "attachment_gone"}))
        ))
    );
}

#[test]
fn retained_bytes_are_limited() {
    let (mut e, _tmp, _dir) = with_dir();
    launched(&mut e);
    let a = upload(&mut e, "dev1", &png(8, 8, false)).unwrap();
    // A session that holds nearly all it may.
    let mut big = e.attachments[&a].rec.clone();
    big.id = "bigbigbigbigbigb".into();
    big.session_id = Some(SID.into());
    big.bytes = attach::SESSION_BYTES - 10;
    e.attachments
        .insert(crate::engine::attachments::Attachment {
            rec: big,
            busy: None,
            file_id: None,
        });
    let r = send_with(&mut e, "dev1", "x", std::slice::from_ref(&a));
    assert_eq!(r.code.as_deref(), Some("limit"));
    // And a host that holds all it may.
    let mut all = e.attachments[&a].rec.clone();
    all.id = "allallallallalla".into();
    all.device_id = Some("devX".into());
    all.bytes = attach::HOST_BYTES;
    e.attachments
        .insert(crate::engine::attachments::Attachment {
            rec: all,
            busy: None,
            file_id: None,
        });
    let begin = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: 10,
        sha256: attach::sha256_hex(b"n"),
    });
    assert_eq!(
        e.device_command("phone", "dev2", &begin).code.as_deref(),
        Some("limit")
    );
}

#[test]
fn a_check_that_never_reports_is_given_up() {
    let (mut e, _tmp, dir) = with_dir();
    let data = png(8, 8, false);
    let begin = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: data.len() as u64,
        sha256: attach::sha256_hex(&data),
    });
    let aid = e.device_command("phone", "dev1", &begin).data.unwrap()["attachment_id"]
        .as_str()
        .unwrap()
        .to_owned();
    chunk(&mut e, "dev1", &aid, 0, &data).unwrap();
    let end_cmd = || {
        cmd(CommandOp::AttachEnd {
            attachment_id: aid.clone(),
        })
    };
    let first = e.attach_end_plan("dev1", &end_cmd()).unwrap();
    // Busy meanwhile; the upload is still in use.
    let touched = e.attachments[&aid].rec.touched_at;
    std::thread::sleep(std::time::Duration::from_millis(5));
    let r = e.attach_end_plan("dev1", &end_cmd()).unwrap_err();
    assert_eq!(r.code.as_deref(), Some("busy"));
    assert!(e.attachments[&aid].rec.touched_at > touched);
    // Given up: it can be ended again, and the first, reporting late, changes nothing.
    e.purge_attachments(now_ms() + attach::STUCK_MS + 1000);
    let second = e.attach_end_plan("dev1", &end_cmd()).unwrap();
    assert_ne!(first.tmp, second.tmp);
    assert!(!e.attach_op_current(&aid, first.token) && e.attach_op_current(&aid, second.token));
    let r = e.attach_end_done("late", &first, Err(attach::EndError::Checksum));
    assert_eq!(r.code.as_deref(), Some("busy"));
    assert!(e.attachments.contains_key(&aid));
    let checked = attach::finish_upload(
        &second.part,
        &second.done,
        &second.tmp,
        second.bytes,
        &second.sha256,
        &second.mime,
        &|| true,
    );
    assert!(e.attach_end_done("ok", &second, checked).ok);
    assert!(dir.join(format!("{aid}.png")).exists());
}

/// Work on an upload that a revocation finds running changes nothing, and nothing more is
/// started for the device.
#[test]
fn a_revoked_device_s_upload_is_not_finished() {
    let (mut e, _tmp, _dir) = with_dir();
    let d = crate::relay::tests::Device::new("phone");
    e.add_device(d.rec.clone()).unwrap();
    let data = png(8, 8, false);
    let begin = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: data.len() as u64,
        sha256: attach::sha256_hex(&data),
    });
    let r = e.device_command("phone", &d.rec.id, &begin);
    let aid = r.data.unwrap()["attachment_id"]
        .as_str()
        .unwrap()
        .to_owned();
    chunk(&mut e, &d.rec.id, &aid, 0, &data).unwrap();
    let c = cmd(CommandOp::AttachEnd {
        attachment_id: aid.clone(),
    });
    let plan = e.attach_end_plan(&d.rec.id, &c).ok().unwrap();
    assert!(e.attach_op_current(&aid, plan.token));
    e.revoke_device("phone").unwrap();
    // Asked right before the file is moved into place, and once it is checked.
    assert!(!e.attach_op_current(&aid, plan.token));
    let checked = attach::finish_upload(
        &plan.part,
        &plan.done,
        &plan.tmp,
        plan.bytes,
        &plan.sha256,
        &plan.mime,
        &|| true,
    );
    assert!(!e.attach_end_done(&c.command_id, &plan, checked).ok);
    assert_eq!(e.attachments.get(&aid).unwrap().rec.state, "uploading");
    let r = e.attach_end_plan(&d.rec.id, &c).err().unwrap();
    assert_eq!(r.code.as_deref(), Some("not_found"));
}

#[test]
fn an_unused_upload_can_be_discarded() {
    let (mut e, _tmp, dir) = with_dir();
    launched(&mut e);
    let discard = |e: &mut Engine, owner: &str, aid: &str| {
        let c = cmd(CommandOp::AttachDiscard {
            attachment_id: aid.into(),
        });
        match e.attach_discard_plan(owner, &c) {
            Ok((r, files, dir)) => {
                attach::remove_files(&dir, &files);
                r
            }
            Err(r) => r,
        }
    };
    let a = upload(&mut e, "dev1", &png(8, 8, false)).unwrap();
    let file = dir.join(format!("{a}.png"));
    assert!(file.exists());
    // Another device's: as if unknown, and kept.
    assert!(discard(&mut e, "dev2", &a).ok);
    assert!(file.exists());
    assert!(discard(&mut e, "dev1", &a).ok);
    assert!(!file.exists() && !e.attachments.contains_key(&a));
    // Again, or unknown: done already.
    assert!(discard(&mut e, "dev1", &a).ok);
    // Used: kept.
    let used = upload(&mut e, "dev1", &png(9, 9, false)).unwrap();
    assert!(send_with(&mut e, "dev1", "x", std::slice::from_ref(&used)).ok);
    assert_eq!(
        discard(&mut e, "dev1", &used).code.as_deref(),
        Some("bad_attachment")
    );
    // An upload under way: its partial file goes too.
    let data = png(10, 10, false);
    let begin = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: data.len() as u64,
        sha256: attach::sha256_hex(&data),
    });
    let partial = e.device_command("phone", "dev1", &begin).data.unwrap()["attachment_id"]
        .as_str()
        .unwrap()
        .to_owned();
    chunk(&mut e, "dev1", &partial, 0, &data[..10]).unwrap();
    assert!(discard(&mut e, "dev1", &partial).ok);
    assert!(!dir.join(format!("{partial}.part")).exists());
    // As a command anywhere but a channel: refused.
    let c = cmd(CommandOp::AttachDiscard {
        attachment_id: used,
    });
    assert_eq!(
        e.device_command("phone", "dev1", &c).code.as_deref(),
        Some("not_allowed")
    );
}

#[test]
fn a_command_id_is_its_sender_s_alone() {
    let (mut e, _tmp, _dir) = with_dir();
    let begin = cmd(CommandOp::AttachBegin {
        mime: "image/png".into(),
        bytes: 10,
        sha256: attach::sha256_hex(b"n"),
    });
    let first = e.device_command("phone", "dev1", &begin);
    assert!(first.ok);
    // The same device again: the same result.
    assert_eq!(e.device_command("phone", "dev1", &begin), first);
    // Another device, or a local client, with the same id: refused, and nothing of the first.
    for r in [
        e.device_command("tablet", "dev2", &begin),
        e.command("dev", &begin),
    ] {
        assert_eq!(r.code.as_deref(), Some("bad_request"));
        assert!(r.data.is_none());
    }
}

#[test]
fn the_agent_s_images_are_stored_and_shown() {
    let (mut e, _tmp, dir) = with_dir();
    launched(&mut e);
    assert!(send(&mut e, "go").ok);
    let shot = _tmp.path().join("shot.png");
    std::fs::write(&shot, png(1500, 300, true)).unwrap();
    let input = json!({"session_id": "s1", "cwd": "/tmp", "tool_name": "Read",
        "tool_input": {"file_path": shot.to_str().unwrap()}, "tool_use_id": "r1",
        "tool_response": {"type": "image"}});
    // Read from the file only as it was checked before the tool read it.
    let Some(ImageSource::File { expect: None, .. }) =
        e.image_wanted(Agent::Claude, "PostToolUse", &input)
    else {
        panic!("expected a file, not checked before")
    };
    read_hook(&mut e, "s1", shot.to_str().unwrap());
    let Some(ImageSource::File {
        path,
        expect: Some(seen),
        ..
    }) = e.image_wanted(Agent::Claude, "PostToolUse", &input)
    else {
        panic!("expected a file checked before")
    };
    assert_eq!(Some(seen), attach::stat(&shot));
    // Changed since: not read.
    std::fs::write(&shot, png(1500, 301, true)).unwrap();
    assert!(attach::agent_image_from_file(&shot, &seen).is_none());
    read_hook(&mut e, "s1", shot.to_str().unwrap());
    let Some(ImageSource::File {
        expect: Some(seen), ..
    }) = e.image_wanted(Agent::Claude, "PostToolUse", &input)
    else {
        panic!("expected a file checked before")
    };
    // As the control socket makes it.
    let made = |path: &str| {
        let img = attach::agent_image_from_file(std::path::Path::new(path), &seen).unwrap();
        let id = attach::new_id();
        let stat = attach::write_new(&dir.join(format!("{id}.jpg")), &img.jpeg).unwrap();
        ImageRead {
            file: attach::stat(std::path::Path::new(path)).map(|s| s.id),
            made: Some((id, img, stat.id)),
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
    // Its own copy, read by the session again: that one; and by another session, never.
    let copy = dir.join(format!("{}.jpg", first.id));
    assert_eq!(
        decision(&read_hook(&mut e, "s1", copy.to_str().unwrap())),
        Some("allow")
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
    launched(&mut e);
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
fn records_follow_the_files_after_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("denrei.db");
    let dir = attach::ensure_dir(&tmp.path().join("attachments")).unwrap();
    let data = png(64, 48, false);
    let (partial, missing, gone, kept) = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_attachments_dir(dir.clone());
        let mut begin = |data: &[u8]| {
            let r = e.device_command(
                "phone",
                "dev1",
                &cmd(CommandOp::AttachBegin {
                    mime: "image/png".into(),
                    bytes: data.len() as u64,
                    sha256: attach::sha256_hex(data),
                }),
            );
            r.data.unwrap()["attachment_id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let partial = begin(&data);
        let missing = begin(&data[1..]);
        chunk(&mut e, "dev1", &partial, 0, &data[..300]).unwrap();
        chunk(&mut e, "dev1", &missing, 0, &data[1..100]).unwrap();
        let gone = upload(&mut e, "dev1", &png(9, 9, false)).unwrap();
        let kept = upload(&mut e, "dev1", &png(10, 10, false)).unwrap();
        (partial, missing, gone, kept)
    };
    // What was recorded but never reached the disk.
    let part = dir.join(format!("{partial}.part"));
    std::fs::OpenOptions::new()
        .write(true)
        .open(&part)
        .unwrap()
        .set_len(200)
        .unwrap();
    std::fs::remove_file(dir.join(format!("{missing}.part"))).unwrap();
    std::fs::remove_file(dir.join(format!("{gone}.png"))).unwrap();
    let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    e.set_attachments_dir(dir.clone());
    assert_eq!(e.attachments[&partial].rec.received, 200);
    assert!(!e.attachments.contains_key(&missing));
    assert!(!e.attachments.contains_key(&gone));
    assert!(e.attachments[&kept].file_id.is_some());
    // Gone after a restart too.
    let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(!e.attachment_files().contains(&format!("{gone}.png")));
}

#[test]
fn attachments_are_kept_across_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("denrei.db");
    let dir = attach::ensure_dir(&tmp.path().join("attachments")).unwrap();
    let aid = {
        let mut e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
        e.set_attachments_dir(dir.clone());
        upload(&mut e, "dev1", &png(8, 8, false)).unwrap()
    };
    let e = Engine::new(Config::default(), Store::open(&db).unwrap()).unwrap();
    assert!(e.attachment_files().contains(&format!("{aid}.png")));
}

/// A reply's files go with it, and only those can be read.
#[test]
fn a_device_gets_only_files_a_reply_names() {
    let (mut e, dir, _) = with_dir();
    let mut events = e.subscribe();
    let project = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(project.join("out")).unwrap();
    for name in ["out/page.html", "out/other.html"] {
        std::fs::write(project.join(name), "<p>hi").unwrap();
    }
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "go");
    e.sessions.get_mut(SID).unwrap().rec.cwd = project.to_str().unwrap().to_owned();
    hook(
        &mut e,
        "PreToolUse",
        json!({"cwd": project, "tool_name": "Bash", "tool_input": {"command": "make > out/page.html"}, "tool_use_id": "t1"}),
    );
    hook(
        &mut e,
        "Stop",
        json!({"cwd": project, "last_assistant_message": "Made `page.html`."}),
    );
    let mut named = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let EventBody::MessageAssistant { files, .. } = &ev.body {
            named.push((ev.seq, files.clone()));
        }
    }
    let path = project.join("out/page.html").to_str().unwrap().to_owned();
    let [(seq, files)] = named.as_slice() else {
        panic!("{named:?}");
    };
    assert_eq!(files.len(), 1);
    assert_eq!(
        (
            files[0].path.as_str(),
            files[0].mime.as_str(),
            files[0].bytes
        ),
        (path.as_str(), "text/html", 5)
    );
    let get = |s: &str, seq: i64, path: &str| {
        e.file_get_plan(&cmd(CommandOp::FileGet {
            s: s.into(),
            seq,
            path: path.into(),
            asset: None,
            offset: 0,
        }))
        .map_err(|r| r.code.unwrap())
    };
    assert_eq!(get(SID, *seq, &path), Ok(path.clone().into()));
    let other = path.replace("page", "other");
    for (s, seq, path) in [
        (SID, *seq, &other),
        (SID, seq - 1, &path),
        (SID, seq + 1, &path),
        ("claude:s2", *seq, &path),
    ] {
        assert_eq!(
            get(s, seq, path),
            Err("not_found".to_owned()),
            "{s} {seq} {path}"
        );
    }
}

/// A stand-in for `denrei-video`: it answers for a file that starts with `video`, whose name ends
/// as macOS wants it, and refuses any other.
fn video_tool(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let jpeg = |w, h| {
        let made = attach::agent_image_from_bytes(&png(w, h, false)).unwrap();
        data_encoding::BASE64.encode(&made.jpeg)
    };
    let answer = json!({"width": 720, "height": 1280, "seconds": 65.6, "first": jpeg(54, 96),
        "sheets": [{"from": 0.5, "to": 30, "jpeg": jpeg(200, 100)},
            {"from": 40, "to": 65, "jpeg": jpeg(210, 100)}]});
    std::fs::write(dir.join("answer.json"), answer.to_string()).unwrap();
    let tool = dir.join("denrei-video");
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in *.mp4) ;; *) exit 3 ;; esac\n\
         /usr/bin/grep -q '^video' \"$1\" || exit 3\nexec /bin/cat '{}'\n",
        dir.join("answer.json").display()
    );
    std::fs::write(&tool, script).unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    tool
}

fn files_in(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn a_video_comes_with_its_stills() {
    let (mut e, tmp, dir) = with_dir();
    let mut w = launched(&mut e);
    let data = b"video of a bug";
    // Without what looks at videos, none are taken, and the welcome says so.
    let refused = upload_as(&mut e, "dev1", data, attach::VIDEO).unwrap_err();
    assert_eq!(refused.code.as_deref(), Some("bad_request"));
    assert!(!e.takes_videos());
    e.set_video_tool(Some(video_tool(tmp.path())));
    assert!(e.takes_videos());

    let aid = upload_as(&mut e, "dev1", data, attach::VIDEO).unwrap();
    let obj = end(&mut e, "dev1", &aid).unwrap();
    assert_eq!((obj.width, obj.height), (720, 1280));
    assert_eq!((obj.seconds, obj.mime.as_str()), (Some(66), attach::VIDEO));
    assert!(obj.thumb.is_some());
    // The video and two sheets, nothing left over.
    assert_eq!(files_in(&dir), 3);
    // Its sheets are no uploads of the device.
    let sheets = e.attachments.get(&aid).unwrap().rec.sheets.clone();
    assert_eq!(sheets.len(), 2);
    let r = send_with(&mut e, "dev1", "look", &sheets[..1]);
    assert_eq!(r.code.as_deref(), Some("bad_attachment"));

    let image = upload(&mut e, "dev1", &png(20, 20, false)).unwrap();
    let r = send_with(&mut e, "dev1", "fix this", &[aid.clone(), image.clone()]);
    assert!(r.ok, "{r:?}");
    assert_eq!(w.rx.try_recv().unwrap(), WaitSignal::Wake);
    let StopPoll::Deliver(d) = e.stop_poll(&w.sid, w.waiter) else {
        panic!("expected a delivery")
    };
    let at = |name: String| dir.join(name).display().to_string();
    let expected = format!(
        "fix this\n\n[denrei] Attached images (view them before answering):\n- {}\
         \n\n[denrei] Attached video, 1:06 long, 720x1280: {}\n\
         Stills of it in order, each with its time (view them before answering):\n- {}\n- {}",
        at(format!("{image}.png")),
        at(format!("{aid}.mp4")),
        at(format!("{}.jpg", sheets[0])),
        at(format!("{}.jpg", sheets[1])),
    );
    assert!(d.text.ends_with(&expected), "{}", d.text);
    assert!(e.confirm_delivery(&d));
    // The session may read them, and no other.
    let sheet = at(format!("{}.jpg", sheets[1]));
    assert_eq!(decision(&read_hook(&mut e, "s1", &sheet)), Some("allow"));
    assert_eq!(decision(&read_hook(&mut e, "other", &sheet)), Some("deny"));
}

#[test]
fn a_video_that_cannot_be_read_is_dropped() {
    let (mut e, tmp, dir) = with_dir();
    e.set_video_tool(Some(video_tool(tmp.path())));
    let refused = upload_as(&mut e, "dev1", b"words", attach::VIDEO).unwrap_err();
    assert_eq!(refused.code.as_deref(), Some("bad_image"));
    assert!(e.attachments.is_empty());
    assert_eq!(files_in(&dir), 0);

    // One at a time, up to its own size.
    let a = upload_as(&mut e, "dev1", b"video 1", attach::VIDEO).unwrap();
    let b = upload_as(&mut e, "dev1", b"video 2", attach::VIDEO).unwrap();
    let _w = launched(&mut e);
    let r = send_with(&mut e, "dev1", "both", &[a, b]);
    assert_eq!(r.code.as_deref(), Some("bad_request"));
    let large = cmd(CommandOp::AttachBegin {
        mime: attach::VIDEO.into(),
        bytes: attach::MAX_VIDEO + 1,
        sha256: attach::sha256_hex(b""),
    });
    let r = e.device_command("phone", "dev1", &large);
    assert_eq!(r.code.as_deref(), Some("too_large"));
}

#[test]
fn a_video_s_stills_go_with_it() {
    let (mut e, tmp, dir) = with_dir();
    e.set_video_tool(Some(video_tool(tmp.path())));
    let aid = upload_as(&mut e, "dev1", b"video 1", attach::VIDEO).unwrap();
    assert_eq!(e.attachment_files().len(), 3);
    // Not used in time: all of it goes, and not before.
    assert!(e.purge_attachments(now_ms()).is_empty());
    attach::remove_files(
        &dir,
        &e.purge_attachments(now_ms() + attach::UNUSED_MS + 1000),
    );
    assert!(e.attachments.is_empty());
    assert_eq!(files_in(&dir), 0);

    // Discarded: the same.
    let again = upload_as(&mut e, "dev1", b"video 1", attach::VIDEO).unwrap();
    assert_ne!(again, aid);
    let discard = cmd(CommandOp::AttachDiscard {
        attachment_id: again,
    });
    let (r, files, _) = e.attach_discard_plan("dev1", &discard).unwrap();
    assert!(r.ok);
    attach::remove_files(&dir, &files);
    assert!(e.attachments.is_empty());
    assert_eq!(files_in(&dir), 0);
}

#[test]
fn a_video_and_its_stills_are_whole_or_gone() {
    let (mut e, tmp, dir) = with_dir();
    e.set_video_tool(Some(video_tool(tmp.path())));
    // Without the tool, an upload begun with it isn't dropped.
    let begin = cmd(CommandOp::AttachBegin {
        mime: attach::VIDEO.into(),
        bytes: 7,
        sha256: attach::sha256_hex(b"video 1"),
    });
    let r = e.device_command("phone", "dev1", &begin);
    let aid = r.data.unwrap()["attachment_id"]
        .as_str()
        .unwrap()
        .to_owned();
    chunk(&mut e, "dev1", &aid, 0, b"video 1").unwrap();
    e.set_video_tool(None);
    let refused = end(&mut e, "dev1", &aid).unwrap_err();
    assert_eq!(refused.code.as_deref(), Some("bad_request"));
    e.set_video_tool(Some(video_tool(tmp.path())));
    end(&mut e, "dev1", &aid).unwrap();
    assert_eq!(files_in(&dir), 3);

    // Its file gone, its stills aren't kept either.
    std::fs::remove_file(dir.join(format!("{aid}.mp4"))).unwrap();
    e.set_attachments_dir(dir.clone());
    assert!(e.attachments.is_empty());
    assert!(e.attachment_files().is_empty());
}
