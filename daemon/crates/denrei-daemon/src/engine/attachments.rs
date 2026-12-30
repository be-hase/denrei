//! Attachments (docs/spec/05-protocol.md#attachments): uploads from devices, their use in
//! instructions, the images the agents read, and which session may read which file. The
//! engine keeps the records; file and image work runs off the lock (`crate::attach`, driven
//! by `control.rs`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use denrei_proto::AttachmentRef;
use denrei_proto::Text;

use super::*;
use crate::attach::{self, FileId, FileStat, ReadCheck};
use crate::store::AttachmentRec;

/// An operation on an attachment run off the lock: its token, and when it started. A result
/// that comes with another token came too late, and changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Busy {
    pub token: u64,
    pub since: i64,
}

pub(super) struct Attachment {
    pub rec: AttachmentRec,
    /// A chunk being written, or the upload being checked, off the lock.
    pub busy: Option<Busy>,
    /// Which file it is, once it is ready.
    pub file_id: Option<FileId>,
}

/// The attachments by id, and by who sent them, by session and by file; with the bytes they
/// hold per session and in all. Every change goes through `insert`, `remove` or `update`.
#[derive(Default)]
pub(super) struct Attachments {
    all: HashMap<String, Attachment>,
    by_owner: HashMap<String, HashSet<String>>,
    by_session: HashMap<String, HashSet<String>>,
    by_file: HashMap<FileId, String>,
    session_bytes: HashMap<String, u64>,
    total_bytes: u64,
}

fn unindex(index: &mut HashMap<String, HashSet<String>>, key: &str, id: &str) {
    if let Some(ids) = index.get_mut(key) {
        ids.remove(id);
        if ids.is_empty() {
            index.remove(key);
        }
    }
}

impl Attachments {
    pub fn get(&self, id: &str) -> Option<&Attachment> {
        self.all.get(id)
    }

    pub fn contains_key(&self, id: &str) -> bool {
        self.all.contains_key(id)
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn values(&self) -> impl Iterator<Item = &Attachment> {
        self.all.values()
    }

    pub fn insert(&mut self, a: Attachment) {
        let id = a.rec.id.clone();
        self.remove(&id);
        if let Some(o) = &a.rec.device_id {
            self.by_owner
                .entry(o.clone())
                .or_default()
                .insert(id.clone());
        }
        if let Some(s) = &a.rec.session_id {
            self.by_session
                .entry(s.clone())
                .or_default()
                .insert(id.clone());
            *self.session_bytes.entry(s.clone()).or_default() += a.rec.bytes;
        }
        if let Some(f) = a.file_id {
            self.by_file.insert(f, id.clone());
        }
        self.total_bytes += a.rec.bytes;
        self.all.insert(id, a);
    }

    pub fn remove(&mut self, id: &str) -> Option<Attachment> {
        let a = self.all.remove(id)?;
        if let Some(o) = &a.rec.device_id {
            unindex(&mut self.by_owner, o, id);
        }
        if let Some(s) = &a.rec.session_id {
            unindex(&mut self.by_session, s, id);
            if let Some(b) = self.session_bytes.get_mut(s) {
                *b = b.saturating_sub(a.rec.bytes);
                if *b == 0 {
                    self.session_bytes.remove(s);
                }
            }
        }
        if let Some(f) = a.file_id
            && self.by_file.get(&f).is_some_and(|x| x == id)
        {
            self.by_file.remove(&f);
        }
        self.total_bytes = self.total_bytes.saturating_sub(a.rec.bytes);
        Some(a)
    }

    /// Changes an attachment, keeping the indexes right.
    pub fn update<R>(&mut self, id: &str, f: impl FnOnce(&mut Attachment) -> R) -> Option<R> {
        let mut a = self.remove(id)?;
        let r = f(&mut a);
        self.insert(a);
        Some(r)
    }

    /// The attachments a device or local client sent.
    pub fn of_owner<'a>(&'a self, owner: &str) -> impl Iterator<Item = &'a Attachment> + 'a {
        self.by_owner
            .get(owner)
            .into_iter()
            .flatten()
            .filter_map(|id| self.all.get(id))
    }

    /// The attachments of a session.
    pub fn of_session<'a>(&'a self, sid: &str) -> impl Iterator<Item = &'a Attachment> + 'a {
        self.by_session
            .get(sid)
            .into_iter()
            .flatten()
            .filter_map(|id| self.all.get(id))
    }

    /// The attachment whose file is `file`.
    pub fn by_file(&self, file: FileId) -> Option<&Attachment> {
        self.by_file.get(&file).and_then(|id| self.all.get(id))
    }

    pub fn session_bytes(&self, sid: &str) -> u64 {
        self.session_bytes.get(sid).copied().unwrap_or(0)
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }
}

