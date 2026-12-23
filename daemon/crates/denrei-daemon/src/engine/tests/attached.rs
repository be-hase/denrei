//! Sessions of terminals and the desktop app in a database of denrei 0.1.4, which followed
//! them by the agents' hooks: the daemon ends them as it starts.

use super::*;

/// The database of a denrei 0.1.4 daemon that was killed (`fixtures/state-0.1.4.sql`).
fn database(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("denrei.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(include_str!("../../../fixtures/state-0.1.4.sql"))
        .unwrap();
    path
}

fn started(db: &std::path::Path) -> (Engine, Vec<String>) {
    let mut e = Engine::new(Config::default(), Store::open(db).unwrap()).unwrap();
    let mut events = e.subscribe();
    e.end_attached_sessions();
    let mut ended = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let EventBody::SessionDisconnected { by, reason, detail } = ev.body {
            assert_eq!(by, Origin::Pc);
            assert_eq!(reason, Text::started_at_mac().english());
            assert_eq!(detail.unwrap()["code"], "started_at_mac");
            ended.push(ev.s);
        }
    }
    ended.sort();
    (e, ended)
}

#[test]
fn sessions_attached_by_an_earlier_version_end_as_the_daemon_starts() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path());
    let (e, ended) = started(&db);
    assert_eq!(
        ended,
        [
            "claude:approval",
            "claude:idle",
            "claude:running",
            "codex:cx"
        ]
    );
    // Each is still listed, ended, with nothing pending, and free to resume.
    let all = e.summaries();
    assert_eq!(all.len(), 5);
    for s in &all {
        assert!(!s.rc && s.synced, "{s:?}");
        assert_eq!(s.turn, TurnState::Idle, "{s:?}");
        assert!(e.sessions[&s.id].approvals.is_empty());
        let (agent, conv) = s.id.split_once(':').unwrap();
        let agent = if agent == "codex" {
            Agent::Codex
        } else {
            Agent::Claude
        };
        assert!(!e.conversation_held(agent, conv, None), "{}", s.id);
    }
    drop(e);
    // Once: the next start has none to end.
    let (e, ended) = started(&db);
    assert!(ended.is_empty(), "{ended:?}");
    assert_eq!(e.summaries().len(), 5);
}

#[test]
fn a_stop_that_waited_for_a_hook_is_over() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path());
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute(
            "UPDATE sessions SET stop_requested = 1 WHERE id = 'claude:running'",
            [],
        )
        .unwrap();
        c.execute(
            "UPDATE sessions SET turn_state = 'stopping' WHERE id = 'claude:off'",
            [],
        )
        .unwrap();
    }
    let (mut e, _) = started(&db);
    for sid in ["claude:running", "claude:off"] {
        assert_eq!(e.session(sid).unwrap().turn, TurnState::Idle, "{sid}");
        // An older app's Remove from List takes it.
        let close = cmd(CommandOp::SessionClose { s: sid.into() });
        let r = command(&mut e, "phone", &close);
        assert!(r.ok, "{r:?}");
    }
}
