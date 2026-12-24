//! Which Codex has a thread open (docs/spec/02-agent-adapters.md#held-by-another-codex).
//!
//! A thread has one writer: the app-server that loaded it keeps
//! `$CODEX_HOME/thread-writer-locks/<thread>.lock` open, and removes it as it lets go. The
//! file alone says little: one stays behind when a Codex crashes, and the user's resident
//! app-server, which denrei shares, has them too. So the process that has the file open is
//! looked for. The files are only looked at, never opened, locked or removed. What is found is a
//! hint: Codex itself decides, as a thread is resumed.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

/// How much of the end of a rollout is read for whether a turn runs.
const TAIL: u64 = 512 * 1024;
/// How many files with no Codex found for them are looked for among every process at once: it
/// takes a tenth of a second or more each.
const MAX_WIDE: usize = 3;
/// How long such a file is taken to be left behind: a Codex that opens the thread again has the same
/// file open.
const STALE_FOR: Duration = Duration::from_secs(30);

/// A Codex other than the user's resident app-server that has a thread open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Elsewhere {
    /// The app it belongs to, by its name (`ChatGPT`). `None`: a Codex of no app (`codex
    /// exec`, an editor's), or it couldn't be told.
    pub app: Option<String>,
    /// When its process started (seconds since the epoch), if it was found.
    pub since: Option<i64>,
    /// Whether a turn runs in the thread there, as far as its rollout says.
    pub busy: Option<bool>,
}

impl Elsewhere {
    /// Whether a turn begun at `started` (seconds) may be one this process runs: one from
    /// before it started was left unfinished by another.
    pub fn may_run(&self, started: Option<i64>) -> bool {
        match (started, self.since) {
            (Some(started), Some(since)) => started >= since,
            _ => true,
        }
    }
}

/// A process that has a lock file open.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Holder {
    pid: u32,
    /// As `super::proc_start` gives it.
    start: String,
    exe: String,
}

/// Those of `threads` (each with its rollout, if known) that another Codex than the resident
/// app-server has open, for `codex` (`$CODEX_HOME`). What is found is remembered for every caller.
/// Blocking.
pub fn look(codex: &Path, threads: &[(String, Option<String>)]) -> HashMap<String, Elsewhere> {
    look_at(codex, threads).elsewhere
}

/// Who has some threads open.
#[derive(Default)]
struct Looked {
    /// Those another Codex than the resident app-server has.
    elsewhere: HashMap<String, Elsewhere>,
    /// Those the resident app-server has, or that something may have: who couldn't be told.
    here: HashSet<String>,
}

fn look_at(codex: &Path, threads: &[(String, Option<String>)]) -> Looked {
    static SHARED: LazyLock<Mutex<HashMap<PathBuf, Writers>>> = LazyLock::new(Default::default);
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared
        .entry(codex.to_owned())
        .or_insert_with(|| Writers::new(codex))
        .look(threads)
}

/// Looks for the Codex that has each of some threads open, and remembers what it found while
/// the lock files stay the same.
struct Writers {
    codex: PathBuf,
    found: HashMap<PathBuf, (u64, Holder)>,
    /// Files no process has open, looked for among all of them.
    stale: HashMap<PathBuf, (u64, Instant)>,
    /// The last turn of each rollout read, as long as the file stays the same.
    turns: HashMap<String, (Version, LastTurn)>,
}

impl Writers {
    /// `codex`: `$CODEX_HOME`.
    fn new(codex: &Path) -> Self {
        Self {
            codex: codex.to_owned(),
            found: HashMap::new(),
            stale: HashMap::new(),
            turns: HashMap::new(),
        }
    }

