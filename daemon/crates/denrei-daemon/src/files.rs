//! The pages and images on the Mac that a reply names, which a device can open
//! (docs/spec/05-protocol.md#files-a-reply-names): finding them in the text, and reading them.

use std::collections::{HashSet, VecDeque};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, mpsc};
use std::time::Duration;

use denrei_proto::FileRef;
use regex::Regex;
use serde_json::Value;

/// The largest file a device can open.
pub const MAX_BYTES: u64 = 20 * 1024 * 1024;
/// The most files of one reply.
pub const MAX_PER_REPLY: usize = 6;
/// The most names of one reply looked for on the disk.
const MAX_NAMES: usize = 60;
/// The paths kept of what a session's tools were called with.
const MAX_RECENT: usize = 60;
const MAX_PATH: usize = 1024;
/// How long reading a part of one may take (macOS may ask at the Mac whether Denrei may read a
/// folder, and holds the read until somebody answers).
pub const READ_TIME: Duration = Duration::from_secs(15);
/// How long the files of a reply are looked for: the reply waits for it, and all sessions with it.
const LOOK_TIME: Duration = Duration::from_millis(500);
/// The most looks that may still be waiting for a disk when another one starts.
const MAX_LATE: usize = 2;

const EXTENSIONS: &str = "html?|svg|png|jpe?g|gif|webp|heic";

/// The type of a page or an image, by its file name; `None` for any other file.
pub fn mime_of(path: &Path) -> Option<&'static str> {
    Some(match extension(path)?.as_str() {
        "html" | "htm" => "text/html",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        _ => return None,
    })
}

/// The type of a file a page may need to look right: images, styles, scripts, fonts, sound and
/// video. Not data, nor other pages.
fn asset_mime(path: &Path) -> Option<&'static str> {
    Some(match extension(path)?.as_str() {
        "html" | "htm" => return None,
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        _ => return mime_of(path),
    })
}

fn extension(path: &Path) -> Option<String> {
    Some(path.extension()?.to_str()?.to_ascii_lowercase())
}

/// The names in a text that may be of a page or an image, as written, in the order they come:
/// the targets of links, what is set as code, and words with the ending of one.
fn names(text: &str) -> Vec<String> {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\]\(\s*(?:<([^<>\n]+)>|([^)\s]+))[^)\n]*\)"#).unwrap());
    static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`([^`\n]+)`").unwrap());
    // Japanese is written without spaces, so its marks end a word too.
    static WORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"(?i)[^\s`<>"'|*()\[\]{{}},;:、。，！？「」『』（）【】]+\.(?:{EXTENSIONS})\b"#
        ))
        .unwrap()
    });
    // ...and one without any may have its words right before a path.
    static PLAIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)[A-Za-z0-9_~./@%+=-]+\.(?:{EXTENSIONS})(?-u:\b)"
        ))
        .unwrap()
    });
    // An address on the web holds no name of a file here.
    static WEB: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)([a-z][a-z0-9+.-]*)://[^\s<>"'`|()\[\]{}、。，！？「」『』（）【】]*"#)
            .unwrap()
    });
    let web: Vec<_> = WEB
        .captures_iter(text)
        .filter(|c| !c[1].eq_ignore_ascii_case("file"))
        .filter_map(|c| c.get(0).map(|m| m.range()))
        .collect();
    let on_web = |m: &regex::Match| {
        let next = web.partition_point(|w| w.end <= m.start());
        web.get(next).is_some_and(|w| w.start < m.end())
    };
    let mut found: Vec<(usize, String)> = Vec::new();
    for c in LINK.captures_iter(text) {
        let Some(m) = c.get(1).or_else(|| c.get(2)) else {
            continue;
        };
        let target = m.as_str();
        let target = match target.strip_prefix("file://") {
            Some(path) => path.strip_prefix("localhost").unwrap_or(path),
            None if target.contains("://") => continue,
            None => target,
        };
        let target = target.split(['#', '?']).next().unwrap_or_default();
        if let Ok(t) = percent_encoding::percent_decode_str(target).decode_utf8() {
            found.push((m.start(), t.into_owned()));
        }
        found.push((m.start(), target.to_owned()));
    }
    let code = CODE.captures_iter(text).filter_map(|c| c.get(1));
    let words = WORD.find_iter(text).chain(PLAIN.find_iter(text));
    for m in code.chain(words).filter(|m| !on_web(m)) {
        found.push((m.start(), m.as_str().trim().to_owned()));
    }
    found.sort_by_key(|(at, _)| *at);
    let mut seen = HashSet::new();
    found
        .into_iter()
        .map(|(_, n)| without_line(&n).to_owned())
        .filter(|n| n.len() <= MAX_PATH && mime_of(Path::new(n)).is_some())
        .filter(|n| seen.insert(n.clone()))
        .take(MAX_NAMES)
        .collect()
}

