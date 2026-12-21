use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn custom(name: &str, source: &str, user_only: bool) -> Item {
    Item {
        name: name.into(),
        description: format!("{name} does things"),
        hint: None,
        source: Some(source.into()),
        user_only,
    }
}

fn listed_builtin(name: &str, description: &str) -> Item {
    Item {
        name: name.into(),
        description: description.into(),
        hint: None,
        source: None,
        user_only: false,
    }
}

/// An `initialize` answer shaped as Claude Code 2.1.353 gives it.
fn answer() -> Value {
    json!({
        "commands": [
            {"name": "compact", "description": "Free up context by summarizing the conversation so far",
             "argumentHint": "<optional custom summarization instructions>", "builtin": true,
             "hostLineRunsOwn": true},
            {"name": "denrei:off", "description": "(denrei) Disconnect this session", "argumentHint": ""},
            {"name": "clear", "description": "Start a new session with empty context",
             "argumentHint": "[name]", "aliases": ["reset", "new"], "builtin": true},
            {"name": "goal", "description": "Set a goal", "argumentHint": "", "builtin": true},
            {"name": "code-review", "description": "Review the current diff, at length",
             "argumentHint": "[target]", "builtin": true, "menuDescription": "Review code for bugs"},
            {"name": "deep-research", "description": "Deep research (dynamic workflow)",
             "builtin": true, "source": "workflow", "descriptionEnding": " (dynamic workflow)"},
            {"name": "__remote-workflow", "description": "internal", "builtin": true},
            {"name": "hello", "description": "Say hello", "argumentHint": "<name>", "source": "project"},
            {"name": "sub:deep", "description": "Go deep", "argumentHint": "", "source": "project"},
            {"name": "mine", "description": "Mine", "argumentHint": "", "source": "user"},
            {"name": "tools:fmt", "description": "(tools) Format the code", "argumentHint": ""},
            {"name": "tools:secret", "description": "(tools) Only for the user", "argumentHint": ""},
            {"name": "docx", "description": "Word files (claude.ai sync)", "argumentHint": "",
             "aliases": ["anthropic-skills:docx"], "source": "synced",
             "descriptionEnding": " (claude.ai sync)"},
            {"name": "hello", "description": "a second hello", "source": "user"},
            {"name": "bad name", "description": "spaces", "source": "user"},
            {"name": "-x", "description": "a flag", "source": "user"},
            {"description": "no name"},
        ],
        "models": [
            {"value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default (recommended)",
             "supportedEffortLevels": ["low"]},
            {"value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus 5.5",
             "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]},
            {"value": "fable", "resolvedModel": "claude-fable-5-2", "displayName": "Fable 5.2",
             "supportedEffortLevels": ["low", "ultra", "max"]},
            {"value": "sonnet", "displayName": " Sonnet\n5.5 "},
            {"value": "claude-opus-4-8", "resolvedModel": "claude-opus-4-8", "displayName": "Opus 4.8",
             "overflow": true},
            {"value": "--flag", "displayName": "A flag"},
            {"value": "haiku", "resolvedModel": "claude-opus-5-5", "displayName": "A second Opus"},
        ],
    })
}

/// A project with `hello` (the model may run it) and `sub:deep` (only the user), a user
/// command `mine` the model may not run, and plugin `tools` with `secret` only for the user.
fn files(dir: &Path) -> (PathBuf, PathBuf) {
    let project = dir.join("project");
    let cwd = project.join("app/src");
    let config = dir.join("claude-config");
    let write = |p: PathBuf, text: &str| {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    std::fs::create_dir_all(&cwd).unwrap();
    // A directory above the session's holds the project's commands.
    write(
        project.join(".claude/commands/hello.md"),
        "Say hello to $ARGUMENTS.\n",
    );
    write(
        project.join(".claude/commands/sub/deep.md"),
        "---\ndescription: Go deep\ndisable-model-invocation: true\n---\nGo deep.\n",
    );
    write(
        config.join("skills/mine/SKILL.md"),
        "---\nname: mine\ndisable-model-invocation: \"true\"\n---\n",
    );
    let plugin = dir.join("plugins/tools/1.0.0");
    write(
        plugin.join("skills/secret/SKILL.md"),
        "---\ndisable-model-invocation: true\n---\n",
    );
    write(
        plugin.join("commands/fmt.md"),
        "---\nallowed-tools: Bash\n---\n",
    );
    write(
        config.join("plugins/installed_plugins.json"),
        &json!({"version": 2, "plugins": {
            "tools@market": [{"scope": "user", "installPath": plugin}],
            "other@market": [{"scope": "user", "installPath": dir.join("nowhere")}],
        }})
        .to_string(),
    );
    (cwd, config)
}

#[test]
fn claudes_list_with_what_the_model_may_run() {
    let tmp = tempfile::tempdir().unwrap();
    let (cwd, config) = files(tmp.path());
    let items = parse_claude(&answer(), |name, source| {
        claude_file(&cwd, &config, name, source)
    })
    .unwrap();
    let got: Vec<(&str, Option<&str>, bool)> = items
        .iter()
        .map(|i| (i.name.as_str(), i.source.as_deref(), i.user_only))
        .collect();
    assert_eq!(
        got,
        [
            ("compact", None, false),
            ("clear", None, false),
            ("goal", None, false),
            ("code-review", None, false),
            ("hello", Some("project"), false),
            ("sub:deep", Some("project"), true),
            ("mine", Some("user"), true),
            ("tools:fmt", Some("plugin:tools"), false),
            ("tools:secret", Some("plugin:tools"), true),
            ("docx", Some("synced"), false),
        ]
    );
    let by = |n: &str| items.iter().find(|i| i.name == n).unwrap();
    assert_eq!(by("code-review").description, "Review code for bugs");
    assert_eq!(by("tools:fmt").description, "Format the code");
    assert_eq!(by("docx").description, "Word files");
    assert_eq!(by("hello").hint.as_deref(), Some("<name>"));
    assert_eq!(by("goal").hint, None);
    assert_eq!(parse_claude(&json!({"models": []}), |_, _| None), None);
}

#[test]
fn what_a_session_offers_devices() {
    let items = vec![
        listed_builtin("compact", "Compact it"),
        listed_builtin("goal", "Set a goal"),
        listed_builtin("code-review", "Review code"),
        custom("hello", "project", false),
        custom("sub:deep", "project", true),
    ];
    let offered = |launched| -> Vec<(String, String, Option<String>)> {
        offer(Agent::Claude, &items, launched)
            .into_iter()
            .map(|c| (c.name, c.run, c.why))
            .collect()
    };
    let s = |n: &str, run: &str, why: Option<&str>| {
        (n.to_owned(), run.to_owned(), why.map(str::to_owned))
    };
    assert_eq!(
        offered(true),
        [
            s("compact", "daemon", None),
            s("context", "daemon", None),
            s("usage", "daemon", None),
            s("model", "settings", None),
            s("effort", "settings", None),
            s("clear", "new_session", None),
            s("code-review", "agent", None),
            s("hello", "agent", None),
            s("sub:deep", "none", Some("user_only")),
        ]
    );
    // At the Mac: what changes the session is the launched sessions' only.
    assert_eq!(
        offered(false),
        [
            s("compact", "none", Some("launched_only")),
            s("context", "daemon", None),
            s("usage", "daemon", None),
            s("model", "none", Some("launched_only")),
            s("effort", "none", Some("launched_only")),
            s("clear", "none", Some("launched_only")),
            s("code-review", "agent", None),
            s("hello", "agent", None),
            s("sub:deep", "none", Some("user_only")),
        ]
    );
    let all = offer(Agent::Claude, &items, true);
    // The agent's description wins over the table's; the table's stands in.
    assert_eq!(all[0].description, "Compact it");
    assert_eq!(all[1].description, "Show current context usage");
    assert_eq!(all[0].kind, "builtin");
    assert_eq!(all[7].kind, "custom");
    assert_eq!(all[7].source.as_deref(), Some("project"));
    assert!(runs_in_agent(Agent::Claude, &items, "hello"));
    assert!(runs_in_agent(Agent::Claude, &items, "code-review"));
    for not in ["sub:deep", "compact", "model", "goal", "nope"] {
        assert!(!runs_in_agent(Agent::Claude, &items, not), "{not}");
    }
    // Codex: its skills, and the device's own built-ins.
    let skills = vec![custom("cgreet", "repo", false)];
    let codex: Vec<_> = offer(Agent::Codex, &skills, false)
        .into_iter()
        .map(|c| (c.name, c.run, c.why))
        .collect();
    assert_eq!(
        codex,
        [
            s("model", "none", Some("launched_only")),
            s("new", "none", Some("launched_only")),
            s("cgreet", "agent", None),
        ]
    );
}

#[test]
fn the_list_is_bounded() {
    let mut long = custom("long", "user", false);
    long.description = format!("a\nb\t{}", "x".repeat(500));
    long.hint = Some("h".repeat(500));
    let many: Vec<Item> = std::iter::once(long)
        .chain((0..300).map(|i| custom(&format!("c{i}"), "user", false)))
        .collect();
    let out = offer(Agent::Claude, &many, true);
    assert_eq!(out.len(), MAX_ENTRIES);
    let long = out.iter().find(|c| c.name == "long").unwrap();
    assert!(long.description.starts_with("a b xxx"));
    assert_eq!(long.description.chars().count(), MAX_DESCRIPTION);
    assert!(long.description.ends_with('…'));
    assert_eq!(long.hint.as_ref().unwrap().chars().count(), MAX_HINT);
    // Long descriptions: fewer entries fit the bytes.
    let wide: Vec<Item> = (0..200)
        .map(|i| {
            let mut c = custom(&format!("w{i}"), "user", false);
            c.description = "\u{1d11e}".repeat(MAX_DESCRIPTION);
            c
        })
        .collect();
    let out = offer(Agent::Claude, &wide, true);
    assert!(serde_json::to_vec(&out).unwrap().len() <= MAX_LIST_BYTES);
    assert!(out.len() < 200 && out[0].name == "compact");
}

#[test]
fn names_arguments_and_the_text_delivered() {
    for ok in [
        "hello",
        "sub:deep",
        "code-review",
        "a.b_c",
        &"a".repeat(MAX_NAME),
    ] {
        assert!(valid_name(ok), "{ok}");
    }
    for bad in [
        "",
        "-x",
        "a b",
        "a/b",
        "é",
        "a\n",
        &"a".repeat(MAX_NAME + 1),
    ] {
        assert!(!valid_name(bad), "{bad:?}");
    }
    assert!(valid_args("keep the API decisions; \"quoted\" $HOME `x`"));
    assert!(valid_args(&"é".repeat(MAX_ARGS)));
    for bad in ["a\nb", "a\tb", "\u{1b}[31m", &"a".repeat(MAX_ARGS + 1)] {
        assert!(!valid_args(bad), "{bad:?}");
    }
    assert_eq!(
        command_text(Agent::Claude, "hello", " Carol "),
        "/hello Carol"
    );
    assert_eq!(command_text(Agent::Claude, "compact", ""), "/compact");
    assert_eq!(
        command_text(Agent::Codex, "cgreet", "Frank"),
        "$cgreet Frank"
    );
}

#[test]
fn front_matter_is_read_as_yaml() {
    let fm = |t: &str| parse_front_matter(t);
    assert_eq!(
        fm("---\ndisable-model-invocation: true\n---\nbody"),
        Some(FrontMatter {
            disable_model_invocation: true
        })
    );
    let yes = Some(FrontMatter {
        disable_model_invocation: true,
    });
    let no = Some(FrontMatter::default());
    // YAML: a true with a comment after it, in CRLF lines, after a byte order mark; the
    // string `true`, but no other string.
    assert_eq!(
        fm("\u{feff}---\r\ndisable-model-invocation: TRUE # only me\r\n---\r\n"),
        yes
    );
    assert_eq!(fm("---\ndisable-model-invocation: \"true\"\n...\n"), yes);
    assert_eq!(fm("---\ndisable-model-invocation: 'TRUE'\n---\n"), no);
    assert_eq!(fm("---\ndisable-model-invocation: yes\n---\n"), no);
    // Only the top-level key, and the first document.
    assert_eq!(
        fm("---\nmeta:\n  disable-model-invocation: true\n---\n"),
        no
    );
    assert_eq!(
        fm("---\nlist: [a, {disable-model-invocation: true}]\nname: x\n---\n"),
        no
    );
    assert_eq!(
        fm("---\n? [a]\n: x\ndisable-model-invocation: true\n---\n"),
        yes
    );
    // Not YAML: none.
    assert_eq!(fm("---\ndisable-model-invocation: [true\n---\n"), None);
    assert_eq!(
        fm("---\ndisable-model-invocation: false\n---\n"),
        Some(FrontMatter::default())
    );
    // Not front matter: unclosed, or not at the start.
    assert_eq!(fm("---\ndisable-model-invocation: true\n"), None);
    assert_eq!(fm("text\n---\ndisable-model-invocation: true\n---\n"), None);
}

#[test]
fn command_files_are_read_only_inside_their_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let base = dir.join("config");
    let commands = base.join("commands");
    std::fs::create_dir_all(&commands).unwrap();
    let only_me = "---\ndisable-model-invocation: true\n---\n";
    // `.md` goes after the whole name.
    std::fs::write(commands.join("v1.2.md"), only_me).unwrap();
    let (file, root) = claude_file(&dir, &base, "v1.2", "user").unwrap();
    assert_eq!(file, commands.join("v1.2.md"));
    assert!(front_matter(&file, &root).unwrap().disable_model_invocation);
    // No name part that leaves the directory.
    assert_eq!(claude_file(&dir, &base, "..:x", "user"), None);
    assert_eq!(claude_file(&dir, &base, "a::b", "user"), None);
    // A link out of the directory isn't followed.
    std::fs::write(dir.join("outside.md"), only_me).unwrap();
    std::os::unix::fs::symlink(dir.join("outside.md"), commands.join("out.md")).unwrap();
    let (file, root) = claude_file(&dir, &base, "out", "user").unwrap();
    assert_eq!(front_matter(&file, &root), None);
    // A pipe isn't waited on.
    let fifo = commands.join("pipe.md");
    let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: mkfifo only reads the path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    assert_eq!(front_matter(&fifo, &base), None);
}

#[test]
fn claudes_models() {
    let got = parse_claude_models(&answer()).unwrap();
    let names: Vec<(&str, &str)> = got
        .iter()
        .map(|m| (m.model.as_str(), m.name.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("claude-opus-5-5", "Opus 5.5"),
            ("claude-fable-5-2", "Fable 5.2"),
            ("sonnet", "Sonnet5.5"),
        ]
    );
    assert_eq!(got[0].efforts, ["low", "medium", "high", "xhigh", "max"]);
    // Only the levels denrei passes.
    assert_eq!(got[1].efforts, ["low", "max"]);
    assert!(got[2].efforts.is_empty() && got.iter().all(|m| m.default_effort.is_none()));
    assert_eq!(parse_claude_models(&json!({"commands": []})), None);
}

#[test]
fn codex_skills_parsed() {
    let result = json!({"data": [{"cwd": "/w", "errors": [], "skills": [
        {"name": "cgreet", "description": "Greets", "scope": "repo", "enabled": true,
         "interface": {"shortDescription": "Greet someone"}},
        {"name": "denrei:on", "description": "rc on", "scope": "user", "enabled": true,
         "pluginId": "denrei@denrei"},
        {"name": "off", "description": "disabled", "scope": "user", "enabled": false},
        {"name": "browse", "description": "Browse", "scope": "user", "enabled": true,
         "pluginId": "browser@openai-bundled"},
        {"name": "sys", "description": "System skill", "scope": "system"},
        {"name": "cgreet", "description": "again", "scope": "user", "enabled": true},
    ]}]});
    let got: Vec<(String, String, String)> = parse_codex(&result)
        .unwrap()
        .into_iter()
        .map(|i| (i.name, i.source.unwrap(), i.description))
        .collect();
    let s = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
    assert_eq!(
        got,
        [
            s("cgreet", "repo", "Greet someone"),
            s("browse", "plugin:browser", "Browse"),
            s("sys", "system", "System skill"),
        ]
    );
    assert_eq!(parse_codex(&json!({"data": []})), None);
    assert_eq!(parse_codex(&json!({"skills": []})), Some(vec![]));
}

/// A fake agent: a shell script running `body`.
fn fake(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join("agent");
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[tokio::test]
async fn claude_answers_initialize_and_is_ended() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let args = dir.join("args");
    let reply = json!({"type": "control_response", "response": {"subtype": "success",
        "request_id": "r1", "response": {"commands": [{"name": "hello", "source": "project"}]}}});
    // It answers what it reads, then waits for more input: the daemon ends it.
    let bin = fake(
        &dir,
        &format!(
            "echo \"$@\" > '{a}'; pwd >> '{a}'; read line; echo \"$line\" >> '{a}'\n\
             echo '{{\"type\":\"system\",\"subtype\":\"init\"}}'; echo 'not json'\n\
             echo '{reply}'\nexec sleep 30",
            a = args.display()
        ),
    );
    let started = std::time::Instant::now();
    let got = claude_initialize(&bin, &dir).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(got["commands"][0]["name"], "hello");
    let seen = std::fs::read_to_string(&args).unwrap();
    let lines: Vec<&str> = seen.lines().collect();
    assert_eq!(
        lines[0],
        "-p --no-session-persistence --input-format stream-json --output-format stream-json \
         --verbose --strict-mcp-config --settings {\"disableAllHooks\":true}"
    );
    assert_eq!(lines[1], dir.to_str().unwrap());
    let request: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(request["request"]["subtype"], "initialize");
    // One that exits without answering.
    let bin = fake(&dir, "echo 'Not logged in' >&2; exit 1");
    assert_eq!(
        claude_initialize(&bin, &dir).await.unwrap_err(),
        "claude didn't answer initialize"
    );
}

#[tokio::test]
async fn reports_and_their_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let cwd = dir.to_str().unwrap();
    let uuid = "b3372839-fda9-47d8-b7f2-3e6aa5b5761c";
    let args = dir.join("args");
    let bin = fake(
        &dir,
        &format!(
            "echo \"$@\" > '{a}'; pwd >> '{a}'\n\
             printf '%s\\n' '{{\"type\":\"result\",\"is_error\":false,\"result\":\"## Context Usage\\n\\n27.7k\"}}'",
            a = args.display()
        ),
    );
    assert_eq!(
        claude_report(&bin, "context", Some(uuid), cwd)
            .await
            .unwrap(),
        "## Context Usage\n\n27.7k"
    );
    assert_eq!(
        std::fs::read_to_string(&args).unwrap(),
        format!(
            "-p --no-session-persistence --output-format json --strict-mcp-config --settings \
             {{\"disableAllHooks\":true}} --resume {uuid} --fork-session /context\n{cwd}\n"
        )
    );
    claude_report(&bin, "usage", None, cwd).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&args).unwrap(),
        "-p --no-session-persistence --output-format json --strict-mcp-config --settings \
         {\"disableAllHooks\":true} /usage\n/\n"
    );
    // Nothing is run for a session id that isn't a UUID, or a directory that moved.
    std::fs::remove_file(&args).unwrap();
    assert_eq!(
        claude_report(&bin, "context", Some("--x"), cwd).await,
        Err(Text::session_not_uuid())
    );
    assert_eq!(
        claude_report(&bin, "context", Some(uuid), &format!("{cwd}/gone")).await,
        Err(Text::session_moved())
    );
    assert!(!args.exists());
    // An error result, a failure with no result, an empty result.
    let bin = fake(
        &dir,
        "printf '%s\\n' '{\"type\":\"result\",\"is_error\":true,\"result\":\"No conversation found\\nmore\"}'",
    );
    assert_eq!(
        claude_report(&bin, "context", Some(uuid), cwd).await,
        Err(Text::plain("No conversation found"))
    );
    let bin = fake(&dir, "echo 'first' >&2; echo 'Not logged in' >&2; exit 1");
    assert_eq!(
        claude_report(&bin, "usage", None, cwd).await,
        Err(Text::plain("Not logged in"))
    );
    let bin = fake(&dir, "echo '{\"type\":\"result\",\"result\":\" \"}'");
    assert_eq!(
        claude_report(&bin, "usage", None, cwd).await,
        Err(Text::nothing_said())
    );
}

