//! Attachments (docs/spec/05-protocol.md#attachments): uploads from devices, their use in
//! instructions, the images the agents read, and which session may read which file. The
//! engine keeps the records; file and image work runs off the lock (`crate::attach`, driven
//! by `control.rs`).

use std::collections::HashSet;
use std::path::PathBuf;

use rca_proto::AttachmentRef;

use super::*;
use crate::attach;
use crate::store::AttachmentRec;

pub(super) struct Attachment {
    pub rec: AttachmentRec,
    /// A chunk or the final check is being done off the lock.
    pub busy: bool,
}

/// A chunk to write off the lock (`attach_chunk_plan`).
#[derive(Debug)]
pub struct ChunkPlan {
    pub id: String,
    pub path: PathBuf,
    pub offset: u64,
    pub data: Vec<u8>,
    /// The upload's first bytes: its file starts anew.
    pub fresh: bool,
}

/// An upload to check off the lock (`attach_end_plan`).
#[derive(Debug)]
pub struct EndPlan {
    pub id: String,
    pub part: PathBuf,
    pub done: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    pub mime: String,
}

/// Part of an attachment to read off the lock (`attach_get_plan`).
#[derive(Debug)]
pub struct GetPlan {
    pub path: PathBuf,
    pub result: CommandResult,
    pub offset: u64,
}

/// A `Read` or `view_image` path as the hook gave it, resolved off the lock.
#[derive(Debug, Clone)]
pub struct ReadPath {
    pub given: String,
    pub resolved: Option<PathBuf>,
}

/// Where an image a `PostToolUse` names is to come from.
#[derive(Debug, Clone)]
pub enum ImageSource {
    /// A file the tool read, as named (relative to `cwd`), and the image of its result
    /// to fall back on.
    File {
        path: String,
        cwd: Option<String>,
        inline: Option<String>,
    },
    /// An image in the tool's result, base64, as the hook client hands it over
    /// (`rca_image`).
    Inline(String),
}

/// What was read off the lock for a `PostToolUse` (`set_hook_image`).
#[derive(Debug, Clone, Default)]
pub struct ImageRead {
    /// The file the tool read, resolved.
    pub resolved: Option<PathBuf>,
    /// The copy made of it and already written, under this id.
    pub made: Option<(String, attach::AgentImage)>,
}

/// What `vocab.get` reads off the lock (`vocab_plan`).
#[derive(Debug)]
pub struct VocabPlan {
    /// The session's directory.
    pub dir: Option<String>,
    /// A path to check as a launch candidate of either agent first.
    pub candidate: Option<String>,
    pub diffs: Vec<String>,
    /// Not all of the last diffs fit.
    pub diffs_cut: bool,
    pub locations: crate::launch::Locations,
}

fn storage(id: &str) -> CommandResult {
    CommandResult::err(id, "storage", "the rca daemon can't store attachments")
}

pub(crate) fn ok_data(id: &str, data: Value) -> CommandResult {
    let mut r = CommandResult::ok(id, None);
    r.data = Some(data);
    r
}

fn part_name(id: &str) -> String {
    format!("{id}.part")
}

impl Engine {
    /// Where attachments are kept (resolved), and the records of them.
    pub fn set_attachments_dir(&mut self, dir: PathBuf) {
        self.attachments_dir = Some(dir);
    }

    pub fn attachments_dir(&self) -> Option<PathBuf> {
        self.attachments_dir.clone()
    }

    pub(super) fn recover_attachments(&mut self) -> anyhow::Result<()> {
        for rec in self.store.load_attachments()? {
            self.attachments
                .insert(rec.id.clone(), Attachment { rec, busy: false });
        }
        Ok(())
    }

    /// The files of the attachments the daemon has: everything else in the directory goes.
    pub fn attachment_files(&self) -> HashSet<String> {
        let mut files = HashSet::new();
        for a in self.attachments.values() {
            files.insert(a.rec.file.clone());
            // An upload being ended may have both.
            if a.rec.state != "ready" {
                files.insert(part_name(&a.rec.id));
            }
        }
        files
    }

