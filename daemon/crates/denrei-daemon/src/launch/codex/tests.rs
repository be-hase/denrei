use super::*;

#[test]
fn a_review_is_of_the_changes_or_the_instructions_given() {
    assert_eq!(review_target("  "), json!({"type": "uncommittedChanges"}));
    assert_eq!(
        review_target(" only the parser "),
        json!({"type": "custom", "instructions": "only the parser"})
    );
}

/// A fake `codex app-server` that answers as Codex does: a thread, then a review.
#[tokio::test]
async fn a_review_runs_on_a_thread_of_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let log = dir.join("log");
    let bin = dir.join("codex");
    std::fs::write(
        &bin,
        format!(
            r#"#!/bin/sh
echo "$@" >> '{log}'
while IFS= read -r line; do
  echo "$line" >> '{log}'
  case $line in
    *'"method":"initialize"'*) echo '{{"id":0,"result":{{}}}}' ;;
    *'"method":"thread/start"'*) echo '{{"id":1,"result":{{"thread":{{"id":"r1"}}}}}}' ;;
    *'"method":"review/start"'*)
      echo '{{"id":2,"result":{{"turn":{{}},"reviewThreadId":"r1"}}}}'
      echo '{{"method":"item/completed","params":{{"threadId":"other","item":{{"type":"exitedReviewMode","review":"not this"}}}}}}'
      echo '{{"method":"item/completed","params":{{"threadId":"r1","item":{{"type":"exitedReviewMode","review":"- [P2] add subtracts"}}}}}}'
      ;;
  esac
done
"#,
            log = log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cwd = dir.to_str().unwrap();
    assert_eq!(review(&bin, cwd, "").await.unwrap(), "- [P2] add subtracts");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.starts_with("app-server --disable hooks\n"),
        "{logged}"
    );
    assert!(
        logged.contains(r#""ephemeral":true"#) && logged.contains(r#""sandbox":"read-only""#),
        "{logged}"
    );
    assert!(logged.contains(r#""approvalPolicy":"never""#), "{logged}");
    assert!(
        logged.contains(r#""target":{"type":"uncommittedChanges"}"#),
        "{logged}"
    );
    // Not where the directory isn't itself any more.
    assert_eq!(
        review(&bin, &format!("{cwd}/."), "").await,
        Err(Text::session_moved())
    );
}