#[tokio::test]
async fn what_a_command_left_running_is_killed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let pid = dir.join("pid");
    let bin = fake(
        &dir,
        &format!("sleep 30 & echo $! > '{}'; wait", pid.display()),
    );
    let got = run_lines(
        &bin,
        &[],
        &dir,
        Vec::new(),
        Duration::from_secs(2),
        None,
        None,
        |_| Flow::Next,
    )
    .await;
    assert_eq!(got.err().as_deref(), Some("it took too long"));
    assert_gone(&pid);
}

/// The process whose pid is in file `pid` is gone, soon.
fn assert_gone(pid: &Path) {
    let child: i32 = std::fs::read_to_string(pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let gone = (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(child, 0) != 0 }
    });
    assert!(gone, "the command's child still runs");
}

#[tokio::test]
async fn what_holds_the_error_output_after_the_command_exits_is_killed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let pid = dir.join("pid");
    // The command exits at once; what it left keeps its error output open.
    let bin = fake(
        &dir,
        &format!(
            "sleep 30 >/dev/null & echo $! > '{}'; exit 0",
            pid.display()
        ),
    );
    let started = std::time::Instant::now();
    let got = run_lines(
        &bin,
        &[],
        &dir,
        Vec::new(),
        Duration::from_secs(5),
        None,
        None,
        |_| Flow::Next,
    )
    .await;
    assert_eq!(got.err().as_deref(), Some("it took too long"));
    assert!(started.elapsed() < Duration::from_secs(8));
    assert_gone(&pid);
}

