//! Words for speech recognition (docs/spec/05-protocol.md#vocabulary): Git branch names,
//! identifiers from a session's mirrored diffs, and the names of the files Git tracks. Runs
//! off the engine lock.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;

/// Terms in all, branches and identifiers.
pub const MAX_TERMS: usize = 500;
const MAX_BRANCHES: usize = 50;
const MAX_IDENTIFIERS: usize = 200;
/// The diffs read for identifiers, and how much of them.
pub const DIFFS: usize = 50;
pub const DIFF_BYTES: usize = 2 * 1024 * 1024;
/// Each Git command: its time and the output read.
const GIT_TIME: Duration = Duration::from_secs(3);
const GIT_OUTPUT: usize = 8 * 1024 * 1024;

/// The terms for `dir` (a Git work tree or not) and `diffs` (`diffs_cut`: not all of the
/// last ones), most useful first, and whether a limit cut them short.
pub async fn terms(dir: Option<&Path>, diffs: &[String], diffs_cut: bool) -> (Vec<String>, bool) {
    let mut out = Terms::default();
    let mut partial = diffs_cut;
    // A Git command that ran out of time or output.
    let cut = |r: &Result<(String, bool), Failed>| {
        matches!(r, Err(Failed::Time)) || matches!(r, Ok((_, true)))
    };
    let tracked = match dir {
        Some(dir) => {
            let inside = git(dir, &["rev-parse", "--is-inside-work-tree"]).await;
            partial |= cut(&inside);
            if matches!(&inside, Ok((text, _)) if text.trim() == "true") {
                // The branch, also before the first commit; none when detached.
                let current = git(dir, &["symbolic-ref", "--short", "-q", "HEAD"]).await;
                partial |= cut(&current);
                if let Ok((text, _)) = &current {
                    out.push(text.trim());
                }
                // More than are taken, to tell whether there were more.
                let count = format!("--count={}", MAX_BRANCHES * 2);
                let branches = git(
                    dir,
                    &[
                        "for-each-ref",
                        "--sort=-committerdate",
                        &count,
                        "--format=%(refname:short)",
                        "refs/heads/",
                    ],
                )
                .await;
                partial |= cut(&branches);
                if let Ok((text, _)) = &branches {
                    for b in text.lines().take(MAX_BRANCHES) {
                        out.push(b);
                    }
                    partial |= text.lines().skip(MAX_BRANCHES).any(|b| out.eligible(b));
                }
                let files = git(dir, &["ls-files", "-z"]).await;
                partial |= cut(&files);
                files.ok().map(|(mut text, cut)| {
                    // Cut short: the last path may be only part of one.
                    if cut {
                        text.truncate(text.rfind('\0').map_or(0, |i| i + 1));
                    }
                    text
                })
            } else {
                None
            }
        }
        None => None,
    };
    let ids = identifiers(diffs);
    let (taken, rest) = ids.split_at(ids.len().min(MAX_IDENTIFIERS));
    for id in taken {
        out.push(id);
    }
    if let Some(text) = tracked {
        for name in file_names(&text) {
            if out.full() && out.eligible(name) {
                partial = true;
                break;
            }
            out.push(name);
        }
    }
    // Identifiers past their limit that the list doesn't have anyway.
    partial |= rest.iter().any(|w| out.eligible(w));
    (out.list, partial)
}

#[derive(Default)]
struct Terms {
    list: Vec<String>,
    seen: HashSet<String>,
}

impl Terms {
    fn full(&self) -> bool {
        self.list.len() >= MAX_TERMS
    }

    /// Whether `term` would be a new term.
    fn eligible(&self, term: &str) -> bool {
        let n = term.chars().count();
        (2..=64).contains(&n)
            && !term.chars().any(char::is_control)
            && term != "HEAD"
            && !self.seen.contains(term)
    }

    fn push(&mut self, term: &str) {
        if self.full() || !self.eligible(term) {
            return;
        }
        self.seen.insert(term.to_owned());
        self.list.push(term.to_owned());
    }
}

/// Runs `git args` in `dir`, without running anything the repository configures: the text
/// of its output (at most `GIT_OUTPUT` bytes) and whether it was cut there. `None`: it failed
/// or took too long.
/// Why a Git command gave nothing.
enum Failed {
    Error,
    /// It took too long.
    Time,
}

/// Runs Git in `dir`: its output, and whether it was cut at `GIT_OUTPUT`.
async fn git(dir: &Path, args: &[&str]) -> Result<(String, bool), Failed> {
    let mut cmd = tokio::process::Command::new("git");
    crate::paths::user_umask(&mut cmd);
    let mut child = cmd
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Failed::Error)?;
    let mut stdout = child.stdout.take().ok_or(Failed::Error)?;
    let run = async {
        let mut buf = Vec::new();
        (&mut stdout)
            .take(GIT_OUTPUT as u64 + 1)
            .read_to_end(&mut buf)
            .await
            .ok()?;
        let cut = buf.len() > GIT_OUTPUT;
        buf.truncate(GIT_OUTPUT);
        if cut {
            let _ = child.start_kill();
        }
        let status = child.wait().await.ok()?;
        (cut || status.success()).then(|| (String::from_utf8_lossy(&buf).into_owned(), cut))
    };
    tokio::time::timeout(GIT_TIME, run)
        .await
        .map_err(|_| Failed::Time)?
        .ok_or(Failed::Error)
}

