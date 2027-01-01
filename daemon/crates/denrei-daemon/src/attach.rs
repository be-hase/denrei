//! Attachments on disk (docs/spec/02-agent-adapters.md#attachments): uploads written chunk by
//! chunk, then checked and given a preview, and the images the agents read, stored as JPEG
//! copies. Everything here is blocking file and image work: call it off the engine lock.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The largest upload: an image, and a video.
pub const MAX_UPLOAD: u64 = 10 * 1024 * 1024;
pub const MAX_VIDEO: u64 = 50 * 1024 * 1024;
/// The type of a video.
pub const VIDEO: &str = "video/mp4";
/// The most data in one `attach.chunk` or `attach.get`.
pub const MAX_CHUNK: usize = 128 * 1024;
/// The largest side of an image, in pixels.
pub const MAX_SIDE: u32 = 8192;
/// Attachments in one instruction.
pub const MAX_PER_MESSAGE: usize = 6;
/// Per device: uploads in progress, or ended and not used, and their bytes together.
pub const DEVICE_UNUSED: usize = 12;
pub const DEVICE_BYTES: u64 = 64 * 1024 * 1024;
/// The bytes a session's attachments may hold together, and all attachments on the host.
pub const SESSION_BYTES: u64 = 256 * 1024 * 1024;
pub const HOST_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// An operation on an upload off the lock (a chunk written, the upload checked) that hasn't
/// reported after this long is given up: the upload can be written or ended again.
pub const STUCK_MS: i64 = 120 * 1000;
/// An upload not used for this long is deleted, and so are the attachments of a launch that
/// ended without a session.
pub const UNUSED_MS: i64 = 3600 * 1000;
/// Every attachment is deleted this long after it was stored, at the latest.
pub const KEEP_MS: i64 = 30 * 24 * 3600 * 1000;
/// Agent images: the largest file read, the long edge and size of the copy, and how many a
/// session keeps.
pub const AGENT_MAX_SOURCE: u64 = 32 * 1024 * 1024;
pub const AGENT_LONG_EDGE: u32 = 1024;
pub const AGENT_MAX_BYTES: usize = 1024 * 1024;
pub const AGENT_PER_SESSION: usize = 200;
/// How long reading and converting an agent image may take, and checking an upload.
pub const AGENT_TIME: Duration = Duration::from_secs(5);
pub const UPLOAD_TIME: Duration = Duration::from_secs(10);
/// The same for a video: more than `denrei-video` takes at the most, less than a device waits.
pub const VIDEO_TIME: Duration = Duration::from_secs(25);
/// Previews: long edge, and the most base64 text.
pub const THUMB_EDGE: u32 = 256;
pub const THUMB_MAX: usize = 16 * 1024;
/// How much a decoder may hold at once.
const MAX_ALLOC: u64 = 300 * 1024 * 1024;
/// How large a decoded image may be: 8,192 pixels square of 8-bit RGBA.
const MAX_DECODED: u64 = 8192 * 8192 * 4;

/// Which file a path leads to: its device and inode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
}

/// What is checked of a file: which one it is, its size, its links and when it changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    pub id: FileId,
    pub size: u64,
    pub nlink: u64,
    pub mtime_ns: i128,
    pub regular: bool,
}

impl FileStat {
    pub fn of(m: &std::fs::Metadata) -> Self {
        FileStat {
            id: FileId {
                dev: m.dev(),
                ino: m.ino(),
            },
            size: m.len(),
            nlink: m.nlink(),
            mtime_ns: m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128,
            regular: m.is_file(),
        }
    }
}

/// The file `path` leads to (links followed).
pub fn stat(path: &Path) -> Option<FileStat> {
    std::fs::metadata(path).ok().map(|m| FileStat::of(&m))
}

/// The file at `path` itself (a link isn't followed).
pub fn lstat(path: &Path) -> Option<FileStat> {
    std::fs::symlink_metadata(path)
        .ok()
        .map(|m| FileStat::of(&m))
}