    /// Who has `threads` (each with its rollout, if known) open. Blocking.
    fn look(&mut self, threads: &[(String, Option<String>)]) -> Looked {
        let mut out = Looked::default();
        // By its real path, as the system names an open file.
        let Ok(locks) = self.codex.join("thread-writer-locks").canonicalize() else {
            return out;
        };
        let mut unknown = Vec::new();
        let mut there = Vec::new();
        for (thread, path) in threads {
            if !super::is_uuid(thread) {
                continue;
            }
            let file = locks.join(format!("{thread}.lock"));
            let ino = std::fs::symlink_metadata(&file)
                .ok()
                .filter(std::fs::Metadata::is_file)
                .map(|m| m.ino());
            let Some(ino) = ino else {
                self.found.remove(&file);
                self.stale.remove(&file);
                continue;
            };
            let known = self
                .found
                .get(&file)
                .is_some_and(|(i, h)| *i == ino && still_open(h, &file));
            if !known {
                self.found.remove(&file);
                unknown.push((file.clone(), ino));
            }
            there.push((thread, path, file));
        }
        if !unknown.is_empty() {
            let files: Vec<PathBuf> = unknown.iter().map(|(f, _)| f.clone()).collect();
            let mut holders = codex_holders(&files);
            let mut wide = 0;
            for (file, ino) in unknown {
                let mut holder = holders.remove(&file);
                let stale = self
                    .stale
                    .get(&file)
                    .is_some_and(|(i, at)| *i == ino && at.elapsed() < STALE_FOR);
                if holder.is_none() && !stale && wide < MAX_WIDE {
                    wide += 1;
                    holder = any_holder(&file);
                    if holder.is_none() {
                        self.stale.insert(file.clone(), (ino, Instant::now()));
                    }
                }
                if let Some(h) = holder {
                    self.stale.remove(&file);
                    self.found.insert(file, (ino, h));
                }
            }
        }
        let resident = resident_pid(&self.codex);
        for (thread, path, file) in there {
            let Some((_, h)) = self.found.get(&file) else {
                // Left behind, unless it wasn't looked for (`MAX_WIDE`).
                if !self.stale.contains_key(&file) {
                    out.here.insert(thread.clone());
                }
                continue;
            };
            if Some(h.pid) == resident || self.is_resident(&h.exe) {
                out.here.insert(thread.clone());
                continue;
            }
            let since = h.start.split('.').next().and_then(|s| s.parse().ok());
            let mut e = Elsewhere {
                app: app_of(&h.exe),
                since,
                busy: None,
            };
            e.busy = path
                .as_deref()
                .and_then(|p| last_turn_of(&mut self.turns, p))
                .map(|(open, at)| open && e.may_run(at));
            out.elsewhere.insert(thread.clone(), e);
        }
        out
    }

    /// The managed app-server runs from a package of its own.
    fn is_resident(&self, exe: &str) -> bool {
        let package = self.codex.join("packages/app-server-daemon");
        package
            .canonicalize()
            .is_ok_and(|p| Path::new(exe).starts_with(p))
    }
}

/// How often the watcher looks.
const WATCH_EVERY: Duration = Duration::from_secs(2);

