//! The worktree a new Codex launch runs in, as `codex --worktree` makes one: a detached linked
//! worktree of the directory's repository, under `$CODEX_HOME/worktrees/<launch>/`. Git's
//! checkout may run filters and hooks of the repository's, which may stall (one that fetches
//! from a server that is away, say): it has a time limit, ends with the launch, and what was
//! made by then goes.

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use denrei_proto::Text;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

use crate::owned::{Group, Spawn, TERM_GRACE, ToDriver, exited};

/// How long `git worktree add` may take: a large checkout takes minutes.
pub(super) const LIMIT: Duration = Duration::from_secs(10 * 60);

/// How it went.
#[derive(Debug, PartialEq)]
pub(super) enum Made {
    /// The worktree's real path.
    At(String),
    /// The launch was let go of meanwhile: nothing is left of it.
    LetGo,
}

/// Makes the worktree `spec` asks for under `home` (`$CODEX_HOME`), within `limit`, unless the
/// run is let go of meanwhile (`rx`).
pub(super) async fn make(
    home: &Path,
    spec: &Spawn,
    rx: &mut mpsc::UnboundedReceiver<ToDriver>,
    limit: Duration,
) -> Result<Made, Text> {
    let io = |e: std::io::Error| Text::plain(e.to_string());
    // Made of the directory `launch.start` read, never of one put at its path since: checked
    // right before Git runs, and the worktree must be of that directory's repository.
    let changed = || Text::dir_changed(&spec.cwd);
    if !spec.dir.as_ref().is_some_and(|m| m.holds(&spec.cwd)) {
        return Err(changed());
    }
    let common = crate::launch::common_git_dir(Path::new(&spec.cwd)).ok_or_else(changed)?;
    let name = Path::new(&spec.cwd)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "worktree".to_owned());
    // The launch's own directory, made here: whatever is in it goes with it (`undo`).
    let all = home.join("worktrees");
    std::fs::create_dir_all(&all).map_err(io)?;
    let own = all.canonicalize().map_err(io)?.join(&spec.launch);
    std::fs::create_dir(&own).map_err(io)?;
    let dir = own.join(name);
    let mut git = tokio::process::Command::new("git");
    git.arg("-C")
        .arg(&spec.cwd)
        .args(["worktree", "add", "--detach"])
        .arg(&dir);
    let why = match run(git, rx, limit).await {
        Ok(true) => {
            let real = std::fs::canonicalize(&dir).map_err(io)?;
            if crate::launch::common_git_dir(&real).as_ref() != Some(&common) {
                return Err(changed());
            }
            return real
                .to_str()
                .map(|p| Made::At(p.to_owned()))
                .ok_or_else(|| Text::plain("the worktree's path isn't UTF-8"));
        }
        Ok(false) => None,
        Err(why) => Some(why),
    };
    let undone = tokio::task::spawn_blocking(move || undo(&own, &dir, &common)).await;
    if let Ok(Err(e)) = undone {
        tracing::warn!(launch = %spec.launch, error = %e, "what was made of a worktree stays");
    }
    match why {
        Some(why) => Err(Text::plain(why)),
        None => Ok(Made::LetGo),
    }
}