/// `path` as the agent named it, made absolute against `cwd`.
pub fn absolute(path: &str, cwd: Option<&str>) -> Option<PathBuf> {
    let p = Path::new(path);
    if p.is_absolute() {
        Some(p.to_path_buf())
    } else {
        Some(Path::new(cwd?).join(p))
    }
}

/// Where a file read leads, checked off the lock against the attachments directory (whose
/// identity is `dir`). Files are told apart by identity, not by how a path spells them:
/// another volume prefix, other case or Unicode forms, links and `..` all lead to the same
/// device and inode.
#[derive(Debug, Clone, Default)]
pub struct ReadCheck {
    /// The path as the hook gave it.
    pub given: String,
    /// The file it leads to.
    pub target: Option<FileStat>,
    /// The path, or any of its ancestors, is the attachments directory.
    pub under_dir: bool,
    /// It names a file by its id (`/.vol/<device>/<inode>`), where ancestors say nothing.
    pub by_id: bool,
    /// The attachment file whose identity `target` has, as it is at its own name.
    pub stored: Option<FileStat>,
    /// The lookup didn't finish in time: only the path's text was checked.
    pub late: bool,
}

impl ReadCheck {
    /// Checks `given` (relative to `cwd`) against the attachments directory `dir`, which is
    /// the directory `dir_id`.
    pub fn new(given: &str, cwd: Option<&str>, dir: &Path, dir_id: FileId) -> Self {
        let mut check = Self::by_name(given, cwd, dir);
        let Some(path) = absolute(given, cwd) else {
            return check;
        };
        check.target = stat(&path);
        // Where the path is, and where it leads once links are followed.
        let in_dir = |p: &Path| {
            p.ancestors()
                .any(|a| stat(a).is_some_and(|s| s.id == dir_id))
        };
        check.under_dir = check.under_dir
            || in_dir(&path)
            || std::fs::canonicalize(&path).is_ok_and(|real| in_dir(&real));
        check
    }

    /// What the path's text alone says, nothing looked up: whether it names the attachments
    /// directory `dir` (case ignored, and the data volume's prefix), or a file by its id.
    pub fn by_name(given: &str, cwd: Option<&str>, dir: &Path) -> Self {
        let mut check = ReadCheck {
            given: given.to_owned(),
            ..ReadCheck::default()
        };
        let Some(path) = absolute(given, cwd) else {
            return check;
        };
        let text = |p: &Path| {
            let t = p.to_string_lossy().to_lowercase();
            match t.strip_prefix("/system/volumes/data/") {
                Some(rest) => format!("/{rest}"),
                None => t,
            }
        };
        let dir_text = text(dir);
        let named = text(&lexical(&path));
        check.under_dir =
            named == dir_text || named.starts_with(&format!("{}/", dir_text.trim_end_matches('/')));
        check.by_id = path
            .components()
            .find(|c| matches!(c, std::path::Component::Normal(_)))
            .and_then(|c| c.as_os_str().to_str())
            .is_some_and(|c| c.eq_ignore_ascii_case(".vol"));
        check
    }
}

/// `path` with `.` and `..` taken away by their names alone.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// A new attachment id: 16 random characters of lowercase base32 (80 bits).
pub fn new_id() -> String {
    crate::launch::random_chars(16)
}

/// Whether `id` has the form of an attachment id (and so is safe in a file name).
pub fn is_id(id: &str) -> bool {
    id.len() == 16
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

/// The file extension of an upload of type `mime`, if it is one denrei takes.
pub fn ext_of(mime: &str) -> Option<&'static str> {
    match mime {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        VIDEO => Some("mp4"),
        _ => None,
    }
}

/// Whether `sha256` is 64 lowercase hex digits.
pub fn is_sha256(sha256: &str) -> bool {
    sha256.len() == 64
        && sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(bytes))
}

/// The attachments directory, made private (`0700`) if it isn't there, resolved.
pub fn ensure_dir(dir: &Path) -> std::io::Result<PathBuf> {
    match std::fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(std::io::Error::other(
            "the attachments directory isn't a directory",
        ));
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    dir.canonicalize()
}