/// Watches for the threads of bound Codex sessions that another Codex opens or lets go of while
/// the daemon hasn't them open, or that are archived, so that a device is told before it sends
/// anything. What another Codex writes in one is shown as it comes.
pub async fn watch(engine: crate::control::SharedEngine) {
    let lock = || engine.lock().unwrap_or_else(|e| e.into_inner());
    let locations = lock().launch_locations();
    let codex = locations.codex.clone();
    // The sessions followed: the rollout of each, and what it was when it was last read.
    let mut followed: HashMap<String, (String, Version)> = HashMap::new();
    // What the rollout of each thread was when last seen while the daemon had it open: written
    // to since it let go of one, a terminal goes on with it.
    let mut quiet: HashMap<String, Version> = HashMap::new();
    loop {
        tokio::time::sleep(WATCH_EVERY).await;
        let (watched, open) = {
            let e = lock();
            (e.codex_watch_list(), e.codex_open_rollouts())
        };
        followed.retain(|sid, _| watched.iter().any(|(s, ..)| s == sid));
        quiet.retain(|sid, _| watched.iter().any(|(s, ..)| s == sid));
        for (sid, path) in open {
            if let Some(now) = version(Path::new(&path)) {
                quiet.insert(sid, now);
            }
        }
        if watched.is_empty() {
            continue;
        }
        let threads: Vec<_> = watched
            .iter()
            .map(|(_, thread, path)| (thread.clone(), path.clone()))
            .collect();
        let codex = codex.clone();
        let looked = tokio::task::spawn_blocking(move || look_at(&codex, &threads)).await;
        let Ok(mut seen) = looked else {
            continue;
        };
        for (sid, thread, path) in watched {
            let by = seen.elsewhere.remove(&thread);
            // Nothing has it at all: a turn it was left in, by an app that crashed say, is over.
            let here = by.is_none() && seen.here.contains(&thread);
            let left = by.is_none() && !here;
            // Written to since: a terminal goes on with it, which the daemon can follow as one
            // more client.
            let now = match (&path, here) {
                (Some(p), true) => version(Path::new(p)),
                _ => None,
            };
            match now {
                Some(now) if *quiet.entry(sid.clone()).or_insert(now) != now => {
                    quiet.remove(&sid);
                    lock().codex_goes_on(&sid);
                    continue;
                }
                Some(_) => {}
                None => {
                    quiet.remove(&sid);
                }
            }
            let (kept, id) = (path.clone(), thread.clone());
            // Let go of (while the daemon was stopped, maybe): the last of it comes before the
            // session is free, as an instruction opens the thread from then on.
            let over = by.is_none();
            let owed = {
                let e = lock();
                e.codex_has_elsewhere(&sid) || e.codex_follow_owed(&sid)
            };
            if !over {
                lock().codex_seen_elsewhere(&sid, None, by);
            }
            if !over || owed {
                let known = followed.get(&sid).map(|(p, _)| p.clone()).or(path);
                let locations = locations.clone();
                let found = tokio::task::spawn_blocking(move || {
                    known
                        .as_ref()
                        .and_then(|p| Some((version(Path::new(p))?, p.clone(), None)))
                        .or_else(|| {
                            let p = super::history::codex_rollout(&locations, &thread)?;
                            Some((version(&p)?, p.to_str()?.to_owned(), None))
                        })
                        .or_else(|| {
                            // Archived since the last look: the last of it is there.
                            let to = super::history::codex_archived_rollout(&locations, &thread)?;
                            Some((version(&to)?, known?, Some(to.to_str()?.to_owned())))
                        })
                })
                .await;
                if let Ok(Some((now, path, moved))) = found
                    && (over || followed.get(&sid).is_none_or(|(_, read)| *read != now))
                    && crate::owned::follow(&engine, &sid, &path, moved, over, left).await
                {
                    followed.insert(sid.clone(), (path, now));
                }
            }
            if over {
                followed.remove(&sid);
                lock().codex_seen_elsewhere(&sid, None, None);
                // Archived, the rollout is no longer where it was.
                let locations = locations.clone();
                let was = kept.clone();
                let away = tokio::task::spawn_blocking(move || {
                    let there = was.as_ref().is_some_and(|p| Path::new(p).exists());
                    (!there)
                        .then(|| super::history::codex_archived_rollout(&locations, &id))
                        .flatten()
                })
                .await;
                if let Ok(away) = away {
                    let known = lock().codex_is_archived(&sid);
                    if let (Some(to), Some(path)) = (&away, kept)
                        && !known
                    {
                        // What was written before that, while the daemon was stopped say.
                        let to = to.to_str().map(str::to_owned);
                        crate::owned::follow(&engine, &sid, &path, to, true, true).await;
                    }
                    lock().codex_seen_archived(&sid, None, away.is_some());
                }
            }
        }
    }
}

/// What tells whether a file was written since: its length, and when it was last written.
type Version = (u64, std::time::SystemTime);

/// Whether the last turn of a rollout is open, and when it began (`last_turn`).
type LastTurn = Option<(bool, Option<i64>)>;

fn version(path: &Path) -> Option<Version> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// The name of the app executable `exe` is in: that of its outermost bundle.
fn app_of(exe: &str) -> Option<String> {
    Path::new(exe)
        .ancestors()
        .skip(1)
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?.strip_suffix(".app")?;
            (!name.is_empty()).then(|| name.chars().take(40).collect())
        })
        .last()
}

/// The pid of the user's resident app-server, as it wrote it down.
fn resident_pid(codex: &Path) -> Option<u32> {
    let mut text = String::new();
    super::open_regular(&codex.join("app-server-daemon/daemon.pid"))?
        .take(64 * 1024)
        .read_to_string(&mut text)
        .ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let pid = v
        .get("pid")
        .and_then(Value::as_u64)
        .or_else(|| v.as_u64())?;
    u32::try_from(pid).ok()
}

/// The last turn of rollout `path`, read again only once it was written to.
fn last_turn_of(known: &mut HashMap<String, (Version, LastTurn)>, path: &str) -> LastTurn {
    let now = version(Path::new(path))?;
    if let Some((then, turn)) = known.get(path)
        && *then == now
    {
        return *turn;
    }
    // Those of threads nothing asks about any more go now and then.
    if known.len() > 200 {
        known.clear();
    }
    let turn = last_turn(Path::new(path));
    known.insert(path.to_owned(), (now, turn));
    turn
}