    /// Who an attachment of a device or local client belongs to.
    pub(super) fn owner_of(device: &str, device_id: Option<&str>) -> String {
        device_id.map_or_else(|| format!("local:{device}"), str::to_owned)
    }

    fn attachment_ref(rec: &AttachmentRec) -> AttachmentRef {
        AttachmentRef {
            id: rec.id.clone(),
            mime: rec.mime.clone(),
            bytes: rec.bytes,
            width: rec.width.unwrap_or(0),
            height: rec.height.unwrap_or(0),
            thumb: rec.thumb.clone(),
        }
    }

    fn put_attachment(&mut self, id: &str) {
        if let Some(a) = self.attachments.get(id) {
            self.ops.push(StoreOp::Attachment(Box::new(a.rec.clone())));
        }
    }

    /// An upload of `owner` not yet used by a session or launch.
    fn unused(a: &Attachment, owner: &str) -> bool {
        a.rec.kind == "upload"
            && a.rec.device_id.as_deref() == Some(owner)
            && a.rec.session_id.is_none()
            && a.rec.launch_id.is_none()
    }

    pub(super) fn attach_begin(
        &mut self,
        owner: &str,
        id: &str,
        mime: &str,
        bytes: u64,
        sha256: &str,
    ) -> CommandResult {
        let Some(ext) = attach::ext_of(mime) else {
            return CommandResult::err(id, "bad_request", "only JPEG and PNG images are taken");
        };
        if bytes == 0 || bytes > attach::MAX_UPLOAD {
            return CommandResult::err(id, "too_large", "an image is at most 10 MiB");
        }
        if !attach::is_sha256(sha256) {
            return CommandResult::err(id, "bad_request", "sha256 is 64 lowercase hex digits");
        }
        if self.attachments_dir.is_none() || !self.storing() {
            return storage(id);
        }
        let now = now_ms();
        // The same upload again (after a reconnect): resumed.
        if let Some(a) = self.attachments.values_mut().find(|a| {
            Self::unused(a, owner)
                && a.rec.mime == mime
                && a.rec.bytes == bytes
                && a.rec.sha256 == sha256
        }) {
            a.rec.touched_at = now;
            let (aid, received) = (a.rec.id.clone(), a.rec.received);
            self.put_attachment(&aid);
            return ok_data(id, json!({"attachment_id": aid, "received": received}));
        }
        let (count, total) = self
            .attachments
            .values()
            .filter(|a| Self::unused(a, owner))
            .fold((0usize, 0u64), |(n, b), a| (n + 1, b + a.rec.bytes));
        if count >= attach::DEVICE_UNUSED || total + bytes > attach::DEVICE_BYTES {
            return CommandResult::err(
                id,
                "limit",
                "too many images are waiting to be sent from this device",
            );
        }
        let mut aid = attach::new_id();
        while self.attachments.contains_key(&aid) {
            aid = attach::new_id();
        }
        let rec = AttachmentRec {
            id: aid.clone(),
            kind: "upload".into(),
            device_id: Some(owner.to_owned()),
            session_id: None,
            launch_id: None,
            file: format!("{aid}.{ext}"),
            mime: mime.to_owned(),
            bytes,
            sha256: sha256.to_owned(),
            received: 0,
            state: "uploading".into(),
            width: None,
            height: None,
            thumb: None,
            source_sha256: None,
            created_at: now,
            touched_at: now,
            shown: false,
        };
        self.attachments
            .insert(aid.clone(), Attachment { rec, busy: false });
        self.put_attachment(&aid);
        ok_data(id, json!({"attachment_id": aid, "received": 0}))
    }

    /// An upload of `owner`, or the result that refuses it.
    #[allow(clippy::result_large_err)]
    fn own_upload(&self, owner: &str, id: &str, aid: &str) -> Result<&Attachment, CommandResult> {
        self.attachments
            .get(aid)
            .filter(|a| a.rec.kind == "upload" && a.rec.device_id.as_deref() == Some(owner))
            .ok_or_else(|| CommandResult::err(id, "not_found", "unknown attachment"))
    }