/// Runs `git` in a process group of its own. `false`: the run was let go of meanwhile. Then, and
/// when `limit` passes, the whole group is gone before this returns.
async fn run(
    mut git: tokio::process::Command,
    rx: &mut mpsc::UnboundedReceiver<ToDriver>,
    limit: Duration,
) -> Result<bool, String> {
    git.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let failed = |e: std::io::Error| format!("git worktree: {e}");
    let mut child = git.spawn().map_err(failed)?;
    let pid = child.id();
    let mut stderr = child.stderr.take().expect("piped");
    let (tail_tx, mut tail) = tokio::sync::watch::channel(Vec::new());
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok(n) = stderr.read(&mut buf).await
            && n > 0
        {
            tail_tx.send_modify(|t: &mut Vec<u8>| {
                t.extend_from_slice(&buf[..n]);
                t.drain(..t.len().saturating_sub(8 * 1024));
            });
        }
    });
    let late = tokio::time::sleep(limit);
    tokio::pin!(late);
    let over = loop {
        tokio::select! {
            biased;
            m = rx.recv() => match m {
                Some(ToDriver::Close { .. } | ToDriver::Shutdown) | None => break Ok(false),
                // Nothing runs for the launch yet that the others are for.
                Some(_) => {}
            },
            st = child.wait() => {
                if st.map_err(failed)?.success() {
                    return Ok(true);
                }
                // What it said last, once all of it is read: a hook it left may hold it open.
                let _ = tokio::time::timeout(Duration::from_millis(200), async {
                    while tail.changed().await.is_ok() {}
                })
                .await;
                let said = String::from_utf8_lossy(&tail.borrow()).into_owned();
                return Err(crate::launch::last_line(&said)
                    .unwrap_or_else(|| "git worktree failed".into()));
            }
            () = &mut late => break Err("git worktree add took too long".to_owned()),
        }
    };
    // Not reaped: its pid still names the group. Git takes back what it made on SIGTERM.
    if let Some(pid) = pid {
        let group = Group::new(pid);
        for sig in [libc::SIGTERM, libc::SIGKILL] {
            group.signal(sig);
            if tokio::time::timeout(TERM_GRACE, exited(pid)).await.is_ok() {
                break;
            }
        }
        group.end(|| child.try_wait().ok());
    }
    over
}

/// Takes back what `git worktree add` left of worktree `dir`: the launch's directory `own`, which
/// holds nothing else, and the record of it in the repository's Git directory `common`, which no
/// other worktree's is taken for.
fn undo(own: &Path, dir: &Path, common: &Path) -> std::io::Result<()> {
    let link = dir.join(".git");
    for record in std::fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let record = record.path();
        let names = std::fs::read_to_string(record.join("gitdir"))
            .is_ok_and(|named| normal(&record.join(named.trim_end())) == link);
        if names {
            std::fs::remove_dir_all(&record)?;
        }
    }
    std::fs::remove_dir_all(own)
}