/// Opens one of denrei's own files: never through a link.
fn open_own(path: &Path, write: bool) -> std::io::Result<std::fs::File> {
    let f = std::fs::OpenOptions::new()
        .read(!write)
        .write(write)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(f)
}

/// Creates a new file of denrei's (`0600`), never over an existing one.
fn create_own(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// Writes `data` at `offset` of an upload's partial file (made by the first chunk, `fresh`):
/// which file it is. Nothing is ever truncated or removed here, so a write that reports too
/// late only writes again the bytes it was given, where they go.
pub fn write_chunk(
    path: &Path,
    offset: u64,
    data: &[u8],
    fresh: bool,
) -> std::io::Result<FileStat> {
    let mut f = if fresh {
        match create_own(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => open_own(path, true)?,
            Err(e) => return Err(e),
        }
    } else {
        open_own(path, true)?
    };
    let stat = FileStat::of(&f.metadata()?);
    if stat.nlink != 1 {
        return Err(std::io::Error::other("the partial file has another name"));
    }
    f.seek(SeekFrom::Start(offset))?;
    f.write_all(data)?;
    // On disk before `received` says so.
    f.sync_data()?;
    if fresh {
        sync_dir(path)?;
    }
    Ok(stat)
}

/// Makes a new or renamed entry of `path`'s directory durable.
fn sync_dir(path: &Path) -> std::io::Result<()> {
    match path.parent() {
        Some(dir) => std::fs::File::open(dir)?.sync_all(),
        None => Ok(()),
    }
}

/// Writes a new file of denrei's with `bytes`, durably; what it is.
pub fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<FileStat> {
    let mut f = create_own(path)?;
    let written = (|| {
        f.write_all(bytes)?;
        f.sync_data()?;
        sync_dir(path)?;
        Ok(FileStat::of(&f.metadata()?))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written
}

/// Up to `max` bytes of one of denrei's files from `offset`.
pub fn read_chunk(path: &Path, offset: u64, max: usize) -> std::io::Result<Vec<u8>> {
    let mut f = open_own(path, false)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::with_capacity(max.min(1 << 20));
    f.take(max as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

/// An upload's size and preview.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked {
    pub width: u32,
    pub height: u32,
    pub thumb: Option<String>,
    /// The ended file.
    pub file: Option<FileStat>,
    /// A video: how long it is, and its stills.
    pub seconds: Option<u32>,
    pub sheets: Vec<Sheet>,
}

/// Stills of a video, written next to it under an id of their own.
#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    pub id: String,
    pub bytes: u64,
    pub sha256: String,
    pub width: u32,
    pub height: u32,
    pub thumb: Option<String>,
    pub file: FileStat,
}

/// The file of the image `id` that the daemon made.
pub fn made_name(id: &str) -> String {
    format!("{id}.jpg")
}

#[derive(Debug)]
pub enum EndError {
    /// Its SHA-256 isn't the one declared.
    Checksum,
    /// Not an image or a video of the declared type, or too large.
    BadImage,
    Io(std::io::Error),
    /// Not checked now (too much image work waiting).
    NotRun,
}

/// Checks an upload whose bytes are all in `part`: its size, SHA-256 and image type. If it is
/// good, and `current` says this end is still the upload's, it moves to `done` and its size
/// and preview are returned (`NotRun` if it isn't current any more). A failed check leaves
/// the partial file: the caller removes it once the upload is dropped.
///
/// `tmp` is a name of this end alone for the link made on the way, so an end that runs late
/// never meets another's.
pub fn finish_upload(
    part: &Path,
    done: &Path,
    tmp: &Path,
    bytes: u64,
    sha256: &str,
    mime: &str,
    current: &dyn Fn() -> bool,
) -> Result<Checked, EndError> {
    let checked = (|| {
        let mut f = open_own(part, false).map_err(EndError::Io)?;
        let mut buf = Vec::with_capacity(bytes as usize);
        (&mut f)
            .take(bytes + 1)
            .read_to_end(&mut buf)
            .map_err(EndError::Io)?;
        if buf.len() as u64 != bytes || sha256_hex(&buf) != sha256 {
            return Err(EndError::Checksum);
        }
        let format = match mime {
            "image/jpeg" => ImageFormat::Jpeg,
            "image/png" => ImageFormat::Png,
            _ => return Err(EndError::BadImage),
        };
        let img = decode(&buf, &[format]).ok_or(EndError::BadImage)?;
        Ok(Checked {
            width: img.width(),
            height: img.height(),
            thumb: thumb(&img),
            file: None,
            seconds: None,
            sheets: Vec::new(),
        })
    })();
    place(checked, part, done, tmp, current)
}

/// A hash of what is written to it.
struct Hash(Sha256);

impl std::io::Write for Hash {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The same for a video, which `tool` looks at. `tmp` ends in `.mp4`: macOS goes by it. Its stills
/// are written to the directory it is in; they go again if it isn't kept.
pub fn finish_video(
    tool: &Path,
    part: &Path,
    done: &Path,
    tmp: &Path,
    bytes: u64,
    sha256: &str,
    current: &dyn Fn() -> bool,
) -> Result<Checked, EndError> {
    let dir = done.parent().unwrap_or(Path::new("/"));
    let mut sheets = Vec::new();
    let checked = (|| {
        let mut f = open_own(part, false).map_err(EndError::Io)?;
        let mut hash = Hash(Sha256::new());
        let size = std::io::copy(&mut (&mut f).take(bytes + 1), &mut hash).map_err(EndError::Io)?;
        if size != bytes || data_encoding::HEXLOWER.encode(&hash.0.finalize()) != sha256 {
            return Err(EndError::Checksum);
        }
        drop(f);
        let _ = std::fs::remove_file(tmp);
        std::fs::hard_link(part, tmp).map_err(EndError::Io)?;
        let look = crate::video::look(tool, tmp);
        let _ = std::fs::remove_file(tmp);
        let look = look.map_err(EndError::Io)?.ok_or(EndError::BadImage)?;
        let jpeg = [ImageFormat::Jpeg];
        let first = decode(&look.first, &jpeg).ok_or(EndError::BadImage)?;
        for bytes in &look.sheets {
            let img = decode(bytes, &jpeg).ok_or(EndError::BadImage)?;
            let id = new_id();
            let file = write_new(&dir.join(made_name(&id)), bytes).map_err(EndError::Io)?;
            sheets.push(Sheet {
                id,
                bytes: bytes.len() as u64,
                sha256: sha256_hex(bytes),
                width: img.width(),
                height: img.height(),
                thumb: thumb(&img),
                file,
            });
        }
        Ok(Checked {
            width: look.width,
            height: look.height,
            thumb: thumb(&first),
            file: None,
            seconds: Some(look.seconds),
            sheets: sheets.clone(),
        })
    })();
    let placed = place(checked, part, done, tmp, current);
    // Given up meanwhile: nobody will know of the sheets.
    if placed.is_err() || !current() {
        let names: Vec<String> = sheets.iter().map(|s| made_name(&s.id)).collect();
        remove_files(dir, &names);
    }
    placed
}

/// Moves a checked upload to its own name.
fn place(
    checked: Result<Checked, EndError>,
    part: &Path,
    done: &Path,
    tmp: &Path,
    current: &dyn Fn() -> bool,
) -> Result<Checked, EndError> {
    match checked {
        Ok(_) if !current() => Err(EndError::NotRun),
        Ok(c) => {
            // A link, never a copy: the partial file is removed only once the upload is
            // recorded as ended, so a crash before that leaves it to end again. A link left
            // by such an earlier end is replaced in one step, and only once the new one is
            // made (never removed with nothing to take its place).
            match std::fs::remove_file(tmp) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(EndError::Io(e)),
                _ => {}
            }
            std::fs::hard_link(part, tmp).map_err(EndError::Io)?;
            let renamed = std::fs::rename(tmp, done);
            // Renaming a link over another of the same file leaves both.
            let _ = std::fs::remove_file(tmp);
            renamed.map_err(EndError::Io)?;
            sync_dir(done).map_err(EndError::Io)?;
            let file = lstat(done);
            Ok(Checked { file, ..c })
        }
        Err(e) => Err(e),
    }
}

/// An image the agent read, made into what denrei stores.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentImage {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub thumb: Option<String>,
    /// The SHA-256 of what it was made from.
    pub source_sha256: String,
}

/// The formats an agent image may come in.
const AGENT_FORMATS: [ImageFormat; 4] = [
    ImageFormat::Png,
    ImageFormat::Jpeg,
    ImageFormat::Gif,
    ImageFormat::WebP,
];

/// An agent image from a file the agent read: a regular file of at most `AGENT_MAX_SOURCE`
/// bytes that is still the file `seen` (same identity, size and time of change) before
/// and after it is read here.
pub fn agent_image_from_file(path: &Path, seen: &FileStat) -> Option<AgentImage> {
    let mut f = crate::util::open_regular(path.to_str()?)?;
    let same = |f: &std::fs::File| {
        f.metadata().ok().is_some_and(|m| {
            let now = FileStat::of(&m);
            (now.id, now.size, now.mtime_ns) == (seen.id, seen.size, seen.mtime_ns)
        })
    };
    if !same(&f) || seen.size > AGENT_MAX_SOURCE {
        return None;
    }
    let mut buf = Vec::new();
    (&mut f)
        .take(AGENT_MAX_SOURCE + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 != seen.size || !same(&f) {
        return None;
    }
    agent_image_from_bytes(&buf)
}

/// An agent image from an image's bytes.
pub fn agent_image_from_bytes(bytes: &[u8]) -> Option<AgentImage> {
    let img = decode(bytes, &AGENT_FORMATS)?;
    let img = if img.width().max(img.height()) > AGENT_LONG_EDGE {
        img.resize(
            AGENT_LONG_EDGE,
            AGENT_LONG_EDGE,
            image::imageops::FilterType::Triangle,
        )
    } else {
        img
    };
    let rgb = opaque(&img);
    let jpeg = [85u8, 75, 65, 50]
        .into_iter()
        .filter_map(|q| jpeg(&rgb, q))
        .find(|j| j.len() <= AGENT_MAX_BYTES)?;
    Some(AgentImage {
        jpeg,
        width: rgb.width(),
        height: rgb.height(),
        thumb: thumb(&img),
        source_sha256: sha256_hex(bytes),
    })
}

/// Decodes an image of one of `formats` (by its content), within denrei's limits, turned as
/// its orientation says.
fn decode(bytes: &[u8], formats: &[ImageFormat]) -> Option<DynamicImage> {
    let mut reader = ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if !reader.format().is_some_and(|f| formats.contains(&f)) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    // Decoding this way doesn't check the size of what it decodes to.
    if decoder.total_bytes() > MAX_DECODED {
        return None;
    }
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    (img.width() > 0 && img.height() > 0).then_some(img)
}

/// The image on white, without transparency (JPEG has none).
fn opaque(img: &DynamicImage) -> DynamicImage {
    if !img.has_alpha() {
        return DynamicImage::ImageRgb8(img.to_rgb8());
    }
    let rgba = img.to_rgba8();
    let rgb = image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y).0;
        let a = p[3] as u32;
        let mix = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
        image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])])
    });
    DynamicImage::ImageRgb8(rgb)
}