    /// Checks an `attach.chunk` and takes the upload for writing it; `Err` is the result
    /// (also an ok one, when there is nothing to write).
    #[allow(clippy::result_large_err)]
    pub fn attach_chunk_plan(
        &mut self,
        owner: &str,
        cmd: &Command,
    ) -> Result<ChunkPlan, CommandResult> {
        let id = cmd.command_id.as_str();
        let CommandOp::AttachChunk {
            attachment_id,
            offset,
            data,
        } = &cmd.op
        else {
            return Err(CommandResult::err(id, "bad_request", "not attach.chunk"));
        };
        let Ok(data) = data_encoding::BASE64.decode(data.as_bytes()) else {
            return Err(CommandResult::err(id, "bad_request", "data isn't base64"));
        };
        if data.is_empty() || data.len() > attach::MAX_CHUNK {
            return Err(CommandResult::err(
                id,
                "bad_request",
                "a chunk holds 1 to 131072 bytes",
            ));
        }
        if !self.storing() {
            return Err(storage(id));
        }
        let a = self.own_upload(owner, id, attachment_id)?;
        let (bytes, received) = (a.rec.bytes, a.rec.received);
        let busy = a.busy;
        let end = offset.saturating_add(data.len() as u64);
        if *offset > received {
            let mut r = CommandResult::err(id, "bad_offset", "send the upload from `received`");
            r.data = Some(json!({"received": received}));
            return Err(r);
        }
        if end > bytes {
            return Err(CommandResult::err(
                id,
                "bad_request",
                "the data goes past `bytes`",
            ));
        }
        if end <= received {
            // All of it is there already (also once the upload has ended).
            self.touch_upload(attachment_id);
            if !self.storing() {
                return Err(storage(id));
            }
            return Err(ok_data(id, json!({"received": received})));
        }
        if busy {
            return Err(CommandResult::err(
                id,
                "busy",
                "the upload is being written; try again",
            ));
        }
        let Some(dir) = self.attachments_dir.clone() else {
            return Err(storage(id));
        };
        let skip = (received - offset) as usize;
        let a = self.attachments.get_mut(attachment_id).expect("checked");
        a.busy = true;
        Ok(ChunkPlan {
            id: attachment_id.clone(),
            path: dir.join(part_name(attachment_id)),
            offset: received,
            data: data[skip..].to_vec(),
            fresh: received == 0,
        })
    }

    /// The chunk was written (or not).
    pub fn attach_chunk_done(
        &mut self,
        id: &str,
        plan: &ChunkPlan,
        written: std::io::Result<()>,
    ) -> CommandResult {
        let Some(a) = self.attachments.get_mut(&plan.id) else {
            return CommandResult::err(id, "not_found", "unknown attachment");
        };
        a.busy = false;
        if let Err(e) = written {
            tracing::warn!(error = %e, "writing an upload failed");
            return CommandResult::err(id, "storage", "the rca daemon couldn't write the upload");
        }
        a.rec.received = plan.offset + plan.data.len() as u64;
        a.rec.touched_at = now_ms();
        let received = a.rec.received;
        self.put_attachment(&plan.id);
        self.commit();
        if !self.storing() {
            return storage(id);
        }
        ok_data(id, json!({"received": received}))
    }

    /// Checks an `attach.end` and takes the upload for checking it; `Err` is the result.
    #[allow(clippy::result_large_err)]
    pub fn attach_end_plan(
        &mut self,
        owner: &str,
        cmd: &Command,
    ) -> Result<EndPlan, CommandResult> {
        let id = cmd.command_id.as_str();
        let CommandOp::AttachEnd { attachment_id } = &cmd.op else {
            return Err(CommandResult::err(id, "bad_request", "not attach.end"));
        };
        if !self.storing() {
            return Err(storage(id));
        }
        let a = self.own_upload(owner, id, attachment_id)?;
        if a.rec.state == "ready" {
            let r = ok_data(id, json!({"attachment": Self::attachment_ref(&a.rec)}));
            self.touch_upload(attachment_id);
            if !self.storing() {
                return Err(storage(id));
            }
            return Err(r);
        }
        if a.busy {
            return Err(CommandResult::err(
                id,
                "busy",
                "the upload is being written; try again",
            ));
        }
        if a.rec.received < a.rec.bytes {
            let mut r = CommandResult::err(id, "incomplete", "not all bytes were sent");
            r.data = Some(json!({"received": a.rec.received}));
            return Err(r);
        }
        let Some(dir) = self.attachments_dir.clone() else {
            return Err(storage(id));
        };
        let plan = EndPlan {
            id: attachment_id.clone(),
            part: dir.join(part_name(attachment_id)),
            done: dir.join(&a.rec.file),
            bytes: a.rec.bytes,
            sha256: a.rec.sha256.clone(),
            mime: a.rec.mime.clone(),
        };
        self.attachments
            .get_mut(attachment_id)
            .expect("checked")
            .busy = true;
        Ok(plan)
    }