#[tokio::test]
async fn a_cancelled_command_is_ended_and_reaped() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let pid = dir.join("pid");
    let bin = fake(&dir, &format!("echo $$ > '{}'; sleep 30", pid.display()));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let flag = || cancel.load(std::sync::atomic::Ordering::SeqCst);
    let run = run_lines(
        &bin,
        &[],
        &dir,
        Vec::new(),
        Duration::from_secs(20),
        None,
        Some(&flag),
        |_| Flow::Next,
    );
    // Withdrawn once it has started.
    let stop = async {
        while std::fs::read_to_string(&pid).map_or(true, |p| !p.ends_with('\n')) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        std::time::Instant::now()
    };
    let (got, at) = tokio::join!(run, stop);
    assert_eq!(got.err().as_deref(), Some("withdrawn"));
    assert!(at.elapsed() < Duration::from_secs(3));
    assert_gone(&pid);
}

#[tokio::test]
async fn codex_skills_over_app_server() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let log = dir.join("log");
    // Answers initialize, then skills/list, reading one request at a time.
    let bin = fake(
        &dir,
        &format!(
            "echo \"$@\" >> '{l}'\n\
             read a; echo \"$a\" >> '{l}'; echo '{{\"id\":0,\"result\":{{}}}}'\n\
             read b; echo \"$b\" >> '{l}'; read c; echo \"$c\" >> '{l}'\n\
             echo '{{\"method\":\"note\"}}'\n\
             echo '{{\"id\":1,\"result\":{{\"data\":[{{\"skills\":[{{\"name\":\"cgreet\",\"scope\":\"repo\"}}]}}]}}}}'\n\
             exec sleep 30",
            l = log.display()
        ),
    );
    let got = codex_skills(&bin, "/w/repo").await.unwrap();
    assert_eq!(parse_codex(&got).unwrap()[0].name, "cgreet");
    let seen = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = seen.lines().collect();
    assert_eq!(lines[0], "app-server");
    let m = |i: usize| serde_json::from_str::<Value>(lines[i]).unwrap();
    assert_eq!(
        (m(1)["method"].clone(), m(1)["id"].clone()),
        (json!("initialize"), json!(0))
    );
    assert_eq!(m(2)["method"], "initialized");
    assert_eq!(m(3)["method"], "skills/list");
    assert_eq!(m(3)["params"], json!({"cwds": ["/w/repo"]}));
    let bin = fake(
        &dir,
        "read a; echo '{\"id\":0,\"error\":{\"message\":\"no\"}}'",
    );
    assert!(
        codex_skills(&bin, "/w")
            .await
            .unwrap_err()
            .starts_with("initialize: ")
    );
}