fn jpeg(img: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(img)
        .ok()?;
    Some(out)
}

/// A JPEG preview, base64: long edge at most `THUMB_EDGE`, at most `THUMB_MAX` characters.
fn thumb(img: &DynamicImage) -> Option<String> {
    let small = opaque(&img.thumbnail(THUMB_EDGE, THUMB_EDGE));
    [70u8, 55, 40, 25]
        .into_iter()
        .filter_map(|q| jpeg(&small, q))
        .map(|j| data_encoding::BASE64.encode(&j))
        .find(|b| b.len() <= THUMB_MAX)
}

/// Removes denrei's files `names` from `dir`.
pub fn remove_files(dir: &Path, names: &[String]) {
    for name in names {
        match std::fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(error = %e, file = %name, "removing an attachment failed"),
        }
    }
}

/// Removes the files in `dir` that `keep` doesn't name.
pub fn sweep(dir: &Path, keep: &HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let stray: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file() || t.is_symlink()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !keep.contains(n))
        .collect();
    if !stray.is_empty() {
        tracing::info!(
            count = stray.len(),
            "removing attachment files no attachment names"
        );
    }
    remove_files(dir, &stray);
}

/// The largest image (base64) taken from a tool's result.
pub const INLINE_MAX: usize = 6 * 1024 * 1024;