/// The last turn of the rollout at `path`: whether it is still open, and when it started
/// (seconds). `None` when the end of the file doesn't say.
fn last_turn(path: &Path) -> Option<(bool, Option<i64>)> {
    let mut f = super::open_regular(path)?;
    let len = f.metadata().ok()?.len();
    let from = len.saturating_sub(TAIL);
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    f.take(TAIL).read_to_end(&mut buf).ok()?;
    let mut last = None;
    for line in buf.split(|b| *b == b'\n') {
        // Only the lines that may say so are read as JSON.
        let head = &line[..line.len().min(400)];
        let may = |w: &str| head.windows(w.len()).any(|h| h == w.as_bytes());
        if !["task_started", "task_complete", "turn_aborted"]
            .iter()
            .any(|w| may(w))
        {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("event_msg") {
            continue;
        }
        match v.pointer("/payload/type").and_then(Value::as_str) {
            Some("task_started") => {
                let at = v.get("timestamp").and_then(Value::as_str).and_then(seconds);
                last = Some((true, at));
            }
            Some("task_complete" | "turn_aborted") => last = Some((false, None)),
            _ => {}
        }
    }
    last
}

fn seconds(time: &str) -> Option<i64> {
    let at = humantime::parse_rfc3339(time).ok()?;
    let since = at.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_secs()).ok()
}

/// Process `h` still runs, and still has `file` open.
fn still_open(h: &Holder, file: &Path) -> bool {
    super::proc_start(h.pid).as_deref() == Some(h.start.as_str())
        && sys::open_files(h.pid).iter().any(|f| f == file)
}

fn holder(pid: u32) -> Option<Holder> {
    let (start, exe) = super::proc_start_and_exe(pid)?;
    Some(Holder { pid, start, exe })
}

/// The processes called `codex` that have `files` open.
fn codex_holders(files: &[PathBuf]) -> HashMap<PathBuf, Holder> {
    let mut out = HashMap::new();
    for pid in sys::processes() {
        let codex = sys::executable(pid).is_some_and(|e| {
            e.file_name()
                .is_some_and(|n| n.as_encoded_bytes().starts_with(b"codex"))
        });
        if !codex {
            continue;
        }
        let open = sys::open_files(pid);
        for f in files.iter().filter(|f| open.contains(f)) {
            if let Some(h) = holder(pid) {
                out.insert(f.clone(), h);
            }
        }
        if out.len() == files.len() {
            break;
        }
    }
    out
}

/// Whatever process has `file` open (a Codex run under another name).
fn any_holder(file: &Path) -> Option<Holder> {
    sys::with_open(file)
        .into_iter()
        .filter(|pid| sys::open_files(*pid).iter().any(|f| f == file))
        .find_map(holder)
}

/// What the system says of processes and their files.
#[cfg(target_os = "macos")]
mod sys {
    use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    const PROC_ALL_PIDS: u32 = 1;
    const PROC_PIDFDVNODEPATHINFO: c_int = 2;
    /// `FWRITE` of `<sys/fcntl.h>`: open to write.
    const FWRITE: u32 = 2;

    /// `struct vnode_fdinfowithpath` of `<sys/proc_info.h>`.
    #[repr(C)]
    struct VnodeFdInfoWithPath {
        /// `struct proc_fileinfo`: the open flags, status, offset, type and guard flags.
        flags: u32,
        file: [u32; 5],
        vnode: libc::vnode_info_path,
    }

    unsafe extern "C" {
        fn proc_listpidspath(
            kind: u32,
            typeinfo: u32,
            path: *const c_char,
            pathflags: u32,
            buffer: *mut c_void,
            size: c_int,
        ) -> c_int;
    }

    fn pids(n: usize, buf: &[libc::pid_t]) -> Vec<u32> {
        buf.iter()
            .take(n)
            .filter_map(|p| u32::try_from(*p).ok().filter(|p| *p > 1))
            .collect()
    }

    pub fn processes() -> Vec<u32> {
        let mut buf = vec![0 as libc::pid_t; 8192];
        let size = size_of_val(&buf[..]) as c_int;
        // SAFETY: the buffer is as long as it is said to be.
        let n = unsafe { libc::proc_listallpids(buf.as_mut_ptr().cast(), size) };
        pids(usize::try_from(n).unwrap_or(0), &buf)
    }