/// Lists read by a fake that counts its reads and answers with `answers` in turn (the last
/// one again once they run out).
fn counted(answers: Vec<Result<Vec<Item>, String>>) -> (Lists, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let (count, answers) = (n.clone(), Arc::new(answers));
    let l = Lists::with_fetch(Arc::new(move |_, _| {
        let i = count.fetch_add(1, Ordering::SeqCst);
        let answer = answers[i.min(answers.len() - 1)].clone();
        Box::pin(async move { answer })
    }));
    (l, n)
}

#[tokio::test(start_paused = true)]
async fn lists_are_cached_by_agent_and_directory() {
    let a = vec![custom("a", "user", false)];
    let b = vec![custom("b", "user", false)];
    let (l, reads) = counted(vec![Ok(a.clone()), Err("boom".into()), Ok(b.clone())]);
    assert!(l.cached(Agent::Claude, "/w").is_none());
    assert_eq!(l.get(Agent::Claude, "/w").await.unwrap().items, a);
    assert_eq!(l.get(Agent::Claude, "/w").await.unwrap().items, a);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    // Another directory, or agent, is read for itself; a failure there is an error, tried
    // again only after RETRY.
    assert_eq!(l.get(Agent::Claude, "/v").await.unwrap_err(), "boom");
    assert!(l.cached(Agent::Codex, "/w").is_none());
    tokio::time::advance(RETRY - Duration::from_secs(1)).await;
    assert_eq!(l.get(Agent::Claude, "/v").await.unwrap_err(), "it failed");
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(l.get(Agent::Claude, "/v").await.unwrap().items, b);
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    // Old: read again.
    tokio::time::advance(FRESH).await;
    assert_eq!(l.get(Agent::Claude, "/w").await.unwrap().items, b);
    assert_eq!(reads.load(Ordering::SeqCst), 4);
    // A failed read keeps what was read before.
    let (l, _) = counted(vec![Ok(a.clone()), Err("boom".into())]);
    l.get(Agent::Claude, "/w").await.unwrap();
    tokio::time::advance(FRESH).await;
    assert_eq!(l.get(Agent::Claude, "/w").await.unwrap().items, a);
}

#[tokio::test(start_paused = true)]
async fn the_cache_is_bounded() {
    let (l, _) = counted(vec![Ok(vec![])]);
    for i in 0..MAX_CACHED + 5 {
        l.get(Agent::Claude, &format!("/d{i}")).await.unwrap();
        tokio::time::advance(Duration::from_millis(1)).await;
    }
    assert_eq!(l.state().len(), MAX_CACHED);
    // The oldest went first.
    assert!(l.cached(Agent::Claude, "/d0").is_none());
    assert!(
        l.cached(Agent::Claude, &format!("/d{}", MAX_CACHED + 4))
            .is_some()
    );
}
