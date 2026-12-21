//! `/diff` (docs/spec/02-agent-adapters.md#commands-the-daemon-runs): what changed in a
//! session's repository, from `git`, read-only.

use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use denrei_proto::Text;
use tokio::io::AsyncReadExt;

use super::slash::Output;

/// How long `/diff` has in all, the wait for its place included.
pub const DIFF_TIMEOUT: Duration = Duration::from_secs(20);
/// `/diff`s run at once; others wait for a place.
static DIFF_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
/// The most of a diff kept, in bytes: tracked changes first, then untracked files.
pub const MAX_DIFF: usize = 64 * 1024;
/// Untracked files shown at most, and the most of each one read.
pub const MAX_UNTRACKED: usize = 50;
pub const MAX_UNTRACKED_FILE: usize = 16 * 1024;
/// Error output kept, for the reason of a failure.
const MAX_ERR: usize = 4 * 1024;

/// What `/diff` says when there is nothing to show.
pub const NOT_A_REPO: &str = "Not a Git repository.";
/// What `/diff` says of a repository whose working tree is elsewhere (`core.worktree`).
pub const ELSEWHERE: &str = "The repository's working tree isn't the session's directory.";
pub const NO_CHANGES: &str = "No changes.";
/// The line that ends a diff cut short; `\` lines are notes that diff readers skip.
pub const CUT: &str = "\\ The diff is cut here.";

/// `git` with no pager, no external diff, no text conversion, no file system monitor, no
/// optional locks (so the index isn't rewritten), no colors, and no `GIT_*` setting of the
/// daemon's environment. The repository's own configuration and attributes still apply, as
/// in the user's terminal: a clean filter they name, say, runs.
fn git(cwd: &str, args: &[&str]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(k);
        }
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .args([
            "--no-pager",
            "-c",
            "core.pager=cat",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotepath=false",
            "-c",
            "color.ui=never",
            "-c",
            "diff.noprefix=false",
            "-c",
            "diff.mnemonicPrefix=false",
        ])
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    crate::paths::user_umask(&mut cmd);
    cmd
}

/// Runs `cmd`: whether it exited 0, the first `max` bytes of its output, whether there was
/// more (it is then killed at once), and the start of its error output. It runs in a process
/// group of its own, killed when it is given up, so a helper it started goes with it.
async fn run(
    mut cmd: tokio::process::Command,
    max: usize,
) -> Result<(bool, Vec<u8>, bool, String), Text> {
    let mut child = cmd.spawn().map_err(|e| Text::plain(e.to_string()))?;
    // Dropped before `child`, while its leader is still there to reap.
    let mut group = super::models::Group(child.id().and_then(|p| i32::try_from(p).ok()));
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let errors = tokio::spawn(async move {
        let mut kept = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = err.read(&mut buf).await {
            if n == 0 {
                break;
            }
            if kept.len() < MAX_ERR {
                kept.extend_from_slice(&buf[..n.min(MAX_ERR - kept.len())]);
            }
        }
        kept
    });
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match out.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                kept.extend_from_slice(&buf[..n]);
                if kept.len() > max {
                    kept.truncate(max);
                    // Dropped, the group is killed, then the child.
                    drop(group);
                    let _ = child.kill().await;
                    errors.abort();
                    return Ok((true, kept, true, String::new()));
                }
            }
        }
    }
    let ok = child.wait().await.is_ok_and(|s| s.success());
    // Reaped: the group's id may name another group from now on.
    group.0 = None;
    let err = errors.await.unwrap_or_default();
    Ok((ok, kept, false, String::from_utf8_lossy(&err).into_owned()))
}

/// The first line of `git`'s error output, as why it failed.
fn failure(err: &str) -> Text {
    super::first_line(err)
        .map(Text::plain)
        .unwrap_or_else(Text::it_failed)
}

/// `/diff` in directory `cwd`: the changes to tracked files since `HEAD` (or since nothing,
/// in a repository without a commit), staged or not, then the untracked files that aren't
/// ignored, each as a new file. Markdown when it isn't a repository, its working tree isn't
/// `cwd` or one above it, or nothing changed.
pub async fn diff(cwd: &str) -> Result<Output, Text> {
    let bounded = async {
        let _place = DIFF_SLOTS.acquire().await.map_err(|_| Text::it_failed())?;
        diff_unbounded(cwd).await
    };
    match tokio::time::timeout(DIFF_TIMEOUT, bounded).await {
        Ok(r) => r,
        Err(_) => Err(Text::command_slow()),
    }
}

