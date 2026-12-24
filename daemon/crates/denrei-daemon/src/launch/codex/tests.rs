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
    let config = dir.join("config");
    std::fs::write(&config, "{\"id\":1,\"result\":{\"config\":{}}}\n").unwrap();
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
    *'"method":"config/read"'*) cat '{config}' ;;
    *'"method":"thread/start"'*) echo '{{"id":2,"result":{{"thread":{{"id":"r1"}}}}}}' ;;
    *'"method":"review/start"'*)
      echo '{{"id":3,"result":{{"turn":{{}},"reviewThreadId":"r1"}}}}'
      echo '{{"method":"item/completed","params":{{"threadId":"other","item":{{"type":"exitedReviewMode","review":"not this"}}}}}}'
      echo '{{"method":"item/completed","params":{{"threadId":"r1","item":{{"type":"exitedReviewMode","review":"- [P2] add subtracts"}}}}}}'
      ;;
  esac
done
"#,
            log = log.display(),
            config = config.display()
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
    // What the user's own profile keeps from being read isn't read.
    let own = json!({"config": {"default_permissions": "mine", "permissions": {
        "mine": {"extends": ":workspace", "filesystem": {"~/.aws": "deny", "~/out": "write"}}}}});
    std::fs::write(&config, format!("{}\n", json!({"id": 1, "result": own}))).unwrap();
    std::fs::remove_file(&log).unwrap();
    assert_eq!(review(&bin, cwd, "").await.unwrap(), "- [P2] add subtracts");
    let logged = std::fs::read_to_string(&log).unwrap();
    let start: Value = logged
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|m| m["method"] == "thread/start")
        .unwrap();
    assert!(start["params"].get("sandbox").is_none(), "{start}");
    let c = &start["params"]["config"];
    assert_eq!(
        c["permissions"][c["default_permissions"].as_str().unwrap()],
        json!({"filesystem": {":root": "read", "~/.aws": "deny", "~/out": "read"},
            "network": {"enabled": false}})
    );
    // Not where the directory isn't itself any more.
    assert_eq!(
        review(&bin, &format!("{cwd}/."), "").await,
        Err(Text::session_moved())
    );
}

#[test]
fn a_profile_that_cant_be_told_isnt_taken_for_none() {
    let read = |config: Value| reading_profile(&json!({"config": config}), "ours");
    assert_eq!(read(json!({})), Ok(None));
    assert_eq!(read(json!({"default_permissions": ":workspace"})), Ok(None));
    let p = |v: Value| json!({"default_permissions": "mine", "permissions": {"mine": v}});
    // Reads only some places, extends one there is no word of, or itself, or says what denrei
    // doesn't know.
    for v in [
        json!({"filesystem": {":minimal": "read"}}),
        json!({"extends": "gone"}),
        json!({"extends": "mine"}),
        json!({"extends": ":workspace", "filesystem": {"/a": "ask"}}),
    ] {
        assert_eq!(read(p(v.clone())), Err(()), "{v}");
    }
    // Codex didn't say which the user's is.
    let flags = json!({"default_permissions": "ours", "permissions": {"ours": {}, "mine": {}}});
    assert_eq!(read(flags), Err(()));
    assert!(read(p(json!({"filesystem": {":root": "read"}}))).is_ok_and(|p| p.is_some()));
}

/// A Codex from before `app-server daemon`: what to do is told, not how the command is used.
#[tokio::test]
async fn a_codex_too_old_to_have_a_resident_app_server_is_told_as_such() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("codex");
    let start = |version: &str| {
        let script = format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && echo 'codex-cli {version}' && exit\n\
             echo 'no such command' >&2; echo \"try '--help'.\" >&2; exit 2\n"
        );
        std::fs::write(&bin, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        start_local(&bin, "/")
    };
    let minimum = crate::owned::codex::CODEX_MINIMUM;
    assert_eq!(
        start("0.150.0").await,
        Err(Text::codex_too_old("0.150.0", minimum))
    );
    for other in ["0.180.0", "unknown"] {
        let why = Text::plain("try '--help'.");
        assert_eq!(start(other).await, Err(Text::app_server_failed(&why)));
    }
}
