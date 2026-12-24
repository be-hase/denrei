//! What is kept of a session's background tasks.

use denrei_proto::{TaskInfo, TaskOutput};

use crate::store::{Store, StoreOp, TASKS_KEPT, TaskRec};

fn rec(session: &str, id: &str, state: &str, ended_at: Option<i64>) -> StoreOp {
    StoreOp::Task(Box::new(TaskRec {
        session_id: session.into(),
        info: TaskInfo {
            id: id.into(),
            kind: "shell".into(),
            state: state.into(),
            title: "Serve the site".into(),
            command: Some("npm run dev".into()),
            started_at: Some(1),
            ended_at,
            exit: Some(0),
            ..TaskInfo::default()
        },
        output: ended_at.map(|_| TaskOutput {
            text: "ready".into(),
            truncated: true,
            binary: false,
            state: state.into(),
        }),
    }))
}

#[test]
fn the_latest_that_ended_are_kept_and_go_with_the_session() {
    let mut store = Store::open_in_memory().unwrap();
    store
        .apply(&[
            rec("s", "server", "running", None),
            rec("other", "x", "done", Some(0)),
        ])
        .unwrap();
    for i in 1..=TASKS_KEPT + 5 {
        store
            .apply(&[rec("s", &format!("t{i}"), "done", Some(i as i64))])
            .unwrap();
    }
    let kept = store.tasks("s").unwrap();
    assert_eq!(kept.len(), TASKS_KEPT + 1);
    assert!(kept.iter().any(|t| t.info.id == "server"));
    // The latest first, and whole.
    let last = kept.iter().find(|t| t.info.state == "done").unwrap();
    assert_eq!(last.info.id, format!("t{}", TASKS_KEPT + 5));
    assert_eq!(last.info.command.as_deref(), Some("npm run dev"));
    assert_eq!(last.output, None);
    let last = store.task("s", &last.info.id).unwrap().unwrap();
    assert!(
        last.output
            .as_ref()
            .is_some_and(|o| o.text == "ready" && o.truncated)
    );
    assert!(!kept.iter().any(|t| t.info.id == "t5"));
    let running = store.running_tasks().unwrap();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].info.id, "server");
    store.purge_session("s").unwrap();
    assert!(store.tasks("s").unwrap().is_empty());
    assert_eq!(store.tasks("other").unwrap().len(), 1);
}
