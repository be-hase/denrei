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

/// However long they were idle, they stay listed from their end on: the hourly maintenance,
/// which runs as the daemon starts too, neither closes nor purges them before the user has
/// seen why they ended.
#[test]
fn sessions_ended_as_the_daemon_starts_stay_listed_from_then_on() {
    let dir = tempfile::tempdir().unwrap();
    let db = database(dir.path());
    let month_ago = now_ms() - 30 * 24 * 3600 * 1000;
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE sessions SET last_active_at = ?1 + rowid",
            [month_ago],
        )
        .unwrap();
    let order: Vec<String> = rusqlite::Connection::open(&db)
        .unwrap()
        .prepare("SELECT id FROM sessions WHERE rc = 1 ORDER BY last_active_at DESC")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let (mut e, ended) = started(&db);
    assert_eq!(ended.len(), 4);
    e.maintenance();
    // The one turned off a month ago goes, as it would have; the others stay, in the order
    // they were last used in.
    let listed: Vec<String> = e.summaries().into_iter().map(|s| s.id).collect();
    assert_eq!(listed, order);
    drop(e);
    // Across a restart, and for as long as any ended session.
    let (mut e, _) = started(&db);
    e.maintenance();
    assert_eq!(e.summaries().len(), 4);
    let week = Config::default().off_session_close_after.as_millis() as i64;
    for s in e.sessions.values_mut() {
        s.rec.last_active_at -= week + 1000;
    }
    e.maintenance();
    assert!(e.summaries().is_empty());
}
