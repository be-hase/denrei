//! What the ChatGPT app, in which the Codex app is, couldn't open (docs/spec/02-agent-adapters.md#given-back-to-the-app).
//!
//! A thread the daemon has open can't be opened there: the app says that it is open in another app,
//! and offers to try again. It tells nobody else, but writes each try to its log, with the thread's id. That
//! is read here, so that the daemon lets go of the thread its user wants there, and of no other. The
//! log isn't documented: without the line, the thread is let go of when it has been idle for long.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How often new lines are looked for, while the daemon has a thread open.
const EVERY: Duration = Duration::from_millis(700);
/// How many looks at the known files come before one for new files.
const FILES_EVERY: u32 = 6;
/// The app writes into the directory of the day it was started on, which may be some days ago.
const DAYS: usize = 14;
/// Files not written to for so long are of an app that has quit.
const RECENT: Duration = Duration::from_secs(60 * 60);
/// Most of a file read at once.
const MOST: u64 = 1024 * 1024;

/// Watches the app's log, and has the daemon let go of the threads it couldn't open.
pub async fn watch(engine: crate::control::SharedEngine) {
    let lock = || engine.lock().unwrap_or_else(|e| e.into_inner());
    let root = lock()
        .launch_locations()
        .home
        .join("Library/Logs/com.openai.codex");
    let mut log: Option<Log> = None;
    loop {
        tokio::time::sleep(EVERY).await;
        if !lock().codex_has_open() {
            // What is written until the next one is open isn't about it.
            log = None;
            continue;
        }
        let was = log.take();
        let root = root.clone();
        let read = tokio::task::spawn_blocking(move || {
            let mut log = was.unwrap_or_else(|| Log::from_now(&root));
            let refused = log.read();
            (log, refused)
        })
        .await;
        let Ok((now, refused)) = read else {
            continue;
        };
        log = Some(now);
        for thread in refused {
            lock().codex_wanted_in_app(&thread);
        }
    }
}

struct Log {
    root: PathBuf,
    /// How far each file was read.
    files: HashMap<PathBuf, u64>,
    looks: u32,
}

impl Log {
    /// The log, to be read from its end as it is now.
    fn from_now(root: &Path) -> Self {
        let mut log = Self {
            root: root.to_owned(),
            files: HashMap::new(),
            looks: 0,
        };
        for f in log.recent() {
            let len = std::fs::metadata(&f).map_or(0, |m| m.len());
            log.files.insert(f, len);
        }
        log
    }

    /// The threads the app couldn't open since the last look, each once.
    fn read(&mut self) -> Vec<String> {
        self.looks += 1;
        if self.looks.is_multiple_of(FILES_EVERY) {
            let now = self.recent();
            self.files.retain(|f, _| now.contains(f));
            for f in now {
                // One that is new was begun since.
                self.files.entry(f).or_insert(0);
            }
        }
        let mut out = Vec::new();
        for (path, at) in &mut self.files {
            for thread in read_on(path, at).unwrap_or_default() {
                if !out.contains(&thread) {
                    out.push(thread);
                }
            }
        }
        out
    }

    /// The files written to lately, in the directories of the last days (`YYYY/MM/DD`).
    fn recent(&self) -> Vec<PathBuf> {
        let mut days = vec![self.root.clone()];
        for _ in 0..3 {
            days = days
                .iter()
                .flat_map(|d| super::root_entries(d, true))
                .collect();
            days.sort();
            days.drain(..days.len().saturating_sub(DAYS));
        }
        let lately = SystemTime::now() - RECENT;
        days.iter()
            .flat_map(|d| super::root_entries(d, false))
            .filter(|f| f.extension().is_some_and(|e| e == "log"))
            .filter(|f| {
                std::fs::metadata(f)
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t >= lately)
            })
            .collect()
    }
}

/// The threads named in the complete lines of `path` after `at`, which moves on past them.
fn read_on(path: &Path, at: &mut u64) -> Option<Vec<String>> {
    let len = std::fs::metadata(path).ok()?.len();
    if len < *at {
        *at = len;
    }
    if len == *at {
        return None;
    }
    let mut f = super::open_regular(path)?;
    // Far behind, only the latest matters.
    let from = (*at).max(len.saturating_sub(MOST));
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = Vec::new();
    f.take(MOST).read_to_end(&mut buf).ok()?;
    let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    *at = from + end as u64;
    Some(
        String::from_utf8_lossy(&buf[..end])
            .lines()
            .filter_map(refused)
            .collect(),
    )
}

/// The thread a line says the app couldn't open since another Codex has it.
fn refused(line: &str) -> Option<String> {
    if !line.contains("Failed to resume conversation") || !line.contains("already has a") {
        return None;
    }
    let id = line.split("conversationId=").nth(1)?.get(..36)?;
    super::is_uuid(id).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const A: &str = "01a2a4df-1eef-7f12-a469-d800b1f6df62";
    const B: &str = "01a2a4f1-f059-7690-baed-aa3569248faf";

    fn line(id: &str) -> String {
        format!(
            "2026-12-23T21:47:06.426Z error [electron-message-handler] Failed to resume conversation \
             conversationId={id} errorMessage=\"thread {id} already has an active writer\" errorName=Error"
        )
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn the_threads_the_app_couldnt_open_since_are_told() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("2026/12/23/codex-desktop-1-t0.log");
        write(&first, &format!("{}\n", line(A)));
        // From before the daemon had a thread: past.
        let mut log = Log::from_now(dir.path());
        assert!(log.read().is_empty());
        // Tried twice, once more in a line still being written, and other lines.
        write(
            &first,
            &format!(
                "{}\n{}\nFailed to resume conversation conversationId={A} errorMessage=\"no rollout found\"\n\
                 Failed to hydrate subagent route errorMessage=\"thread {B} already has an active writer\"\n{}",
                line(A),
                line(A),
                &line(B)[..120],
            ),
        );
        assert_eq!(log.read(), [A]);
        assert!(log.read().is_empty());
        write(&first, &format!("{}\n", &line(B)[120..]));
        assert_eq!(log.read(), [B]);
        // The app started anew: a file of its own, in the day's directory.
        write(
            &dir.path().join("2026/12/24/codex-desktop-2-t0.log"),
            &format!("{}\n", line(B)),
        );
        let told: Vec<_> = (0..FILES_EVERY).flat_map(|_| log.read()).collect();
        assert_eq!(told, [B]);
        assert!(refused(&line("not-an-id")).is_none());
        // No log at all.
        assert!(Log::from_now(&dir.path().join("none")).read().is_empty());
    }
}
