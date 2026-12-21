use super::*;

/// Runs `git` in `dir` for a test's setup.
fn sh(dir: &Path, args: &[&str]) {
    let st = std::process::Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(st.status.success(), "{st:?}");
}

/// A repository with one commit of `a.txt`, at a path that is its own resolved form.
fn repo() -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    sh(&dir, &["init", "-q"]);
    std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
    sh(&dir, &["add", "a.txt"]);
    sh(&dir, &["commit", "-qm", "one"]);
    (tmp, dir.to_str().unwrap().to_owned())
}

#[tokio::test]
async fn a_directory_that_isnt_a_repository_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let got = diff(dir.to_str().unwrap()).await.unwrap();
    assert_eq!(got, Output::markdown(NOT_A_REPO));
}

#[tokio::test]
async fn a_clean_tree_has_no_changes() {
    let (_tmp, dir) = repo();
    // An ignored file isn't a change.
    std::fs::write(Path::new(&dir).join(".gitignore"), "*.log\n").unwrap();
    sh(Path::new(&dir), &["add", ".gitignore"]);
    sh(Path::new(&dir), &["commit", "-qm", "ignore"]);
    std::fs::write(Path::new(&dir).join("x.log"), "noise\n").unwrap();
    assert_eq!(diff(&dir).await.unwrap(), Output::markdown(NO_CHANGES));
}

#[tokio::test]
async fn changes_staged_or_not_and_untracked_files_are_shown() {
    let (_tmp, dir) = repo();
    let d = Path::new(&dir);
    std::fs::write(d.join("a.txt"), "hello\nworld\n").unwrap();
    std::fs::write(d.join("b.txt"), "staged\n").unwrap();
    sh(d, &["add", "b.txt"]);
    std::fs::create_dir(d.join("sub")).unwrap();
    std::fs::write(d.join("sub/new.txt"), "one\ntwo").unwrap();
    std::fs::write(d.join("bin.dat"), b"a\0b").unwrap();
    // A link isn't followed out of the repository.
    std::os::unix::fs::symlink("/etc/hosts", d.join("hosts")).unwrap();
    // From a subdirectory, the whole repository, whatever the repository's `diff.relative`.
    sh(d, &["config", "diff.relative", "true"]);
    let got = diff(&format!("{dir}/sub")).await.unwrap();
    assert_eq!(got.format, Some("diff"));
    let t = &got.text;
    assert!(
        t.contains("diff --git a/a.txt b/a.txt") && t.contains("+world"),
        "{t}"
    );
    assert!(
        t.contains("diff --git a/b.txt b/b.txt") && t.contains("+staged"),
        "{t}"
    );
    assert!(
        t.contains("diff --git a/sub/new.txt b/sub/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/sub/new.txt\n@@ -0,0 +1,2 @@\n+one\n+two\n\\ No newline at end of file\n"),
        "{t}"
    );
    assert!(
        t.contains("Binary files /dev/null and b/bin.dat differ"),
        "{t}"
    );
    assert!(!t.contains("hosts"), "{t}");
}

#[tokio::test]
async fn a_repository_without_a_commit_is_diffed_from_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().canonicalize().unwrap();
    sh(&d, &["init", "-q"]);
    std::fs::write(d.join("a.txt"), "hello\n").unwrap();
    sh(&d, &["add", "a.txt"]);
    let got = diff(d.to_str().unwrap()).await.unwrap();
    assert!(
        got.text.contains("new file mode") && got.text.contains("+hello"),
        "{got:?}"
    );
}

#[tokio::test]
async fn the_repositorys_own_programs_dont_run() {
    let (_tmp, dir) = repo();
    let d = Path::new(&dir);
    let marker = d.join("ran");
    let script = d.join("prog.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\ncat \"$1\"\n", marker.display()),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let s = script.to_str().unwrap();
    sh(d, &["config", "diff.external", s]);
    sh(d, &["config", "diff.x.textconv", s]);
    sh(d, &["config", "core.pager", s]);
    sh(d, &["config", "core.fsmonitor", s]);
    std::fs::write(d.join(".gitattributes"), "*.txt diff=x\n").unwrap();
    std::fs::write(d.join("a.txt"), "hello\nmore\n").unwrap();
    let got = diff(&dir).await.unwrap();
    assert!(got.text.contains("+more"), "{got:?}");
    assert!(!marker.exists());
}