/// `name` without the line and column agents put after a file's name (`a.html:12:3`).
fn without_line(name: &str) -> &str {
    name.trim_end_matches(|c: char| c.is_ascii_digit() || c == ':')
        .get(..)
        .filter(|cut| name[cut.len()..].starts_with(':'))
        .unwrap_or(name)
}

/// The paths of pages and images that a session's tools were called with, the latest last: a
/// reply often gives only the name of a file it made in another directory.
#[derive(Debug, Default)]
pub struct Recent(VecDeque<PathBuf>);

impl Recent {
    /// Notes the paths in the input of a tool.
    pub fn note(&mut self, input: &Value, cwd: Option<&str>) {
        let Value::Object(input) = input else { return };
        for key in ["file_path", "path", "command", "cmd"] {
            let Some(text) = input.get(key).and_then(Value::as_str) else {
                continue;
            };
            let written = if key.ends_with("path") && mime_of(Path::new(text)).is_some() {
                vec![text.to_owned()]
            } else {
                names(text)
            };
            for name in written {
                let Some(path) = absolute(&name, cwd) else {
                    continue;
                };
                self.0.retain(|p| *p != path);
                self.0.push_back(path);
                if self.0.len() > MAX_RECENT {
                    self.0.pop_front();
                }
            }
        }
    }

    /// Those whose path ends with `name`, the latest first.
    fn named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a PathBuf> {
        let relative = !name.starts_with(['/', '~']);
        self.0
            .iter()
            .rev()
            .filter(move |p| relative && p.ends_with(name.trim_start_matches("./")))
    }
}

/// `name` made absolute against `cwd` or the home directory, `.` and `..` taken away.
fn absolute(name: &str, cwd: Option<&str>) -> Option<PathBuf> {
    let path = match name.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None if name.starts_with('/') => PathBuf::from(name),
        None => Path::new(cwd?).join(name),
    };
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    Some(out)
}

/// Whether looking at `path` may wait on a server: a network directory, mounted when it is
/// looked at, or a volume that the session doesn't work on.
fn may_hang(path: &Path, cwd: Option<&str>) -> bool {
    let parts = |p: &Path| {
        p.components()
            .take(3)
            .map(|c| c.as_os_str().to_owned())
            .collect::<Vec<_>>()
    };
    let start = parts(path);
    match start.get(1).and_then(|p| p.to_str()) {
        Some("net" | "home" | "Network") => true,
        Some("Volumes") => cwd.is_none_or(|c| parts(Path::new(c)) != start),
        _ => false,
    }
}

/// Looks for the files of replies, for a short time only: a link may lead to a server that doesn't
/// answer, and macOS may hold a look until somebody at the Mac answers it.
#[derive(Debug, Default)]
pub struct Finder(Arc<AtomicUsize>);

impl Finder {
    /// The pages and images on the disk that `text` names, in the order it names them, but none in
    /// `except` (Denrei's own copies of images). None at all when looking takes too long.
    pub fn named(
        &self,
        text: &str,
        cwd: Option<&str>,
        recent: &Recent,
        except: Option<&Path>,
    ) -> Vec<FileRef> {
        let names = candidates(text, cwd, recent, except);
        if names.is_empty() {
            return Vec::new();
        }
        self.in_time(LOOK_TIME, move || there(&names))
            .unwrap_or_default()
    }