    pub fn executable(pid: u32) -> Option<PathBuf> {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer is as long as it is said to be.
        let n =
            unsafe { libc::proc_pidpath(pid as c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
        let n = usize::try_from(n).ok().filter(|n| *n > 0)?;
        Some(PathBuf::from(OsStr::from_bytes(&buf[..n])))
    }

    /// The files process `pid` has open to write, by their paths.
    pub fn open_files(pid: u32) -> Vec<PathBuf> {
        let pid = pid as c_int;
        let one = size_of::<libc::proc_fdinfo>();
        // SAFETY: with no buffer, only the size needed is told.
        let need =
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        let count = usize::try_from(need).unwrap_or(0) / one + 32;
        // SAFETY: a plain C struct of integers.
        let mut fds = vec![unsafe { std::mem::zeroed::<libc::proc_fdinfo>() }; count];
        // SAFETY: the buffer is as long as it is said to be.
        let n = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr().cast(),
                (count * one) as c_int,
            )
        };
        let n = usize::try_from(n).unwrap_or(0) / one;
        fds.iter()
            .take(n)
            .filter(|f| f.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32)
            .filter_map(|f| {
                // SAFETY: a plain C struct of integers and bytes.
                let mut info: VnodeFdInfoWithPath = unsafe { std::mem::zeroed() };
                let size = size_of::<VnodeFdInfoWithPath>() as c_int;
                // SAFETY: the buffer is as long as it is said to be.
                let n = unsafe {
                    libc::proc_pidfdinfo(
                        pid,
                        f.proc_fd,
                        PROC_PIDFDVNODEPATHINFO,
                        (&raw mut info).cast(),
                        size,
                    )
                };
                // Codex opens a lock file to write.
                if n != size || info.flags & FWRITE == 0 {
                    return None;
                }
                // SAFETY: the system ends the path with a zero, within the field.
                let path = unsafe { CStr::from_ptr((&raw const info.vnode.vip_path).cast()) };
                Some(PathBuf::from(OsStr::from_bytes(path.to_bytes())))
            })
            .collect()
    }

    /// The processes that have `file` open.
    pub fn with_open(file: &Path) -> Vec<u32> {
        let Ok(path) = CString::new(file.as_os_str().as_bytes()) else {
            return Vec::new();
        };
        let mut buf = [0 as libc::pid_t; 16];
        let size = size_of_val(&buf) as c_int;
        // SAFETY: the path ends with a zero, and the buffer is as long as it is said to be.
        let n = unsafe {
            proc_listpidspath(
                PROC_ALL_PIDS,
                0,
                path.as_ptr(),
                0,
                buf.as_mut_ptr().cast(),
                size,
            )
        };
        pids(
            usize::try_from(n).unwrap_or(0) / size_of::<libc::pid_t>(),
            &buf,
        )
    }
}

#[cfg(not(target_os = "macos"))]
mod sys {
    use std::path::{Path, PathBuf};

    pub fn processes() -> Vec<u32> {
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .collect()
    }

    pub fn executable(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }

    pub fn open_files(pid: u32) -> Vec<PathBuf> {
        std::fs::read_dir(format!("/proc/{pid}/fd"))
            .into_iter()
            .flatten()
            .filter_map(|e| std::fs::read_link(e.ok()?.path()).ok())
            .collect()
    }

    pub fn with_open(file: &Path) -> Vec<u32> {
        processes()
            .into_iter()
            .filter(|p| open_files(*p).iter().any(|f| f == file))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREAD: &str = "019b2c4d-0000-7000-8000-000000000002";

    /// A `$CODEX_HOME` with a lock file for `THREAD`, by its real path.
    fn home() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        // Reached through a link, as a configured `$CODEX_HOME` may be.
        let home = tmp.path().canonicalize().unwrap().join("link");
        std::fs::create_dir(tmp.path().join("home")).unwrap();
        std::os::unix::fs::symlink("home", &home).unwrap();
        std::fs::create_dir(home.join("thread-writer-locks")).unwrap();
        let lock = home.join(format!("thread-writer-locks/{THREAD}.lock"));
        std::fs::write(&lock, "").unwrap();
        (tmp, home, lock)
    }

    fn look(w: &mut Writers, rollout: Option<&Path>) -> Option<Elsewhere> {
        w.look(&[(
            THREAD.into(),
            rollout.map(|p| p.to_str().unwrap().to_owned()),
        )])
        .elsewhere
        .remove(THREAD)
    }