async fn diff_unbounded(cwd: &str) -> Result<Output, Text> {
    let Some(dir) = super::dir_identity(cwd) else {
        return Err(Text::session_moved());
    };
    let (ok, top, _, _) = run(git(cwd, &["rev-parse", "--show-toplevel"]), 4096).await?;
    let top = String::from_utf8_lossy(&top)
        .trim_end_matches('\n')
        .to_owned();
    if !ok || top.is_empty() {
        return Ok(Output::markdown(NOT_A_REPO));
    }
    // The working tree must be the session's directory or one above it (told by identity),
    // not one the repository's configuration names elsewhere (`core.worktree`). Its files
    // are read from that directory's own path, which has no link on the way.
    let Some(top) = tree_of(cwd, &top) else {
        return checked(cwd, dir, Output::markdown(ELSEWHERE));
    };
    // Since `HEAD`; with no commit yet, since the empty tree (of the repository's hash).
    let (has_head, _, _, _) = run(
        git(cwd, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]),
        4096,
    )
    .await?;
    let base = if has_head {
        "HEAD".to_owned()
    } else {
        let (ok, tree, _, err) =
            run(git(cwd, &["hash-object", "-t", "tree", "/dev/null"]), 4096).await?;
        if !ok {
            return Err(failure(&err));
        }
        String::from_utf8_lossy(&tree).trim().to_owned()
    };
    let (ok, tracked, cut, err) = run(
        git(
            cwd,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--no-relative",
                "--find-renames",
                &base,
                "--",
            ],
        ),
        MAX_DIFF,
    )
    .await?;
    if !ok && !cut {
        return Err(failure(&err));
    }
    let mut text = String::from_utf8_lossy(&tracked).into_owned();
    if cut || text.len() > ROOM {
        cut_at_line(&mut text, ROOM);
        return checked(cwd, dir, Output::diff(text));
    }
    let (ok, listed, listing_cut, err) = run(
        git(
            cwd,
            &[
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
                "--full-name",
                "--",
                ":/",
            ],
        ),
        MAX_DIFF,
    )
    .await?;
    if !ok && !listing_cut {
        return Err(failure(&err));
    }
    let mut parts: Vec<&[u8]> = listed.split(|b| *b == 0).collect();
    // What follows the last NUL: nothing, or part of a name the listing was cut in.
    let partial = parts.pop().is_some_and(|p| !p.is_empty());
    let names: Vec<String> = parts
        .into_iter()
        .filter(|n| !n.is_empty())
        .filter_map(|n| std::str::from_utf8(n).ok())
        .filter(|n| !n.chars().any(char::is_control))
        .map(str::to_owned)
        .collect();
    let listed_all = !listing_cut && !partial;
    // The files are read off the async workers; the deadline still holds for the whole.
    let room = ROOM.saturating_sub(text.len());
    let (added, shown) = tokio::task::spawn_blocking({
        let names = names.clone();
        move || untracked(&top, &names, room)
    })
    .await
    .map_err(|_| Text::it_failed())?;
    text.push_str(&added);
    if shown < names.len() || !listed_all {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(CUT);
        text.push('\n');
    }
    if text.trim().is_empty() {
        return checked(cwd, dir, Output::markdown(NO_CHANGES));
    }
    checked(cwd, dir, Output::diff(text))
}

/// `out`, if the directory is still the one the diff began in.
fn checked(cwd: &str, dir: super::DirId, out: Output) -> Result<Output, Text> {
    if super::dir_identity(cwd) != Some(dir) {
        return Err(Text::session_moved());
    }
    Ok(out)
}

/// The room a diff has before the line that says it is cut.
const ROOM: usize = MAX_DIFF - CUT.len() - 1;

/// The directory among `cwd` and those above it that is the working tree `top` names: the
/// same directory (device and inode), as `cwd`'s own path has it.
fn tree_of(cwd: &str, top: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    let want = id(Path::new(top))?;
    Path::new(cwd)
        .ancestors()
        .find(|a| id(a) == Some(want))
        .map(Path::to_path_buf)
}

/// The untracked files `names` under `top` as new files, while they fit in `room` bytes:
/// at most `MAX_UNTRACKED` of them. Blocking. What was added, and how many.
fn untracked(top: &Path, names: &[String], room: usize) -> (String, usize) {
    let mut out = String::new();
    let mut shown = 0;
    for name in names {
        if shown == MAX_UNTRACKED || out.len() >= room {
            break;
        }
        let Some(part) = new_file(top, name) else {
            continue;
        };
        if out.len() + part.len() > room {
            break;
        }
        out.push_str(&part);
        shown += 1;
    }
    (out, shown)
}

/// Keeps `text`, a diff, within `MAX_DIFF` bytes: one longer is cut after its last whole
/// line that fits, and says so.
pub fn bound(text: &mut String) {
    if text.len() > MAX_DIFF {
        cut_at_line(text, ROOM);
    }
}

/// Cuts `text` after its last whole line within `room` bytes, and says so.
fn cut_at_line(text: &mut String, room: usize) {
    let mut end = room.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let end = text[..end].rfind('\n').map_or(0, |i| i + 1);
    text.truncate(end);
    text.push_str(CUT);
    text.push('\n');
}

/// Untracked file `name` (relative to the repository's top `top`) as a new file in a
/// unified diff: read only if it is a regular file under `top` reached without following a
/// link, at most `MAX_UNTRACKED_FILE` of it; one with a NUL byte is binary. `None`: not
/// such a file.
pub fn new_file(top: &Path, name: &str) -> Option<String> {
    let mut f = super::slash::open_under_strictly(top, &top.join(name))?;
    let mut data = Vec::new();
    (&mut f)
        .take(MAX_UNTRACKED_FILE as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    let mut out = format!("diff --git a/{name} b/{name}\nnew file mode 100644\n");
    let long = data.len() > MAX_UNTRACKED_FILE;
    data.truncate(MAX_UNTRACKED_FILE);
    let text = match String::from_utf8(data) {
        Ok(t) if !t.contains('\0') => t,
        _ => {
            out.push_str(&format!("Binary files /dev/null and b/{name} differ\n"));
            return Some(out);
        }
    };
    if text.is_empty() {
        return Some(out);
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    let ends_whole = text.ends_with('\n');
    if ends_whole {
        lines.pop();
    }
    if long {
        // The part cut may end inside a line: that line goes.
        if !ends_whole {
            lines.pop();
        }
    }
    out.push_str(&format!(
        "--- /dev/null\n+++ b/{name}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    ));
    for l in &lines {
        out.push('+');
        out.push_str(l);
        out.push('\n');
    }
    if long {
        out.push_str("\\ The file is cut here.\n");
    } else if !ends_whole {
        out.push_str("\\ No newline at end of file\n");
    }
    Some(out)
}

#[cfg(test)]
mod tests;