    /// Runs `look` on a thread of its own; `None` when it takes longer than `time`, or when
    /// earlier ones that did still wait.
    fn in_time<T: Send + 'static>(
        &self,
        time: Duration,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        struct Running(Arc<AtomicUsize>);
        impl Drop for Running {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        if self.0.fetch_add(1, Ordering::SeqCst) >= MAX_LATE {
            self.0.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        let running = Running(self.0.clone());
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("files".into())
            .spawn(move || {
                let out = look();
                drop(running);
                let _ = tx.send(out);
            })
            .ok()?;
        rx.recv_timeout(time).ok()
    }
}

/// Where each name in `text` may be, the likeliest first.
fn candidates(
    text: &str,
    cwd: Option<&str>,
    recent: &Recent,
    except: Option<&Path>,
) -> Vec<Vec<PathBuf>> {
    let may_look = |p: &PathBuf| !may_hang(p, cwd) && except.is_none_or(|dir| !p.starts_with(dir));
    names(text)
        .iter()
        .map(|name| {
            absolute(name, cwd)
                .into_iter()
                .chain(recent.named(name).cloned())
                .filter(may_look)
                .collect()
        })
        .collect()
}

/// The first of each of `names` that is there, each file once.
fn there(names: &[Vec<PathBuf>]) -> Vec<FileRef> {
    let mut out: Vec<FileRef> = Vec::new();
    let look = |path: &PathBuf| -> Option<FileRef> {
        let meta = std::fs::metadata(path).ok()?;
        (meta.is_file() && (1..=MAX_BYTES).contains(&meta.len())).then_some(())?;
        Some(FileRef {
            path: path.to_str()?.to_owned(),
            mime: mime_of(path)?.to_owned(),
            bytes: meta.len(),
        })
    };
    for file in names.iter().filter_map(|paths| paths.iter().find_map(look)) {
        if out.iter().all(|f| f.path != file.path) {
            out.push(file);
            if out.len() == MAX_PER_REPLY {
                break;
            }
        }
    }
    out
}

/// Part of a file, as read.
#[derive(Debug, PartialEq)]
pub struct Part {
    pub mime: &'static str,
    pub bytes: u64,
    /// Changes when the file does: parts with another one are of another file.
    pub version: String,
    pub data: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub enum ReadError {
    /// Not there (any more), or not a file a device may open.
    NotFound,
    TooLarge,
    /// Past the end.
    BadOffset,
}

/// Up to `max` bytes from `offset` of `path`, a file a reply names; with `asset`, of the file at
/// that path from the directory of `path`, a page, which must be in it, links followed.
pub fn read(path: &Path, asset: Option<&str>, offset: u64, max: usize) -> Result<Part, ReadError> {
    let not_found = |_| ReadError::NotFound;
    // Looked up once: what is there at the end is in the directory that the page is in.
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(ReadError::NotFound);
    };
    let dir = dir.canonicalize().map_err(not_found)?;
    let real = dir.join(name).canonicalize().map_err(not_found)?;
    let (real, mime) = match asset {
        None => {
            let mime = mime_of(&real).ok_or(ReadError::NotFound)?;
            (real, mime)
        }
        Some(asset) => {
            // As named and as it is there: a link may lead elsewhere.
            if mime_of(&real) != Some("text/html")
                || asset.len() > MAX_PATH
                || !visible(Path::new(asset))
            {
                return Err(ReadError::NotFound);
            }
            let file = dir.join(asset).canonicalize().map_err(not_found)?;
            let within = file.strip_prefix(&dir).map_err(|_| ReadError::NotFound)?;
            if !visible(within) {
                return Err(ReadError::NotFound);
            }
            let mime = asset_mime(&file).ok_or(ReadError::NotFound)?;
            (file, mime)
        }
    };
    let mut file = open(&real).map_err(not_found)?;
    let meta = file.metadata().map_err(not_found)?;
    if !meta.is_file() {
        return Err(ReadError::NotFound);
    }
    let bytes = meta.len();
    if bytes > MAX_BYTES {
        return Err(ReadError::TooLarge);
    }
    if offset > 0 && offset >= bytes {
        return Err(ReadError::BadOffset);
    }
    file.seek(SeekFrom::Start(offset)).map_err(not_found)?;
    let want = (bytes - offset).min(max as u64);
    let mut data = Vec::with_capacity(want as usize);
    file.take(want).read_to_end(&mut data).map_err(not_found)?;
    Ok(Part {
        mime,
        bytes,
        version: format!(
            "{}-{}-{}-{bytes}",
            meta.ino(),
            meta.mtime(),
            meta.mtime_nsec()
        ),
        data,
    })
}

/// Opens `real`, which has no links in it when it was looked at: one put there since is refused, in
/// its directories too.
fn open(real: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(target_vendor = "apple")]
    const NO_LINKS: libc::c_int = libc::O_NOFOLLOW_ANY;
    #[cfg(not(target_vendor = "apple"))]
    const NO_LINKS: libc::c_int = libc::O_NOFOLLOW;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(NO_LINKS | libc::O_NONBLOCK)
        .open(real)
}