    /// The upload was checked.
    pub fn attach_end_done(
        &mut self,
        id: &str,
        plan: &EndPlan,
        checked: Result<attach::Checked, attach::EndError>,
    ) -> CommandResult {
        let Some(a) = self.attachments.get_mut(&plan.id) else {
            return CommandResult::err(id, "not_found", "unknown attachment");
        };
        a.busy = false;
        let r = match checked {
            Ok(c) => {
                a.rec.state = "ready".into();
                a.rec.width = Some(c.width);
                a.rec.height = Some(c.height);
                a.rec.thumb = c.thumb;
                a.rec.touched_at = now_ms();
                let r = ok_data(id, json!({"attachment": Self::attachment_ref(&a.rec)}));
                self.put_attachment(&plan.id);
                r
            }
            Err(attach::EndError::NotRun) => {
                CommandResult::err(id, "busy", "the Mac is busy with other images; try again")
            }
            Err(attach::EndError::Io(e)) => {
                tracing::warn!(error = %e, "checking an upload failed");
                // Sent again from the start.
                a.rec.received = 0;
                self.put_attachment(&plan.id);
                CommandResult::err(id, "storage", "the rca daemon couldn't read the upload")
            }
            Err(e) => {
                self.attachments.remove(&plan.id);
                self.ops.push(StoreOp::DeleteAttachment(plan.id.clone()));
                match e {
                    attach::EndError::Checksum => CommandResult::err(
                        id,
                        "checksum",
                        "the upload doesn't match its sha256; send it again",
                    ),
                    _ => CommandResult::err(
                        id,
                        "bad_image",
                        "not a JPEG or PNG image of the declared type, at most 8192 pixels a side",
                    ),
                }
            }
        };
        self.commit();
        if !self.storing() {
            return storage(id);
        }
        r
    }

    /// Checks an `attach.get`: the file to read and the result to fill in; `Err` is the
    /// result.
    #[allow(clippy::result_large_err)]
    pub fn attach_get_plan(&self, owner: &str, cmd: &Command) -> Result<GetPlan, CommandResult> {
        let id = cmd.command_id.as_str();
        let CommandOp::AttachGet {
            attachment_id,
            offset,
        } = &cmd.op
        else {
            return Err(CommandResult::err(id, "bad_request", "not attach.get"));
        };
        if !self.storing() {
            return Err(storage(id));
        }
        let not_found = || CommandResult::err(id, "not_found", "unknown attachment");
        let a = self.attachments.get(attachment_id).ok_or_else(not_found)?;
        // A session's events name it, or it is the device's own.
        let visible = a.rec.shown || a.rec.device_id.as_deref() == Some(owner);
        if a.rec.state != "ready" || !visible {
            return Err(not_found());
        }
        if *offset >= a.rec.bytes {
            return Err(CommandResult::err(
                id,
                "bad_offset",
                "offset is past the end",
            ));
        }
        let dir = self.attachments_dir.clone().ok_or_else(not_found)?;
        Ok(GetPlan {
            path: dir.join(&a.rec.file),
            offset: *offset,
            result: ok_data(
                id,
                json!({
                    "attachment_id": a.rec.id,
                    "mime": a.rec.mime,
                    "bytes": a.rec.bytes,
                    "sha256": a.rec.sha256,
                    "offset": offset,
                }),
            ),
        })
    }