impl std::ops::Index<&String> for Attachments {
    type Output = Attachment;
    fn index(&self, id: &String) -> &Attachment {
        &self.all[id]
    }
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
    pub token: u64,
}

/// An upload to check off the lock (`attach_end_plan`).
#[derive(Debug)]
pub struct EndPlan {
    pub id: String,
    pub part: PathBuf,
    pub done: PathBuf,
    /// The link made on the way, its name this operation's own.
    pub tmp: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    pub mime: String,
    /// What looks at it, for a video.
    pub video_tool: Option<PathBuf>,
    pub token: u64,
}

/// Part of an attachment to read off the lock (`attach_get_plan`).
#[derive(Debug)]
pub struct GetPlan {
    pub path: PathBuf,
    pub result: CommandResult,
    pub offset: u64,
}

/// Where an image a `PostToolUse` names is to come from.
#[derive(Debug, Clone)]
pub enum ImageSource {
    /// A file the tool read, as named (relative to `cwd`); the image of its result, which
    /// is taken first; and the file as it was right before the tool read it, which alone is
    /// read when the result has no image.
    File {
        path: String,
        cwd: Option<String>,
        inline: Option<String>,
        expect: Option<FileStat>,
    },
    /// An image in the tool's result, base64, as `control::run_hook` found
    /// it (`denrei_image`).
    Inline(String),
}

/// What was read off the lock for a `PostToolUse` (`set_hook_image`).
#[derive(Debug, Clone, Default)]
pub struct ImageRead {
    /// Which file the tool read.
    pub file: Option<FileId>,
    /// The copy made of it and already written, under this id, as that file.
    pub made: Option<(String, attach::AgentImage, FileId)>,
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
    CommandResult::err(id, "storage", Text::attachments_unwritable())
}

pub(crate) fn ok_data(id: &str, data: Value) -> CommandResult {
    let mut r = CommandResult::ok(id, None);
    r.data = Some(data);
    r
}

/// The result of an operation that reported after it was given up.
fn late(id: &str) -> CommandResult {
    CommandResult::err(id, "busy", Text::upload_slow())
}

fn part_name(id: &str) -> String {
    format!("{id}.part")
}

impl Engine {
    /// Where attachments are kept (resolved). The records are checked against the files:
    /// an upload has received what its partial file holds, and an attachment whose file is
    /// gone is forgotten.
    pub fn set_attachments_dir(&mut self, dir: PathBuf) {
        self.attachments_dir_id = attach::stat(&dir).map(|s| s.id);
        self.reconcile_attachments(&dir);
        self.attachments_dir = Some(dir);
    }

    fn reconcile_attachments(&mut self, dir: &Path) {
        let ids: Vec<String> = self
            .attachments
            .values()
            .map(|a| a.rec.id.clone())
            .collect();
        for aid in ids {
            let Some(a) = self.attachments.get(&aid) else {
                continue;
            };
            let regular = |p: PathBuf| attach::lstat(&p).filter(|s| s.regular);
            if a.rec.state == "ready" {
                match regular(dir.join(&a.rec.file)).filter(|f| f.size == a.rec.bytes) {
                    Some(f) => {
                        self.attachments.update(&aid, |a| a.file_id = Some(f.id));
                    }
                    // A video's stills go with it. What is left of them is swept.
                    None => {
                        self.forget_attachment(&aid);
                    }
                }
                continue;
            }
            let received = a.rec.received;
            match regular(dir.join(part_name(&aid))) {
                None if received > 0 => {
                    self.attachments.remove(&aid);
                    self.ops.push(StoreOp::DeleteAttachment(aid));
                }
                Some(f) => {
                    self.attachments.update(&aid, |a| {
                        a.rec.received = received.min(f.size);
                        a.file_id = Some(f.id);
                    });
                    if f.size < received {
                        self.put_attachment(&aid);
                    }
                }
                None => {}
            }
        }
        self.commit();
    }

    /// What looks at videos (`crate::video`): with it, they are taken.
    pub fn set_video_tool(&mut self, tool: Option<PathBuf>) {
        self.video_tool = tool;
    }

    pub(super) fn takes_videos(&self) -> bool {
        self.video_tool.is_some() && self.attachments_dir.is_some()
    }

    /// `ids`, each with the sheets of its stills if it is a video.
    fn with_sheets(&self, ids: &[String]) -> Vec<String> {
        let mut all = Vec::new();
        for aid in ids {
            all.push(aid.clone());
            if let Some(a) = self.attachments.get(aid) {
                all.extend(a.rec.sheets.iter().cloned());
            }
        }
        all
    }

    pub fn attachments_dir(&self) -> Option<PathBuf> {
        self.attachments_dir.clone()
    }

    pub(super) fn recover_attachments(&mut self) -> anyhow::Result<()> {
        for rec in self.store.load_attachments()? {
            self.attachments.insert(Attachment {
                rec,
                busy: None,
                file_id: None,
            });
        }
        Ok(())
    }