/// Whether `path` goes only down, through nothing hidden.
fn visible(path: &Path) -> bool {
    path.components().next().is_some()
        && path.components().all(|c| match c {
            Component::Normal(name) => name.to_str().is_some_and(|n| !n.starts_with('.')),
            Component::CurDir => true,
            _ => false,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dir() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().canonicalize().unwrap();
        for (name, text) in [
            ("reports/november.html", "<p>hi"),
            ("reports/style.css", "p{}"),
            ("reports/img/a b.png", "png"),
            ("reports/data.json", "{}"),
            ("reports/other.html", "x"),
            ("reports/.secret/key.png", "k"),
            ("empty.html", ""),
            ("outside.png", "o"),
            ("日本 語.html", "j"),
        ] {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        (t, dir)
    }

    fn found(text: &str, dir: &Path, recent: &Recent) -> Vec<String> {
        Finder::default()
            .named(text, dir.to_str(), recent, None)
            .into_iter()
            .map(|f| {
                let path = Path::new(&f.path).strip_prefix(dir).unwrap();
                path.to_str().unwrap().to_owned()
            })
            .collect()
    }

    #[test]
    fn a_reply_names_its_files_in_every_way() {
        let (_t, dir) = dir();
        let none = Recent::default();
        let at = dir.display();
        for text in [
            "Made `reports/november.html`.".to_owned(),
            "Made reports/november.html.".to_owned(),
            "レポートを`reports/november.html`に作りました。".to_owned(),
            "レポートをreports/november.htmlに作りました。".to_owned(),
            format!("レポートは{at}/reports/november.htmlです"),
            format!("[the report]({at}/reports/november.html)"),
            format!("[the report](<{at}/reports/november.html>)"),
            format!("[the report](file://{at}/reports/november.html#top \"x\")"),
            "See ./reports/../reports/november.html:12".to_owned(),
            "```sh\nopen reports/november.html\n```".to_owned(),
            "**reports/november.html** (`reports/november.html`)".to_owned(),
        ] {
            assert_eq!(
                found(&text, &dir, &none),
                ["reports/november.html"],
                "{text}"
            );
        }
        assert_eq!(
            found(
                "`reports/img/a b.png` and [j](%E6%97%A5%E6%9C%AC%20%E8%AA%9E.html)",
                &dir,
                &none
            ),
            ["reports/img/a b.png", "日本 語.html"]
        );
        // Not there, empty, another type, a directory, or on the web.
        for text in [
            "`gone.html`",
            "`empty.html`",
            "`reports/data.json`",
            "`reports`",
            "https://example.com/outside.png",
            "[x](https://example.com/outside.png)",
            "outside.pngx",
        ] {
            assert!(found(text, &dir, &none).is_empty(), "{text}");
        }
    }

    #[test]
    fn a_bare_name_is_found_where_a_tool_worked() {
        let (_t, dir) = dir();
        let mut recent = Recent::default();
        assert!(found("Made `november.html`.", &dir, &recent).is_empty());
        recent.note(
            &json!({"command": "python3 make.py > reports/november.html"}),
            dir.to_str(),
        );
        assert_eq!(
            found("Made `november.html`.", &dir, &recent),
            ["reports/november.html"]
        );
        // Only whole names.
        assert!(found("Made `ember.html`.", &dir, &recent).is_empty());
        for i in 0..200 {
            recent.note(&json!({"file_path": format!("{i}.html")}), dir.to_str());
        }
        assert_eq!(recent.0.len(), MAX_RECENT);
    }

    #[test]
    fn a_reply_shows_only_so_many_and_none_of_denreis_own() {
        let (_t, dir) = dir();
        let mut text = String::new();
        for i in 0..10 {
            std::fs::write(dir.join(format!("{i}.png")), "x").unwrap();
            text += &format!("- `{i}.png`\n");
        }
        assert_eq!(found(&text, &dir, &Recent::default()).len(), MAX_PER_REPLY);
        assert!(
            Finder::default()
                .named(&text, dir.to_str(), &Recent::default(), Some(&dir))
                .is_empty()
        );
    }

    #[test]
    fn nothing_that_may_hang_is_looked_at() {
        assert!(may_hang(Path::new("/net/server/a.html"), None));
        assert!(may_hang(
            Path::new("/Volumes/share/a.html"),
            Some("/Users/me")
        ));
        assert!(!may_hang(
            Path::new("/Volumes/disk/a.html"),
            Some("/Volumes/disk/src")
        ));
        assert!(!may_hang(Path::new("/Users/me/a.html"), Some("/Users/me")));
    }

    #[test]
    fn an_address_on_the_web_names_no_file() {
        for text in [
            "[x](https://example.com/a.png)",
            "https://example.com/a.png",
            "`https://example.com/a.png`",
            "見てhttps://example.com/Volumes/share/a.png。",
            "https://example.com/日本/a.png",
            "http://localhost:8080/a.html?b=c.html#d.html",
        ] {
            assert!(names(text).is_empty(), "{text}: {:?}", names(text));
        }
        assert_eq!(names("https://example.com/。a.html"), ["a.html"]);
        assert_eq!(names("[https://example.com](a.html)"), ["a.html"]);
        assert_eq!(names("file:///tmp/a.html"), ["///tmp/a.html"]);
    }

    #[test]
    fn a_long_text_takes_no_longer_than_its_length() {
        for part in [
            "](<a.png)",
            "](a.png ",
            "](<a.png> ",
            "`a.png",
            "a://",
            "a.png-",
        ] {
            let start = std::time::Instant::now();
            names(&part.repeat(64 * 1024 / part.len()));
            let took = start.elapsed();
            assert!(took < Duration::from_secs(2), "{part}: {took:?}");
        }
    }

    #[test]
    fn a_look_that_hangs_is_left_behind() {
        let finder = Finder::default();
        let short = Duration::from_millis(20);
        let long = Duration::from_secs(20);
        let hang = || {
            let (go, wait) = mpsc::channel::<()>();
            assert_eq!(finder.in_time(short, move || wait.recv().is_ok()), None);
            go
        };
        let first = hang();
        assert_eq!(finder.in_time(long, || 1), Some(1));
        let second = hang();
        // No more wait than that.
        assert_eq!(finder.in_time(long, || 1), None);
        drop(first);
        while finder.0.load(Ordering::SeqCst) > 1 {
            std::thread::sleep(short);
        }
        assert_eq!(finder.in_time(long, || 1), Some(1));
        drop(second);
    }

    #[test]
    fn a_file_is_read_in_parts() {
        let (_t, dir) = dir();
        let page = dir.join("reports/november.html");
        let first = read(&page, None, 0, 4).unwrap();
        assert_eq!(
            (first.mime, first.bytes, first.data.as_slice()),
            ("text/html", 5, &b"<p>h"[..])
        );
        let rest = read(&page, None, 4, 4).unwrap();
        assert_eq!(
            (rest.data.as_slice(), &rest.version),
            (&b"i"[..], &first.version)
        );
        assert_eq!(read(&page, None, 5, 4), Err(ReadError::BadOffset));
        std::fs::write(&page, "<p>changed").unwrap();
        assert_ne!(read(&page, None, 0, 4).unwrap().version, first.version);
        assert_eq!(read(&dir.join("empty.html"), None, 0, 4).unwrap().data, b"");
        std::fs::File::create(dir.join("big.png"))
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert_eq!(
            read(&dir.join("big.png"), None, 0, 4),
            Err(ReadError::TooLarge)
        );
    }

    #[test]
    fn a_page_gets_only_what_it_needs_from_its_directory() {
        let (_t, dir) = dir();
        let page = dir.join("reports/november.html");
        let get = |asset: &str| read(&page, Some(asset), 0, 100).map(|p| (p.mime, p.data));
        assert_eq!(get("style.css"), Ok(("text/css", b"p{}".to_vec())));
        assert_eq!(get("img/a b.png"), Ok(("image/png", b"png".to_vec())));
        std::os::unix::fs::symlink(dir.join("outside.png"), dir.join("reports/link.png")).unwrap();
        std::os::unix::fs::symlink(
            dir.join("reports/.secret/key.png"),
            dir.join("reports/key.png"),
        )
        .unwrap();
        std::os::unix::fs::symlink(dir.join("reports/data.json"), dir.join("reports/data.png"))
            .unwrap();
        for asset in [
            "../outside.png",
            "img/../../outside.png",
            "/etc/hosts",
            "link.png",
            "key.png",
            "data.png",
            ".secret/key.png",
            "data.json",
            "other.html",
            "img",
            "",
            "gone.css",
        ] {
            assert_eq!(get(asset), Err(ReadError::NotFound), "{asset}");
        }
        // A directory that became a link after it was looked at.
        assert!(open(&dir.join("reports/img/a b.png")).is_ok());
        std::os::unix::fs::symlink(dir.join("reports"), dir.join("moved")).unwrap();
        assert!(open(&dir.join("moved/style.css")).is_err());
        // An image has nothing of its own.
        assert_eq!(
            read(&dir.join("outside.png"), Some("reports/style.css"), 0, 9),
            Err(ReadError::NotFound)
        );
        // A name of a page that leads to something else.
        std::os::unix::fs::symlink(dir.join("reports/data.json"), dir.join("x.html")).unwrap();
        assert_eq!(
            read(&dir.join("x.html"), None, 0, 9),
            Err(ReadError::NotFound)
        );
    }
}