/// Identifiers in the changed lines of `diffs` (2 to 64 characters, not starting with a
/// digit, not a common keyword), most frequent first.
pub fn identifiers(diffs: &[String]) -> Vec<String> {
    let mut count: HashMap<&str, (usize, usize)> = HashMap::new();
    let mut order = 0;
    for diff in diffs {
        for line in diff.lines() {
            // Changed lines, not the file headers (`+++ b/x`, `--- a/x`).
            let changed = (line.starts_with('+') && !line.starts_with("+++ "))
                || (line.starts_with('-') && !line.starts_with("--- "));
            if !changed {
                continue;
            }
            for word in words(&line[1..]) {
                let e = count.entry(word).or_insert_with(|| {
                    order += 1;
                    (0, order)
                });
                e.0 += 1;
            }
        }
    }
    let mut list: Vec<(&str, (usize, usize))> = count.into_iter().collect();
    list.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.1.1.cmp(&b.1.1)));
    list.into_iter().map(|(w, _)| w.to_owned()).collect()
}

/// Words of code too common to help: keywords of the usual languages, and what masking
/// leaves.
const COMMON: &[&str] = &[
    "and", "as", "async", "await", "bool", "break", "case", "catch", "class", "const", "continue",
    "def", "default", "do", "else", "enum", "false", "fn", "for", "from", "func", "function", "if",
    "impl", "import", "in", "int", "is", "let", "match", "mod", "mut", "new", "nil", "none",
    "None", "not", "null", "of", "or", "pub", "REDACTED", "return", "self", "Self", "static",
    "str", "String", "struct", "super", "switch", "the", "this", "throw", "to", "true", "try",
    "type", "use", "var", "void", "where", "while",
];

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| {
            (2..=64).contains(&w.len())
                && !w.starts_with(|c: char| c.is_ascii_digit())
                && w.contains(|c: char| c.is_ascii_alphabetic())
                && !COMMON.contains(w)
        })
}

/// Names in `git ls-files -z` output, shallow paths first: directory names, file names and
/// file names without their extension. Taken as needed, borrowed from the listing.
pub fn file_names(listing: &str) -> impl Iterator<Item = &str> {
    let mut paths: Vec<&str> = listing.split('\0').filter(|p| !p.is_empty()).collect();
    paths.sort_by_cached_key(|p| p.matches('/').count());
    paths.into_iter().flat_map(|p| {
        let last = p.matches('/').count();
        p.split('/').enumerate().flat_map(move |(i, part)| {
            let stem = (i == last)
                .then(|| part.rsplit_once('.'))
                .flatten()
                .map(|(stem, _)| stem)
                .filter(|stem| !stem.is_empty());
            std::iter::once(part).chain(stem)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_from_diffs() {
        let diff = "--- a/x.rs\n+++ b/x.rs\n@@ -1 +1 @@\n-let old_name = HostConnection::new();\n+let new_name = HostConnection::new([REDACTED]);\n context_word stays out\n".to_owned();
        let ids = identifiers(&[diff]);
        assert_eq!(ids[0], "HostConnection");
        assert!(ids.contains(&"old_name".to_owned()) && ids.contains(&"new_name".to_owned()));
        assert!(
            !ids.iter()
                .any(|w| w == "REDACTED" || w == "context_word" || w == "let")
        );
        // Short and plain words too, most frequent first; numbers and keywords never.
        let diff = "+db.open(db, 42)\n+ui = Ui(db)\n+x 7zip\n".to_owned();
        let ids = identifiers(&[diff]);
        assert_eq!(&ids[..3], ["db", "open", "ui"]);
        assert!(ids.contains(&"Ui".to_owned()));
        assert!(!ids.iter().any(|w| w == "42" || w == "x" || w == "7zip"));
    }

    #[test]
    fn names_shallow_first() {
        let names: Vec<&str> =
            file_names("src/deep/Engine.swift\0README.md\0src/main.rs\0").collect();
        assert_eq!(&names[..2], ["README.md", "README"]);
        assert!(names.contains(&"Engine") && names.contains(&"deep"));
    }

    #[tokio::test]
    async fn terms_of_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(dir.path())
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .output()
                    .unwrap()
                    .status
                    .success()
            )
        };
        run(&["init", "-q", "-b", "feature/voice-input"]);
        std::fs::create_dir(dir.path().join("Sources")).unwrap();
        std::fs::write(dir.path().join("Sources/SpeechView.swift"), "x").unwrap();
        run(&["add", "."]);
        // Before the first commit: the branch and the files already.
        let (list, partial) = terms(Some(dir.path()), &[], false).await;
        assert!(!partial);
        assert_eq!(list[0], "feature/voice-input");
        assert!(list.contains(&"SpeechView".to_owned()));
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "i",
        ]);
        let diffs = vec!["+let recognizer_task = 1\n".to_owned()];
        let (list, partial) = terms(Some(dir.path()), &diffs, false).await;
        assert!(!partial);
        assert_eq!(list[0], "feature/voice-input");
        let pos = |t: &str| list.iter().position(|x| x == t).unwrap();
        assert!(pos("recognizer_task") < pos("SpeechView"));
        assert!(list.contains(&"Sources".to_owned()));
        // Not a repository: only identifiers.
        let plain = tempfile::tempdir().unwrap();
        let (list, partial) = terms(Some(plain.path()), &diffs, false).await;
        assert_eq!(list, ["recognizer_task"]);
        assert!(!partial);
        // Diffs cut short.
        assert!(terms(None, &diffs, true).await.1);
    }
}