    /// Whether `ids` may go with an instruction of `owner` to session `sid` or launch
    /// `launch`.
    #[allow(clippy::result_large_err)]
    pub(super) fn check_attachments(
        &self,
        id: &str,
        owner: &str,
        ids: &[String],
        sid: Option<&str>,
    ) -> Result<(), CommandResult> {
        if ids.len() > attach::MAX_PER_MESSAGE {
            return Err(CommandResult::err(
                id,
                "bad_request",
                "at most 6 images go with an instruction",
            ));
        }
        if !ids.is_empty() && self.attachments_dir.is_none() {
            return Err(storage(id));
        }
        let distinct: HashSet<&String> = ids.iter().collect();
        if distinct.len() != ids.len() {
            return Err(CommandResult::err(
                id,
                "bad_request",
                "an image is named twice",
            ));
        }
        for aid in ids {
            let usable = self.attachments.get(aid).is_some_and(|a| {
                a.rec.kind == "upload"
                    && a.rec.state == "ready"
                    && a.rec.device_id.as_deref() == Some(owner)
                    && match (&a.rec.session_id, &a.rec.launch_id) {
                        (None, None) => true,
                        (Some(s), _) => Some(s.as_str()) == sid,
                        (None, Some(_)) => false,
                    }
            });
            if !usable {
                return Err(CommandResult::err(
                    id,
                    "bad_attachment",
                    "an image isn't an upload of this device that it can send here",
                ));
            }
        }
        Ok(())
    }

    /// `ids` now belong to session `sid` and/or launch `launch`.
    pub(super) fn bind_attachments(
        &mut self,
        ids: &[String],
        sid: Option<&str>,
        launch: Option<&str>,
    ) {
        let now = now_ms();
        for aid in ids {
            if let Some(a) = self.attachments.get_mut(aid) {
                if let Some(s) = sid {
                    a.rec.session_id = Some(s.to_owned());
                }
                if let Some(l) = launch {
                    a.rec.launch_id = Some(l.to_owned());
                }
                a.rec.touched_at = now;
            }
            self.put_attachment(aid);
        }
    }

    /// The attachments `ids` as an event names them: from then on, paired devices may get
    /// them.
    pub(super) fn show_attachments(&mut self, ids: &[String]) -> Vec<AttachmentRef> {
        let mut refs = Vec::new();
        for aid in ids {
            let Some(a) = self.attachments.get_mut(aid) else {
                continue;
            };
            if a.rec.state != "ready" {
                continue;
            }
            refs.push(Self::attachment_ref(&a.rec));
            if !a.rec.shown {
                a.rec.shown = true;
                self.put_attachment(aid);
            }
        }
        refs
    }

    /// An upload was asked about again: it isn't unused yet.
    fn touch_upload(&mut self, aid: &str) {
        if let Some(a) = self.attachments.get_mut(aid) {
            a.rec.touched_at = now_ms();
            self.put_attachment(aid);
            self.commit();
        }
    }

    /// Whether what changes is still written (not shutting down, the database working):
    /// attachment commands are refused otherwise, and no file is removed for them.
    fn storing(&self) -> bool {
        !self.stopped && !self.store_failed
    }

    /// The block that lists an instruction's images for the agent (empty without any).
    pub(super) fn attachment_block(&self, ids: &[String]) -> String {
        let Some(dir) = &self.attachments_dir else {
            return String::new();
        };
        let paths: Vec<String> = ids
            .iter()
            .filter_map(|aid| self.attachments.get(aid))
            .filter(|a| a.rec.state == "ready")
            .map(|a| dir.join(&a.rec.file).display().to_string())
            .collect();
        if paths.is_empty() {
            return String::new();
        }
        let mut text = String::from("\n\n[rca] Attached images (view them before answering):");
        for p in paths {
            text.push_str("\n- ");
            text.push_str(&p);
        }
        text
    }

    // ---------------------------------------------------------------- reads by the agents

    /// A `PreToolUse` that reads a file (Claude's `Read`, Codex's `view_image`): the path to
    /// resolve off the lock, and the directory it is relative to.
    pub fn read_check_wanted(event: &str, input: &Value) -> Option<(String, Option<String>)> {
        if event != "PreToolUse" {
            return None;
        }
        let tool_input = input.get("tool_input")?;
        let path = match s_str(input, "tool_name")? {
            "Read" => s_str(tool_input, "file_path")?,
            "view_image" => s_str(tool_input, "path")?,
            _ => return None,
        };
        Some((path.to_owned(), s_str(input, "cwd").map(str::to_owned)))
    }