#[tokio::test]
async fn a_long_diff_is_cut_at_a_line() {
    let (_tmp, dir) = repo();
    let d = Path::new(&dir);
    let long: String = (0..20_000).map(|i| format!("line {i}\n")).collect();
    std::fs::write(d.join("a.txt"), &long).unwrap();
    std::fs::write(d.join("untracked.txt"), "never shown\n").unwrap();
    let got = diff(&dir).await.unwrap();
    assert!(got.text.len() <= MAX_DIFF);
    assert!(
        got.text.ends_with(&format!("\n{CUT}\n")),
        "{}",
        &got.text[got.text.len() - 80..]
    );
    assert!(!got.text.contains("untracked.txt"));
}

#[test]
fn a_long_untracked_file_is_cut_at_a_line() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().canonicalize().unwrap();
    let text: String = "abcdefgh\n".repeat(MAX_UNTRACKED_FILE / 9 + 10);
    std::fs::write(d.join("big.txt"), &text).unwrap();
    let got = new_file(&d, "big.txt").unwrap();
    assert!(
        got.ends_with("+abcdefgh\n\\ The file is cut here.\n"),
        "{}",
        &got[got.len() - 60..]
    );
    assert!(std::fs::write(d.join("empty"), "").is_ok());
    assert_eq!(
        new_file(&d, "empty").unwrap(),
        "diff --git a/empty b/empty\nnew file mode 100644\n"
    );
    assert!(new_file(&d, "missing").is_none());
}

#[tokio::test]
async fn a_diff_of_bytes_that_arent_utf8_stays_within_its_bytes() {
    let (_tmp, dir) = repo();
    let d = Path::new(&dir);
    // Each byte grows to three once read as text (U+FFFD).
    let long: Vec<u8> = (0..30_000).flat_map(|_| *b"\xff\xfe\n").collect();
    std::fs::write(d.join("a.txt"), &long).unwrap();
    let got = diff(&dir).await.unwrap();
    assert!(got.text.len() <= MAX_DIFF, "{}", got.text.len());
    assert!(got.text.ends_with(&format!("\n{CUT}\n")));
}

#[test]
fn bound_cuts_at_a_line_within_the_bytes() {
    let mut short = "a\nb\n".to_owned();
    bound(&mut short);
    assert_eq!(short, "a\nb\n");
    let mut long = "\u{e9}\u{e9}\u{e9}\n".repeat(MAX_DIFF / 7 + 10);
    bound(&mut long);
    assert!(long.len() <= MAX_DIFF);
    assert!(long.ends_with(&format!("\u{e9}\n{CUT}\n")));
}

#[tokio::test]
async fn a_working_tree_elsewhere_isnt_read() {
    let (_tmp, dir) = repo();
    let other = tempfile::tempdir().unwrap();
    let o = other.path().canonicalize().unwrap();
    std::fs::write(o.join("secret.txt"), "not the session's\n").unwrap();
    sh(
        Path::new(&dir),
        &["config", "core.worktree", o.to_str().unwrap()],
    );
    assert_eq!(diff(&dir).await.unwrap(), Output::markdown(ELSEWHERE));
}

#[tokio::test]
async fn more_untracked_files_than_shown_say_the_diff_is_cut() {
    let (_tmp, dir) = repo();
    let d = Path::new(&dir);
    for i in 0..(MAX_UNTRACKED + 5) {
        std::fs::write(d.join(format!("n{i:03}.txt")), "x\n").unwrap();
    }
    let got = diff(&dir).await.unwrap();
    assert!(got.text.ends_with(&format!("{CUT}\n")), "{}", got.text);
    assert_eq!(got.text.matches("new file mode").count(), MAX_UNTRACKED);
}