/// The first image in a tool's result, base64, at most `INLINE_MAX`: a block as MCP tools
/// (`{"type": "image", "data": …}`) or the Messages API (`{"type": "image", "source":
/// {"data": …}}`) give it.
pub fn image_block_data(v: &Value) -> Option<&str> {
    fn find(v: &Value, depth: usize) -> Option<&str> {
        if depth > 8 {
            return None;
        }
        match v {
            Value::Object(m) => {
                if m.get("type").and_then(Value::as_str) == Some("image") {
                    let data = m
                        .get("data")
                        .or_else(|| m.get("source").and_then(|s| s.get("data")))
                        .or_else(|| m.get("file").and_then(|s| s.get("base64")))
                        .and_then(Value::as_str);
                    if data.is_some() {
                        return data;
                    }
                }
                m.values().find_map(|c| find(c, depth + 1))
            }
            Value::Array(a) => a.iter().find_map(|c| find(c, depth + 1)),
            _ => None,
        }
    }
    find(v, 0).filter(|d| d.len() <= INLINE_MAX)
}

/// The bytes of an image `image_block_data` found.
pub fn decode_inline(data: &str) -> Option<Vec<u8>> {
    if data.len() > INLINE_MAX {
        return None;
    }
    data_encoding::BASE64.decode(data.as_bytes()).ok()
}