    /// Hands over the path `read_check_wanted` asked to resolve, for the next hook.
    pub fn set_hook_read(&mut self, read: Option<ReadPath>) {
        self.hook_read = read;
    }

    /// Whether a `PreToolUse` of session `sid` that reads a file is allowed (Claude reading
    /// one of the session's attachments: the file, resolved) or denied (another file in the
    /// attachments directory). `None`: not rca's to decide.
    pub(super) fn attachment_read(
        &mut self,
        agent: Agent,
        sid: &str,
        input: &Value,
    ) -> Option<Result<PathBuf, ()>> {
        let (given, cwd) = Self::read_check_wanted("PreToolUse", input)?;
        let read = self.hook_read.take();
        let resolved = match read {
            Some(r) if r.given == given => r.resolved,
            _ => attach::resolve(&given, cwd.as_deref()),
        }?;
        let dir = self.attachments_dir.as_ref()?;
        if !resolved.starts_with(dir) {
            return None;
        }
        let own = self.attachments.values().any(|a| {
            a.rec.state == "ready"
                && a.rec.session_id.as_deref() == Some(sid)
                && dir.join(&a.rec.file) == resolved
        });
        match (own, agent) {
            (true, Agent::Claude) => Some(Ok(resolved)),
            (true, Agent::Codex) => None,
            (false, _) => Some(Err(())),
        }
    }

    // ---------------------------------------------------------------- the agents' images

    /// A `PostToolUse` of a connected session that may show an image: where it comes from.
    pub fn image_wanted(&self, agent: Agent, event: &str, input: &Value) -> Option<ImageSource> {
        if event != "PostToolUse" || self.attachments_dir.is_none() {
            return None;
        }
        let sid = session_key(agent, input)?;
        if !self.rc_is_on(&sid) {
            return None;
        }
        let tool_input = input.get("tool_input");
        let file = match s_str(input, "tool_name") {
            Some("Read") => tool_input
                .and_then(|t| s_str(t, "file_path"))
                .filter(|p| attach::looks_like_image(p)),
            Some("view_image") => tool_input.and_then(|t| s_str(t, "path")),
            _ => None,
        };
        let inline = s_str(input, "rca_image").map(str::to_owned);
        match file {
            Some(path) => Some(ImageSource::File {
                path: path.to_owned(),
                cwd: s_str(input, "cwd").map(str::to_owned),
                inline,
            }),
            None => inline.map(ImageSource::Inline),
        }
    }

    /// Hands over what `image_wanted` asked to read, for the next hook.
    pub fn set_hook_image(&mut self, read: Option<ImageRead>) {
        self.hook_image = read;
    }

    /// The copy made for the last hook that wasn't kept: its file is to be removed.
    pub fn take_unused_image(&mut self) -> Option<String> {
        self.hook_image
            .take()
            .and_then(|r| r.made)
            .map(|(id, _)| format!("{id}.jpg"))
    }