    #[test]
    fn a_lock_file_counts_only_while_a_process_has_it_open() {
        let (_tmp, home, lock) = home();
        let mut w = Writers::new(&home);
        // Left by a crash.
        assert_eq!(look(&mut w, None), None);
        let here = |w: &mut Writers| w.look(&[(THREAD.into(), None)]).here.contains(THREAD);
        assert!(!here(&mut w));
        assert!(lock.exists());
        // One that only reads it doesn't have the thread.
        let mut reads = std::process::Command::new("sleep")
            .arg("60")
            .stdin(std::fs::File::open(&lock).unwrap())
            .spawn()
            .unwrap();
        assert_eq!(look(&mut Writers::new(&home), None), None);
        reads.kill().unwrap();
        reads.wait().unwrap();
        // Another program has it: found although it isn't called codex. Another file, as Codex makes one each time it opens a thread.
        std::fs::remove_file(&lock).unwrap();
        std::fs::write(&lock, "").unwrap();
        let open = std::fs::OpenOptions::new()
            .append(true)
            .open(&lock)
            .unwrap();
        let mut held = std::process::Command::new("sleep")
            .arg("60")
            .stdout(open)
            .spawn()
            .unwrap();
        let mut found = None;
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(20));
            w.stale.clear();
            found = look(&mut w, None);
            if found.is_some() {
                break;
            }
        }
        let found = found.expect("held");
        assert_eq!(found.app, None);
        assert!(found.since.is_some());
        // Remembered, and told again.
        assert_eq!(look(&mut w, None), Some(found));
        // The resident app-server: not elsewhere.
        std::fs::create_dir(home.join("app-server-daemon")).unwrap();
        let pid = serde_json::json!({"pid": held.id(), "processStartTime": "x"});
        std::fs::write(home.join("app-server-daemon/daemon.pid"), pid.to_string()).unwrap();
        assert_eq!(look(&mut w, None), None);
        assert!(here(&mut w));
        std::fs::remove_file(home.join("app-server-daemon/daemon.pid")).unwrap();
        // It ends, and leaves its file.
        held.kill().unwrap();
        held.wait().unwrap();
        assert_eq!(look(&mut w, None), None);
        assert!(!here(&mut w));
        assert!(lock.exists());
        // Let go of.
        std::fs::remove_file(&lock).unwrap();
        assert_eq!(look(&mut w, None), None);
    }

    #[test]
    fn an_app_is_named_by_its_outermost_bundle() {
        let app = |p| app_of(p);
        assert_eq!(
            app("/Applications/ChatGPT.app/Contents/Resources/codex").as_deref(),
            Some("ChatGPT")
        );
        assert_eq!(
            app("/Applications/A.app/Contents/Helpers/B.app/Contents/MacOS/codex").as_deref(),
            Some("A")
        );
        assert_eq!(app("/opt/homebrew/bin/codex"), None);
    }

    #[test]
    fn a_turn_runs_if_the_rollout_ends_in_one_begun_by_that_process() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("r.jsonl");
        let event = |kind: &str, at: &str| {
            serde_json::json!({"timestamp": at, "type": "event_msg", "payload": {"type": kind}})
                .to_string()
                + "\n"
        };
        let started = event("task_started", "2026-12-24T01:00:00.000Z");
        std::fs::write(&p, "{\"type\":\"session_meta\"}\n").unwrap();
        assert_eq!(last_turn(&p), None);
        std::fs::write(&p, &started).unwrap();
        let (open, at) = last_turn(&p).unwrap();
        assert!(open);
        let since = |s: i64| Elsewhere {
            since: Some(s),
            ..Default::default()
        };
        assert!(since(at.unwrap() - 5).may_run(at));
        // Begun before the process was there: left unfinished, not running.
        assert!(!since(at.unwrap() + 5).may_run(at));
        std::fs::write(
            &p,
            started.clone() + &event("task_complete", "2026-12-24T01:00:09.000Z"),
        )
        .unwrap();
        assert_eq!(last_turn(&p), Some((false, None)));
        std::fs::write(
            &p,
            started + &event("turn_aborted", "2026-12-24T01:00:09.000Z"),
        )
        .unwrap();
        assert_eq!(last_turn(&p), Some((false, None)));
    }
}