    /// Whether files of these names are attachments' own.
    pub fn has_attachment_files(&self, names: &[String]) -> bool {
        let files = self.attachment_files();
        names.iter().all(|n| files.contains(n))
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
            seconds: rec.seconds,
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
            return CommandResult::err(id, "bad_request", Text::image_type());
        };
        let video = mime == attach::VIDEO;
        if video && !self.takes_videos() {
            return CommandResult::err(id, "bad_request", Text::image_type());
        }
        if video && (bytes == 0 || bytes > attach::MAX_VIDEO) {
            return CommandResult::err(id, "too_large", Text::video_too_large());
        }
        if !video && (bytes == 0 || bytes > attach::MAX_UPLOAD) {
            return CommandResult::err(id, "too_large", Text::image_too_large());
        }
        if !attach::is_sha256(sha256) {
            return CommandResult::err(
                id,
                "bad_request",
                Text::plain("sha256 is 64 lowercase hex digits"),
            );
        }
        if self.attachments_dir.is_none() || !self.storing() {
            return storage(id);
        }
        let now = now_ms();
        // The same upload again (after a reconnect): resumed.
        let again = self
            .attachments
            .of_owner(owner)
            .find(|a| {
                Self::unused(a, owner)
                    && a.rec.mime == mime
                    && a.rec.bytes == bytes
                    && a.rec.sha256 == sha256
            })
            .map(|a| a.rec.id.clone());
        if let Some(aid) = again {
            let received = self
                .attachments
                .update(&aid, |a| {
                    a.rec.touched_at = now;
                    a.rec.received
                })
                .unwrap_or(0);
            self.put_attachment(&aid);
            return ok_data(id, json!({"attachment_id": aid, "received": received}));
        }
        let (count, total) = self
            .attachments
            .of_owner(owner)
            .filter(|a| Self::unused(a, owner))
            .fold((0usize, 0u64), |(n, b), a| {
                let sheets = a.rec.sheets.iter().filter_map(|s| self.attachments.get(s));
                let sheets: u64 = sheets.map(|s| s.rec.bytes).sum();
                (n + 1, b + a.rec.bytes + sheets)
            });
        if count >= attach::DEVICE_UNUSED || total + bytes > attach::DEVICE_BYTES {
            return CommandResult::err(id, "limit", Text::device_uploads_full());
        }
        if self.attachments.total_bytes() + bytes > attach::HOST_BYTES {
            return CommandResult::err(id, "limit", Text::host_images_full());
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
            seconds: None,
            sheets: Vec::new(),
        };
        self.attachments.insert(Attachment {
            rec,
            busy: None,
            file_id: None,
        });
        self.put_attachment(&aid);
        ok_data(id, json!({"attachment_id": aid, "received": 0}))
    }

    /// An upload of `owner`, or the result that refuses it.
    #[allow(clippy::result_large_err)]
    fn own_upload(&self, owner: &str, id: &str, aid: &str) -> Result<&Attachment, CommandResult> {
        self.attachments
            .get(aid)
            .filter(|a| a.rec.kind == "upload" && a.rec.device_id.as_deref() == Some(owner))
            .filter(|_| !self.revoked_devices.contains(owner))
            .ok_or_else(|| CommandResult::err(id, "not_found", Text::unknown_attachment()))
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
            return Err(CommandResult::err(
                id,
                "bad_request",
                Text::plain("not attach.chunk"),
            ));
        };
        let Ok(data) = data_encoding::BASE64.decode(data.as_bytes()) else {
            return Err(CommandResult::err(
                id,
                "bad_request",
                Text::plain("data isn't base64"),
            ));
        };
        if data.is_empty() || data.len() > attach::MAX_CHUNK {
            return Err(CommandResult::err(
                id,
                "bad_request",
                Text::plain("a chunk holds 1 to 131072 bytes"),
            ));
        }
        if !self.storing() {
            return Err(storage(id));
        }
        let a = self.own_upload(owner, id, attachment_id)?;
        let (bytes, received) = (a.rec.bytes, a.rec.received);
        let busy = Self::is_busy(a);
        let end = offset.saturating_add(data.len() as u64);
        if *offset > received {
            let mut r = CommandResult::err(
                id,
                "bad_offset",
                Text::plain("send the upload from `received`"),
            );
            r.data = Some(json!({"received": received}));
            return Err(r);
        }
        if end > bytes {
            return Err(CommandResult::err(
                id,
                "bad_request",
                Text::plain("the data goes past `bytes`"),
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
            return Err(CommandResult::err(id, "busy", Text::upload_writing()));
        }
        let Some(dir) = self.attachments_dir.clone() else {
            return Err(storage(id));
        };
        let skip = (received - offset) as usize;
        let token = self.take_busy(attachment_id);
        Ok(ChunkPlan {
            id: attachment_id.clone(),
            path: dir.join(part_name(attachment_id)),
            offset: received,
            data: data[skip..].to_vec(),
            fresh: received == 0,
            token,
        })
    }

    /// The chunk was written (or not).
    pub fn attach_chunk_done(
        &mut self,
        id: &str,
        plan: &ChunkPlan,
        written: std::io::Result<attach::FileStat>,
    ) -> CommandResult {
        if !self.end_busy(&plan.id, plan.token) {
            return late(id);
        }
        let part = match written {
            Ok(part) => part,
            Err(e) => {
                tracing::warn!(error = %e, "writing an upload failed");
                return CommandResult::err(id, "storage", Text::upload_unwritten());
            }
        };
        let received = plan.offset + plan.data.len() as u64;
        self.attachments.update(&plan.id, |a| {
            a.rec.received = received;
            a.rec.touched_at = now_ms();
            // The partial file is the attachment's too: a read of it is denied.
            a.file_id = Some(part.id);
        });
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
            return Err(CommandResult::err(
                id,
                "bad_request",
                Text::plain("not attach.end"),
            ));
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
        // Kept for the device to go on with: not unused yet.
        let kept = if Self::is_busy(a) {
            Some(CommandResult::err(id, "busy", Text::upload_writing()))
        } else if a.rec.received < a.rec.bytes {
            let mut r =
                CommandResult::err(id, "incomplete", Text::plain("not all bytes were sent"));
            r.data = Some(json!({"received": a.rec.received}));
            Some(r)
        } else {
            None
        };
        if let Some(r) = kept {
            self.touch_upload(attachment_id);
            if !self.storing() {
                return Err(storage(id));
            }
            return Err(r);
        }
        let Some(dir) = self.attachments_dir.clone() else {
            return Err(storage(id));
        };
        let a = self.attachments.get(attachment_id).expect("checked");
        let (done, bytes, sha256, mime) = (
            dir.join(&a.rec.file),
            a.rec.bytes,
            a.rec.sha256.clone(),
            a.rec.mime.clone(),
        );
        // Begun with a daemon that takes videos: it stays, for one that does.
        if mime == attach::VIDEO && self.video_tool.is_none() {
            return Err(CommandResult::err(id, "bad_request", Text::image_type()));
        }
        let token = self.take_busy(attachment_id);
        Ok(EndPlan {
            id: attachment_id.clone(),
            part: dir.join(part_name(attachment_id)),
            done,
            // A video's ends as macOS wants it.
            tmp: dir.join(match mime == attach::VIDEO {
                true => format!("{attachment_id}.{token}.link.mp4"),
                false => format!("{attachment_id}.{token}.link"),
            }),
            video_tool: self.video_tool.clone().filter(|_| mime == attach::VIDEO),
            bytes,
            sha256,
            mime,
            token,
        })
    }

    /// The upload was checked.
    pub fn attach_end_done(
        &mut self,
        id: &str,
        plan: &EndPlan,
        checked: Result<attach::Checked, attach::EndError>,
    ) -> CommandResult {
        if !self.end_busy(&plan.id, plan.token) {
            return late(id);
        }
        let r = match checked {
            Ok(c) => {
                let sheets: Vec<String> = c.sheets.iter().map(|s| s.id.clone()).collect();
                for sheet in c.sheets {
                    self.insert_sheet(sheet);
                }
                let rec = self
                    .attachments
                    .update(&plan.id, |a| {
                        a.rec.state = "ready".into();
                        a.rec.width = Some(c.width);
                        a.rec.height = Some(c.height);
                        a.rec.thumb = c.thumb;
                        a.rec.seconds = c.seconds;
                        a.rec.sheets = sheets;
                        a.rec.touched_at = now_ms();
                        a.file_id = c.file.map(|f| f.id);
                        a.rec.clone()
                    })
                    .expect("checked");
                self.put_attachment(&plan.id);
                ok_data(id, json!({"attachment": Self::attachment_ref(&rec)}))
            }
            Err(attach::EndError::NotRun) => CommandResult::err(id, "busy", Text::images_busy()),
            Err(attach::EndError::Io(e)) => {
                tracing::warn!(error = %e, "checking an upload failed");
                // Sent again from the start.
                self.attachments.update(&plan.id, |a| a.rec.received = 0);
                self.put_attachment(&plan.id);
                CommandResult::err(id, "storage", Text::upload_unread())
            }
            Err(e) => {
                let video = plan.mime == attach::VIDEO;
                self.attachments.remove(&plan.id);
                self.ops.push(StoreOp::DeleteAttachment(plan.id.clone()));
                match e {
                    attach::EndError::Checksum => {
                        CommandResult::err(id, "checksum", Text::upload_mismatch())
                    }
                    _ if video => CommandResult::err(id, "bad_image", Text::not_a_video()),
                    _ => CommandResult::err(id, "bad_image", Text::not_an_image()),
                }
            }
        };
        self.commit();
        if !self.storing() {
            return storage(id);
        }
        r
    }

    /// Stills of a video that has ended, as an attachment of their own: kept, given to its session
    /// and removed with the video.
    fn insert_sheet(&mut self, sheet: attach::Sheet) {
        let now = now_ms();
        let id = sheet.id.clone();
        self.attachments.insert(Attachment {
            rec: AttachmentRec {
                id: sheet.id.clone(),
                kind: "sheet".into(),
                device_id: None,
                session_id: None,
                launch_id: None,
                file: attach::made_name(&sheet.id),
                mime: "image/jpeg".into(),
                bytes: sheet.bytes,
                sha256: sheet.sha256,
                received: sheet.bytes,
                state: "ready".into(),
                width: Some(sheet.width),
                height: Some(sheet.height),
                thumb: sheet.thumb,
                source_sha256: None,
                created_at: now,
                touched_at: now,
                shown: false,
                seconds: None,
                sheets: Vec::new(),
            },
            busy: None,
            file_id: Some(sheet.file.id),
        });
        self.put_attachment(&id);
    }

    /// Forgets an attachment, and a video's sheets with it: their files, to remove off the lock.
    fn forget_attachment(&mut self, aid: &str) -> Vec<String> {
        let mut files = Vec::new();
        for id in self.with_sheets(&[aid.to_owned()]) {
            if let Some(a) = self.attachments.remove(&id) {
                files.push(a.rec.file);
                files.push(part_name(&id));
                self.ops.push(StoreOp::DeleteAttachment(id));
            }
        }
        files
    }

    /// Runs an `attach.discard`: an upload of `owner` that isn't used yet is forgotten, and
    /// its files are to be removed off the lock (with the result, and where they are). An
    /// unknown upload (or another device's) is discarded already. `Err` is the result.
    #[allow(clippy::result_large_err)]
    pub fn attach_discard_plan(
        &mut self,
        owner: &str,
        cmd: &Command,
    ) -> Result<(CommandResult, Vec<String>, PathBuf), CommandResult> {
        let id = cmd.command_id.as_str();
        let CommandOp::AttachDiscard { attachment_id: aid } = &cmd.op else {
            return Err(CommandResult::err(
                id,
                "bad_request",
                Text::plain("not attach.discard"),
            ));
        };
        if !self.storing() {
            return Err(storage(id));
        }
        let discarded = || CommandResult::ok(id, Some(Text::discarded()));
        let Ok(a) = self.own_upload(owner, id, aid) else {
            return Err(discarded());
        };
        if a.rec.session_id.is_some() || a.rec.launch_id.is_some() {
            return Err(CommandResult::err(id, "bad_attachment", Text::image_used()));
        }
        let Some(dir) = self.attachments_dir.clone() else {
            return Err(storage(id));
        };
        let files = self.forget_attachment(aid);
        self.commit();
        if !self.storing() {
            return Err(storage(id));
        }
        Ok((discarded(), files, dir))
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
            return Err(CommandResult::err(
                id,
                "bad_request",
                Text::plain("not attach.get"),
            ));
        };
        if !self.storing() {
            return Err(storage(id));
        }
        let not_found = || CommandResult::err(id, "not_found", Text::unknown_attachment());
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
                Text::plain("offset is past the end"),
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
                Text::too_many_images(),
            ));
        }
        if !ids.is_empty() && self.attachments_dir.is_none() {
            return Err(storage(id));
        }
        let distinct: HashSet<&String> = ids.iter().collect();
        if distinct.len() != ids.len() {
            return Err(CommandResult::err(id, "bad_request", Text::image_twice()));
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
                    Text::image_not_usable(),
                ));
            }
        }
        let videos = ids
            .iter()
            .filter_map(|aid| self.attachments.get(aid))
            .filter(|a| a.rec.seconds.is_some());
        if videos.count() > 1 {
            return Err(CommandResult::err(id, "bad_request", Text::one_video()));
        }
        if let Some(sid) = sid {
            let new: u64 = self
                .with_sheets(ids)
                .iter()
                .filter_map(|aid| self.attachments.get(aid))
                .filter(|a| a.rec.session_id.is_none())
                .map(|a| a.rec.bytes)
                .sum();
            if new > 0 && self.attachments.session_bytes(sid) + new > attach::SESSION_BYTES {
                return Err(CommandResult::err(id, "limit", Text::session_images_full()));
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
        for aid in &self.with_sheets(ids) {
            self.attachments.update(aid, |a| {
                if let Some(s) = sid {
                    a.rec.session_id = Some(s.to_owned());
                }
                if let Some(l) = launch {
                    a.rec.launch_id = Some(l.to_owned());
                }
                a.rec.touched_at = now;
            });
            self.put_attachment(aid);
        }
    }

    /// The attachments `ids` as an event names them: from then on, paired devices may get
    /// them.
    pub(super) fn show_attachments(&mut self, ids: &[String]) -> Vec<AttachmentRef> {
        let mut refs = Vec::new();
        for aid in ids {
            let Some(a) = self.attachments.get(aid) else {
                continue;
            };
            if a.rec.state != "ready" {
                continue;
            }
            refs.push(Self::attachment_ref(&a.rec));
            if !a.rec.shown {
                self.attachments.update(aid, |a| a.rec.shown = true);
                self.put_attachment(aid);
            }
        }
        refs
    }

    /// An upload was asked about again: it isn't unused yet.
    fn touch_upload(&mut self, aid: &str) {
        if self
            .attachments
            .update(aid, |a| a.rec.touched_at = now_ms())
            .is_some()
        {
            self.put_attachment(aid);
            self.commit();
        }
    }

    /// Whether work on an attachment off the lock is under way: work that hasn't reported
    /// for `STUCK_MS` is given up (its late report changes nothing).
    fn is_busy(a: &Attachment) -> bool {
        a.busy
            .is_some_and(|b| now_ms() - b.since <= attach::STUCK_MS)
    }

    /// Whether the operation with `token` is still the attachment's.
    pub fn attach_op_current(&self, aid: &str, token: u64) -> bool {
        self.storing()
            && self
                .attachments
                .get(aid)
                .and_then(|a| a.busy)
                .is_some_and(|b| b.token == token)
    }

    /// Marks an attachment as worked on off the lock: the operation's token.
    fn take_busy(&mut self, aid: &str) -> u64 {
        self.attach_token += 1;
        let busy = Busy {
            token: self.attach_token,
            since: now_ms(),
        };
        self.attachments.update(aid, |a| a.busy = Some(busy));
        busy.token
    }

    /// The operation with `token` reported: whether it is still the attachment's.
    fn end_busy(&mut self, aid: &str, token: u64) -> bool {
        self.attachments
            .update(aid, |a| {
                let current = a.busy.is_some_and(|b| b.token == token);
                if current {
                    a.busy = None;
                }
                current
            })
            .unwrap_or(false)
    }

    /// Gives up the work off the lock on uploads of `device`, which was revoked: what it
    /// reports later changes nothing.
    pub(super) fn give_up_uploads(&mut self, device: &str) {
        let busy: Vec<String> = self
            .attachments
            .values()
            .filter(|a| a.busy.is_some() && a.rec.device_id.as_deref() == Some(device))
            .map(|a| a.rec.id.clone())
            .collect();
        for aid in busy {
            self.attachments.update(&aid, |a| a.busy = None);
        }
    }

    /// Whether the attachments `ids` are all still kept, and ready.
    pub(super) fn attachments_kept(&self, ids: &[String]) -> bool {
        ids.iter().all(|aid| {
            self.attachments
                .get(aid)
                .is_some_and(|a| a.rec.state == "ready")
        })
    }

    /// Whether what changes is still written (not shutting down, the database working):
    /// attachment commands are refused otherwise, and no file is removed for them.
    fn storing(&self) -> bool {
        !self.stopped && !self.store_failed
    }

    /// The block that lists an instruction's images and video for the agent (empty without any). Agents
    /// look at images only: a video comes with its stills.
    pub(super) fn attachment_block(&self, ids: &[String]) -> String {
        let Some(dir) = &self.attachments_dir else {
            return String::new();
        };
        let ready = |aid: &String| self.attachments.get(aid).filter(|a| a.rec.state == "ready");
        let path = |a: &Attachment| dir.join(&a.rec.file).display().to_string();
        let (videos, images): (Vec<_>, Vec<_>) = ids
            .iter()
            .filter_map(ready)
            .partition(|a| a.rec.seconds.is_some());
        let mut text = String::new();
        if !images.is_empty() {
            text.push_str(ATTACHED);
            text.push_str("images (view them before answering):");
            for a in images {
                text.push_str("\n- ");
                text.push_str(&path(a));
            }
        }
        for a in videos {
            let r = &a.rec;
            text.push_str(ATTACHED);
            text.push_str(&format!(
                "video, {} long, {}x{}: {}",
                crate::video::written(r.seconds.unwrap_or(0)),
                r.width.unwrap_or(0),
                r.height.unwrap_or(0),
                path(a),
            ));
            let sheets: Vec<_> = r.sheets.iter().filter_map(ready).collect();
            if !sheets.is_empty() {
                text.push_str(
                    "\nStills of it in order, each with its time (view them before answering):",
                );
            }
            for sheet in sheets {
                text.push_str("\n- ");
                text.push_str(&path(sheet));
            }
        }
        text
    }

    // ---------------------------------------------------------------- reads by the agents

    /// A `PreToolUse` that reads a file (Claude's `Read`, Codex's `view_image`): the path to
    /// check off the lock, and the directory it is relative to.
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

    /// The attachments directory and which directory it is, to check reads against.
    pub fn read_check_dir(&self) -> Option<(PathBuf, FileId)> {
        Some((self.attachments_dir.clone()?, self.attachments_dir_id?))
    }

    /// The stored file of the attachment that is the file `file`.
    pub fn attachment_path_of(&self, file: FileId) -> Option<PathBuf> {
        let a = self.attachments.by_file(file)?;
        Some(self.attachments_dir.as_ref()?.join(&a.rec.file))
    }

    /// Hands over the read `read_check_wanted` asked to check, for the next hook.
    pub fn set_hook_read(&mut self, read: Option<ReadCheck>) {
        self.hook_read = read;
    }

    /// A read checked here, when none was handed over (blocking: only where nothing else
    /// waits on the lock).
    fn check_read_here(&self, given: &str, cwd: Option<&str>) -> Option<ReadCheck> {
        let (dir, dir_id) = self.read_check_dir()?;
        let mut check = ReadCheck::new(given, cwd, &dir, dir_id);
        check.stored = check
            .target
            .and_then(|t| self.attachment_path_of(t.id))
            .and_then(|p| attach::lstat(&p));
        Some(check)
    }

    /// Whether a `PreToolUse` of session `sid` that reads a file is allowed (Claude reading
    /// one of the session's attachments, intact: its stored path) or denied (another
    /// attachment, anything else in the attachments directory, or a path that may be one
    /// and can't be looked up). Files are told apart by identity (device and inode), not by
    /// how the path spells them. `None`: not denrei's to decide.
    pub(super) fn attachment_read(
        &mut self,
        agent: Agent,
        sid: &str,
        input: &Value,
    ) -> Option<Result<PathBuf, &'static str>> {
        let (given, cwd) = Self::read_check_wanted("PreToolUse", input)?;
        let check = match self.hook_read.take() {
            Some(c) if c.given == given => c,
            _ => self.check_read_here(&given, cwd.as_deref())?,
        };
        let dir = self.attachments_dir.clone()?;
        // Its reads may be allowed by Claude Code without asking: a file that couldn't be
        // looked up in time isn't read, whatever the session's launch is now (ended by rc off
        // while the check ran, say).
        if check.late {
            return Some(Err(READ_UNCHECKED));
        }
        if let (Some(t), Some(use_id)) = (check.target, s_str(input, "tool_use_id")) {
            self.remember_pre_read(sid, use_id, t);
        }
        let Some(target) = check.target else {
            return (check.under_dir || check.by_id).then_some(Err(READ_DENIED));
        };
        if let Some(a) = self.attachments.by_file(target.id) {
            let own = a.rec.state == "ready" && a.rec.session_id.as_deref() == Some(sid);
            // Still the file stored under its name, with no other name.
            let intact = check.stored.is_some_and(|s| {
                s.regular && s.id == target.id && s.size == a.rec.bytes && s.nlink == 1
            });
            return match (own && intact, agent) {
                (true, Agent::Claude) => Some(Ok(dir.join(&a.rec.file))),
                (true, Agent::Codex) => None,
                (false, _) => Some(Err(READ_DENIED)),
            };
        }
        check.under_dir.then_some(Err(READ_DENIED))
    }

    /// The file a tool of session `sid` is about to read, for its `PostToolUse`.
    fn remember_pre_read(&mut self, sid: &str, use_id: &str, file: FileStat) {
        const KEPT: usize = 256;
        self.pre_reads
            .retain(|(s, u, _)| !(s == sid && u == use_id));
        if self.pre_reads.len() >= KEPT {
            self.pre_reads.pop_front();
        }
        self.pre_reads
            .push_back((sid.to_owned(), use_id.to_owned(), file));
    }

    fn take_pre_read(&mut self, sid: &str, use_id: Option<&str>) -> Option<FileStat> {
        let use_id = use_id?;
        let pos = self
            .pre_reads
            .iter()
            .position(|(s, u, _)| s == sid && u == use_id)?;
        self.pre_reads.remove(pos).map(|(_, _, f)| f)
    }

    // ---------------------------------------------------------------- the agents' images

    /// A `PostToolUse` of a connected session that may show an image: where it comes from.
    pub fn image_wanted(
        &mut self,
        agent: Agent,
        event: &str,
        input: &Value,
    ) -> Option<ImageSource> {
        if event != "PostToolUse" || self.attachments_dir.is_none() {
            return None;
        }
        let sid = session_key(agent, input)?;
        let tool_input = input.get("tool_input");
        let file = match s_str(input, "tool_name") {
            Some("Read") => tool_input
                .and_then(|t| s_str(t, "file_path"))
                .filter(|p| attach::looks_like_image(p)),
            Some("view_image") => tool_input.and_then(|t| s_str(t, "path")),
            _ => None,
        };
        let expect = match file {
            Some(_) => self.take_pre_read(&sid, s_str(input, "tool_use_id")),
            None => None,
        };
        if !self.rc_is_on(&sid) {
            return None;
        }
        let inline = s_str(input, "denrei_image").map(str::to_owned);
        match file {
            Some(path) => Some(ImageSource::File {
                path: path.to_owned(),
                cwd: s_str(input, "cwd").map(str::to_owned),
                inline,
                expect,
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
            .map(|(id, _, _)| format!("{id}.jpg"))
    }

    /// The image of the `PostToolUse` being handled for session `sid`, as stored.
    pub(super) fn hook_image_ref(&mut self, sid: &str) -> Option<AttachmentRef> {
        let read = self.hook_image.as_ref()?;
        // One of denrei's attachments: the session's own is shown as it is; another, never.
        if let Some(file) = read.file
            && let Some(a) = self.attachments.by_file(file)
        {
            let own = a.rec.state == "ready" && a.rec.session_id.as_deref() == Some(sid);
            let aid = a.rec.id.clone();
            return if own {
                self.show_attachments(&[aid]).pop()
            } else {
                None
            };
        }
        let (_, made, _) = read.made.as_ref()?;
        let (source, bytes) = (made.source_sha256.clone(), made.jpeg.len() as u64);
        // The same content again: the same image.
        let mut count = 0;
        for a in self.attachments.of_session(sid) {
            if a.rec.kind != "agent" {
                continue;
            }
            if a.rec.source_sha256.as_deref() == Some(source.as_str()) {
                return Some(Self::attachment_ref(&a.rec));
            }
            count += 1;
        }
        if count >= attach::AGENT_PER_SESSION
            || self.attachments.session_bytes(sid) + bytes > attach::SESSION_BYTES
            || self.attachments.total_bytes() + bytes > attach::HOST_BYTES
        {
            return None;
        }
        let (aid, made, file) = self.hook_image.as_mut()?.made.take()?;
        if self.attachments.contains_key(&aid) {
            self.hook_image.as_mut()?.made = Some((aid, made, file));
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
            bytes,
            sha256: attach::sha256_hex(&made.jpeg),
            received: bytes,
            state: "ready".into(),
            width: Some(made.width),
            height: Some(made.height),
            thumb: made.thumb.clone(),
            source_sha256: Some(made.source_sha256.clone()),
            created_at: now,
            touched_at: now,
            shown: true,
            seconds: None,
            sheets: Vec::new(),
        };
        let r = Self::attachment_ref(&rec);
        self.attachments.insert(Attachment {
            rec,
            busy: None,
            file_id: Some(file),
        });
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
            return Err(CommandResult::err(
                id,
                "bad_request",
                Text::plain("not vocab.get"),
            ));
        };
        match (sid, path) {
            (Some(sid), None) => {
                let s = self
                    .sessions
                    .get(sid)
                    .ok_or_else(|| CommandResult::err(id, "no_session", Text::unknown_session()))?;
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
                Text::plain("name a session (s) or a path"),
            )),
        }
    }

    // ---------------------------------------------------------------- retention

    /// Forgets attachments past their time (docs/spec/02-agent-adapters.md#attachments):
    /// returns their files, to remove off the lock.
    pub(super) fn purge_attachments(&mut self, now: i64) -> Vec<String> {
        // Work off the lock that never reported is given up; whatever it reports later
        // changes nothing.
        let stuck: Vec<String> = self
            .attachments
            .values()
            .filter(|a| a.busy.is_some_and(|b| now - b.since > attach::STUCK_MS))
            .map(|a| a.rec.id.clone())
            .collect();
        for aid in stuck {
            tracing::warn!(attachment = %aid, "work on an upload never reported; given up");
            self.attachments.update(&aid, |a| a.busy = None);
        }
        let listed: HashSet<&String> = self
            .attachments
            .values()
            .flat_map(|a| &a.rec.sheets)
            .collect();
        let gone: Vec<String> = self
            .attachments
            .values()
            .filter(|a| a.busy.is_none())
            // Sheets go with their video.
            .filter(|a| a.rec.kind != "sheet" || !listed.contains(&a.rec.id))
            .filter(|a| {
                let r = &a.rec;
                let idle = now - r.touched_at > attach::UNUSED_MS;
                let launch_over = |l: &str| {
                    self.launches.get(l).is_none_or(|l| {
                        !matches!(
                            l.rec.state,
                            denrei_proto::LaunchState::Starting | denrei_proto::LaunchState::Bound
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
            files.extend(self.forget_attachment(&aid));
        }
        files
    }
}