    /// The image of the `PostToolUse` being handled for session `sid`, as stored.
    pub(super) fn hook_image_ref(&mut self, sid: &str) -> Option<AttachmentRef> {
        let read = self.hook_image.as_mut()?;
        let dir = self.attachments_dir.clone()?;
        // One of the session's own attachments: that one.
        if let Some(resolved) = &read.resolved
            && let Some(aid) = self
                .attachments
                .values()
                .find(|a| {
                    a.rec.state == "ready"
                        && a.rec.session_id.as_deref() == Some(sid)
                        && &dir.join(&a.rec.file) == resolved
                })
                .map(|a| a.rec.id.clone())
        {
            return self.show_attachments(&[aid]).pop();
        }
        let (_, made) = read.made.as_ref()?;
        let source = made.source_sha256.clone();
        // The same content again: the same image.
        let theirs: Vec<&Attachment> = self
            .attachments
            .values()
            .filter(|a| a.rec.kind == "agent" && a.rec.session_id.as_deref() == Some(sid))
            .collect();
        if let Some(a) = theirs
            .iter()
            .find(|a| a.rec.source_sha256.as_deref() == Some(source.as_str()))
        {
            return Some(Self::attachment_ref(&a.rec));
        }
        if theirs.len() >= attach::AGENT_PER_SESSION {
            return None;
        }
        let (aid, made) = self.hook_image.as_mut()?.made.take()?;
        if self.attachments.contains_key(&aid) {
            self.hook_image.as_mut()?.made = Some((aid, made));
            return None;
        }
        let now = now_ms();
        let rec = AttachmentRec {
            id: aid.clone(),
            kind: "agent".into(),
            device_id: None,
            session_id: Some(sid.to_owned()),
            launch_id: None,
            file: format!("{aid}.jpg"),
            mime: "image/jpeg".into(),
            bytes: made.jpeg.len() as u64,
            sha256: attach::sha256_hex(&made.jpeg),
            received: made.jpeg.len() as u64,
            state: "ready".into(),
            width: Some(made.width),
            height: Some(made.height),
            thumb: made.thumb.clone(),
            source_sha256: Some(made.source_sha256.clone()),
            created_at: now,
            touched_at: now,
            shown: true,
        };
        let r = Self::attachment_ref(&rec);
        self.attachments
            .insert(aid.clone(), Attachment { rec, busy: false });
        self.put_attachment(&aid);
        Some(r)
    }

    // ---------------------------------------------------------------- vocabulary

    /// Checks a `vocab.get`: the session's directory and diffs, or the path to check as a
    /// launch candidate off the lock; `Err` is the result.
    #[allow(clippy::result_large_err)]
    pub fn vocab_plan(&self, cmd: &Command) -> Result<VocabPlan, CommandResult> {
        let id = cmd.command_id.as_str();
        let CommandOp::VocabGet { s: sid, path } = &cmd.op else {
            return Err(CommandResult::err(id, "bad_request", "not vocab.get"));
        };
        match (sid, path) {
            (Some(sid), None) => {
                let s = self
                    .sessions
                    .get(sid)
                    .ok_or_else(|| CommandResult::err(id, "no_session", "unknown session"))?;
                let (diffs, diffs_cut) =
                    self.store
                        .recent_diffs(sid, crate::vocab::DIFFS, crate::vocab::DIFF_BYTES);
                Ok(VocabPlan {
                    dir: Some(s.rec.cwd.clone()).filter(|c| !c.is_empty()),
                    candidate: None,
                    diffs,
                    diffs_cut,
                    locations: self.locations.clone(),
                })
            }
            (None, Some(path)) => Ok(VocabPlan {
                dir: None,
                candidate: Some(path.clone()),
                diffs: Vec::new(),
                diffs_cut: false,
                locations: self.locations.clone(),
            }),
            _ => Err(CommandResult::err(
                id,
                "bad_request",
                "name a session (s) or a path",
            )),
        }
    }

    // ---------------------------------------------------------------- retention

    /// Forgets attachments past their time (docs/spec/02-agent-adapters.md#attachments):
    /// returns their files, to remove off the lock.
    pub(super) fn purge_attachments(&mut self, now: i64) -> Vec<String> {
        let gone: Vec<String> = self
            .attachments
            .values()
            .filter(|a| !a.busy)
            .filter(|a| {
                let r = &a.rec;
                let idle = now - r.touched_at > attach::UNUSED_MS;
                let launch_over = |l: &str| {
                    self.launches.get(l).is_none_or(|l| {
                        !matches!(
                            l.rec.state,
                            rca_proto::LaunchState::Starting | rca_proto::LaunchState::Bound
                        )
                    })
                };
                now - r.created_at > attach::KEEP_MS
                    || match (&r.session_id, &r.launch_id) {
                        (Some(s), _) => !self.sessions.contains_key(s),
                        (None, None) => idle,
                        (None, Some(l)) => idle && launch_over(l),
                    }
            })
            .map(|a| a.rec.id.clone())
            .collect();
        let mut files = Vec::new();
        for aid in gone {
            if let Some(a) = self.attachments.remove(&aid) {
                files.push(a.rec.file.clone());
                files.push(part_name(&aid));
                self.ops.push(StoreOp::DeleteAttachment(aid));
            }
        }
        files
    }
}