/// Whether a file name looks like an image the agents read.
pub fn looks_like_image(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    matches!(
        ext.as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp")
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A small PNG: `w` by `h`, with transparency when `alpha`.
    pub(crate) fn png(w: u32, h: u32, alpha: bool) -> Vec<u8> {
        let img = if alpha {
            DynamicImage::ImageRgba8(image::RgbaImage::from_fn(w, h, |x, y| {
                image::Rgba([(x * 7) as u8, (y * 5) as u8, 90, (x + y) as u8])
            }))
        } else {
            DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |x, y| {
                image::Rgb([(x * 3) as u8, (y * 11) as u8, 40])
            }))
        };
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn ids_and_types() {
        let id = new_id();
        assert!(is_id(&id), "{id}");
        assert!(!is_id("../etc/passwd0000"));
        assert!(!is_id("ABCDEFGHIJKLMNOP"));
        assert_eq!(ext_of("image/png"), Some("png"));
        assert_eq!(ext_of("image/heic"), None);
        assert!(is_sha256(&sha256_hex(b"x")));
        assert!(!is_sha256(&sha256_hex(b"x").to_uppercase()));
    }

    #[test]
    fn an_upload_is_checked_and_moved() {
        let dir = tempfile::tempdir().unwrap();
        let dir = ensure_dir(&dir.path().join("attachments")).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let data = png(300, 200, true);
        let sha = sha256_hex(&data);
        let part = dir.join("a.part");
        let half = data.len() / 2;
        write_chunk(&part, 0, &data[..half], true).unwrap();
        write_chunk(&part, half as u64, &data[half..], false).unwrap();
        let mode = std::fs::metadata(&part).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Another type, or another hash: refused, and the file goes.
        assert!(matches!(
            finish_upload(
                &part,
                &dir.join("a.jpg"),
                &dir.join("a.1.link"),
                data.len() as u64,
                &sha,
                "image/jpeg",
                &|| true
            ),
            Err(EndError::BadImage)
        ));
        assert!(part.exists());
        assert!(matches!(
            finish_upload(
                &part,
                &dir.join("a.png"),
                &dir.join("a.1.link"),
                data.len() as u64,
                &sha256_hex(b"no"),
                "image/png",
                &|| true
            ),
            Err(EndError::Checksum)
        ));
        // An end no longer current moves nothing.
        assert!(matches!(
            finish_upload(
                &part,
                &dir.join("a.png"),
                &dir.join("a.1.link"),
                data.len() as u64,
                &sha,
                "image/png",
                &|| false
            ),
            Err(EndError::NotRun)
        ));
        assert!(!dir.join("a.png").exists());
        // Written again from the start: nothing is lost, nothing truncated.
        write_chunk(&part, 0, &data[..10], true).unwrap();
        assert_eq!(read_chunk(&part, 0, 1 << 20).unwrap(), data);
        let c = finish_upload(
            &part,
            &dir.join("a.png"),
            &dir.join("a.2.link"),
            data.len() as u64,
            &sha,
            "image/png",
            &|| true,
        )
        .unwrap();
        assert_eq!((c.width, c.height), (300, 200));
        let thumb = data_encoding::BASE64
            .decode(c.thumb.unwrap().as_bytes())
            .unwrap();
        let t = image::load_from_memory(&thumb).unwrap();
        assert_eq!((t.width(), t.height()), (256, 171));
        // The partial file stays until the end is recorded; ended again, the same.
        assert!(part.exists());
        assert_eq!(read_chunk(&dir.join("a.png"), 0, 1 << 20).unwrap(), data);
        assert_eq!(c.file, lstat(&dir.join("a.png")));
        finish_upload(
            &part,
            &dir.join("a.png"),
            &dir.join("a.3.link"),
            data.len() as u64,
            &sha,
            "image/png",
            &|| true,
        )
        .unwrap();
        assert_eq!(read_chunk(&dir.join("a.png"), 0, 1 << 20).unwrap(), data);
        assert!(!dir.join("a.2.link").exists() && !dir.join("a.3.link").exists());
        assert_eq!(read_chunk(&dir.join("a.png"), 10, 5).unwrap(), data[10..15]);
        // Never written over, never read through a link.
        assert!(write_new(&dir.join("a.png"), b"x").is_err());
        std::os::unix::fs::symlink(dir.join("a.png"), dir.join("l.png")).unwrap();
        assert!(read_chunk(&dir.join("l.png"), 0, 10).is_err());
    }

    #[test]
    fn agent_images_are_made_small() {
        let big = png(2000, 1000, false);
        let a = agent_image_from_bytes(&big).unwrap();
        assert_eq!((a.width, a.height), (1024, 512));
        assert!(a.jpeg.len() <= AGENT_MAX_BYTES);
        assert_eq!(image::guess_format(&a.jpeg).unwrap(), ImageFormat::Jpeg);
        assert_eq!(a.source_sha256, sha256_hex(&big));
        assert!(agent_image_from_bytes(b"not an image").is_none());
        // From a tool's result.
        let block = serde_json::json!({"content": [{"type": "text", "text": "shot"},
            {"type": "image", "mimeType": "image/png",
             "data": data_encoding::BASE64.encode(&png(4, 4, false))}]});
        let data = image_block_data(&block).unwrap();
        assert_eq!(decode_inline(data).unwrap(), png(4, 4, false));
        assert!(image_block_data(&serde_json::json!({"type": "text"})).is_none());
        let big = "A".repeat(INLINE_MAX + 4);
        assert!(image_block_data(&serde_json::json!({"type": "image", "data": big})).is_none());
        assert!(looks_like_image("/a/b.PNG") && !looks_like_image("/a/b.rs"));
    }

    #[test]
    fn stray_files_are_swept() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keep.png"), b"k").unwrap();
        std::fs::write(dir.path().join("old.part"), b"o").unwrap();
        sweep(dir.path(), &HashSet::from(["keep.png".to_owned()]));
        assert!(dir.path().join("keep.png").exists());
        assert!(!dir.path().join("old.part").exists());
    }
}