/// `path` without `.` and `..`, by its spelling: what it names may be gone.
fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::DirMark;
    use denrei_proto::{Agent, LaunchSettings};
    use std::time::Instant;

    struct Lab {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        spec: Spawn,
    }

    impl Lab {
        /// A repository whose checkout runs `filter`, a shell script, for its one file.
        fn new(filter: Option<&str>) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let repo = root.join("repo");
            std::fs::create_dir(&repo).unwrap();
            std::fs::write(repo.join("file"), "hello\n").unwrap();
            let lab = Self {
                spec: spec(repo.to_str().unwrap()),
                root,
                _tmp: tmp,
            };
            lab.git(&["init", "-q"]);
            lab.git(&["add", "file"]);
            let me = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
            let commit = ["-c", "commit.gpgsign=false", "commit", "-qm", "first"];
            lab.git(&[&me[..], &commit[..]].concat());
            if let Some(filter) = filter {
                let script = lab.root.join("filter.sh");
                std::fs::write(&script, filter).unwrap();
                std::fs::write(repo.join(".git/info/attributes"), "file filter=lab\n").unwrap();
                let smudge = format!("/bin/sh '{}' '{}'", script.display(), lab.root.display());
                lab.git(&["config", "filter.lab.smudge", &smudge]);
            }
            lab
        }

        fn git(&self, args: &[&str]) -> String {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&self.spec.cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap()
        }

        /// The filter's process, once it runs.
        async fn filter(&self) -> u32 {
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                let pid = std::fs::read_to_string(self.root.join("pid")).unwrap_or_default();
                if let Ok(pid) = pid.trim().parse() {
                    return pid;
                }
                assert!(Instant::now() < end, "no checkout");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        /// Nothing is left of the worktree, and another one's record stays.
        fn assert_undone(&self) {
            assert!(
                !self
                    .root
                    .join("codex/worktrees")
                    .join(&self.spec.launch)
                    .exists()
            );
            let list = self.git(&["worktree", "list", "--porcelain"]);
            assert_eq!(list.matches("worktree ").count(), 2, "{list}");
            assert!(list.contains("/other\n"), "{list}");
        }

        /// A worktree of the user's, whose directory is away (on a disk that isn't mounted, say).
        fn other(&self) {
            let other = self.root.join("other");
            let add = [
                "-c",
                "filter.lab.smudge=cat",
                "worktree",
                "add",
                "-q",
                "--detach",
            ];
            self.git(&[&add[..], &[other.to_str().unwrap()]].concat());
            std::fs::rename(&other, self.root.join("away")).unwrap();
        }
    }

    fn spec(cwd: &str) -> Spawn {
        Spawn {
            agent: Agent::Codex,
            sid: "launch:abc123".into(),
            launch: "abc123".into(),
            run: 1,
            conversation: String::new(),
            cwd: cwd.to_owned(),
            worktree: true,
            resume: false,
            copy_of: None,
            name: None,
            settings: LaunchSettings::default(),
            allow_unsafe: false,
            check_idle: false,
            dir: DirMark::of(cwd),
            ran: false,
            known: false,
            sent: None,
            work: vec![],
            turn: None,
            ending: false,
        }
    }

    /// Says its pid and stalls, whatever it is asked but `SIGKILL`.
    const STALLS: &str = "trap '' TERM\necho $$ > \"$1/pid.new\"; mv \"$1/pid.new\" \"$1/pid\"\n\
                          while :; do sleep 1; done\n";

    #[tokio::test]
    async fn a_stalled_checkout_ends_with_the_launch_and_leaves_nothing() {
        let lab = Lab::new(Some(STALLS));
        lab.other();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let home = lab.root.join("codex");
        let made = make(&home, &lab.spec, &mut rx, Duration::from_secs(60));
        let cancel = async {
            let pid = lab.filter().await;
            let _ = tx.send(ToDriver::Close { interrupt: true });
            (pid, Instant::now())
        };
        let (made, (pid, at)) = tokio::join!(made, cancel);
        assert_eq!(made, Ok(Made::LetGo));
        assert!(at.elapsed() < Duration::from_secs(10));
        assert!(
            crate::launch::proc_start(pid).is_none(),
            "the filter runs on"
        );
        lab.assert_undone();
    }

    #[tokio::test]
    async fn a_stalled_checkout_has_a_time_limit() {
        let lab = Lab::new(Some(STALLS));
        lab.other();
        let (_tx, mut rx) = mpsc::unbounded_channel();
        let home = lab.root.join("codex");
        let made = make(&home, &lab.spec, &mut rx, Duration::from_secs(3)).await;
        assert_eq!(made, Err(Text::plain("git worktree add took too long")));
        let pid = lab.filter().await;
        assert!(
            crate::launch::proc_start(pid).is_none(),
            "the filter runs on"
        );
        lab.assert_undone();
    }

    #[tokio::test]
    async fn a_worktree_is_made_or_why_not_is_said() {
        let lab = Lab::new(None);
        let (_tx, mut rx) = mpsc::unbounded_channel();
        let home = lab.root.join("codex");
        let made = make(&home, &lab.spec, &mut rx, Duration::from_secs(60)).await;
        let dir = home.join("worktrees/abc123/repo");
        assert_eq!(made, Ok(Made::At(dir.to_str().unwrap().to_owned())));
        assert!(dir.join("file").exists());
        // Its directory isn't the launch's to make a second time, nor to take back.
        let again = make(&home, &lab.spec, &mut rx, Duration::from_secs(60)).await;
        assert!(again.is_err() && dir.join("file").exists());
        // Git's own word for a failure.
        let lab = Lab::new(None);
        std::fs::remove_file(Path::new(&lab.spec.cwd).join(".git/HEAD")).unwrap();
        std::fs::write(
            Path::new(&lab.spec.cwd).join(".git/HEAD"),
            "ref: refs/heads/none\n",
        )
        .unwrap();
        let home = lab.root.join("codex");
        let Err(why) = make(&home, &lab.spec, &mut rx, Duration::from_secs(60)).await else {
            panic!("a worktree of nothing")
        };
        assert!(why.english().contains("HEAD"), "{why}");
        assert!(!home.join("worktrees/abc123").exists());
    }

    #[test]
    fn a_record_is_told_by_the_worktree_it_names() {
        let a = Path::new("/r/.git/worktrees/x");
        assert_eq!(
            normal(&a.join("../../../w/y/.git")),
            Path::new("/r/w/y/.git")
        );
        assert_eq!(normal(Path::new("/w/./y/.git")), Path::new("/w/y/.git"));
    }
}
