//! Ported from `tests/test-chat-tasks.ts`.

use serde_json::json;

use crate::model::task_dock::{
    docked_task_list, format_task_duration, format_task_tokens, goal_status_label, task_snapshot,
    TaskDockState, TaskSource, TaskStatus,
};
use crate::model::timeline::draws_task_card;

#[test]
fn task_card_drawing_rules_match_oracle() {
    assert!(!draws_task_card("todo"));
    assert!(!draws_task_card("TodoWrite"));
    assert!(draws_task_card("create_goal"));
    assert!(draws_task_card("update_goal_task"));
    assert!(!draws_task_card("get_goal"));
    assert!(!draws_task_card("bash"));
}

#[test]
fn pi_todo_snapshot_progress_labels_and_deltas() {
    let pi_tasks = json!([
        { "id": 1, "subject": "write the parser", "status": "completed" },
        { "id": 2, "subject": "write tests", "status": "in_progress", "activeForm": "writing tests" },
        { "id": 3, "subject": "the deleted one", "status": "deleted" },
        { "id": 4, "subject": "waiting", "status": "pending" }
    ]);
    let details = json!({ "action": "list", "tasks": pi_tasks, "nextId": 5 });
    let pi = task_snapshot("todo", None, Some(&details)).expect("pi snapshot");

    assert_eq!(pi.source, TaskSource::Todo);
    assert_eq!(pi.tasks.len(), 3);
    assert!(pi.tasks.iter().all(|t| t.label != "the deleted one"));
    assert_eq!(pi.progress(), (1, 3));
    assert_eq!(pi.tasks[1].display_label(), "writing tests");
    assert_eq!(pi.tasks[2].display_label(), "waiting");
    assert_eq!(pi.title(), "To do");

    // Running todo with only args has no list yet.
    assert!(task_snapshot(
        "todo",
        Some(&json!({ "action": "create", "subject": "x" })),
        None
    )
    .is_none());

    // Delta alone is not a list.
    assert!(task_snapshot(
        "todo",
        Some(&json!({ "action": "update", "id": 1, "status": "completed" })),
        None
    )
    .is_none());
}

#[test]
fn claude_todowrite_snapshot_and_unknown_shape_handling() {
    let args = json!({
        "todos": [
            { "content": "Read the docs", "status": "completed", "activeForm": "Reading the docs" },
            { "content": "Write the card", "status": "in_progress", "activeForm": "Writing the card" },
            { "content": "Ship it", "status": "pending" }
        ]
    });
    let claude = task_snapshot("TodoWrite", Some(&args), None).expect("claude snapshot");
    assert_eq!(claude.source, TaskSource::TodoWrite);
    assert_eq!(claude.tasks.len(), 3);
    assert_eq!(claude.progress(), (1, 3));
    assert_eq!(claude.tasks[1].display_label(), "Writing the card");

    assert!(task_snapshot("TodoWrite", Some(&json!({ "todos": "nope" })), None).is_none());
}

#[test]
fn goal_snapshot_and_status_labels_match_oracle() {
    let details = json!({
        "version": 3,
        "goal": {
            "id": "g1",
            "objective": "wire the task list into chat",
            "status": "active",
            "usage": { "tokensUsed": 12345, "activeSeconds": 750 },
            "taskList": {
                "tasks": [
                    { "id": "a", "title": "parse three sources", "status": "complete" },
                    { "id": "b", "title": "draw the card", "status": "pending" },
                    { "id": "c", "title": "write the docs", "status": "skipped" }
                ]
            }
        }
    });
    let goal = task_snapshot("update_goal_task", None, Some(&details)).expect("goal snapshot");
    assert_eq!(goal.source, TaskSource::Goal);
    assert_eq!(
        goal.goal.as_ref().map(|g| g.objective.as_str()),
        Some("wire the task list into chat")
    );
    assert_eq!(goal.goal.as_ref().and_then(|g| g.tokens_used), Some(12345));
    assert_eq!(goal.tasks[0].label, "parse three sources");
    assert_eq!(goal.tasks[2].status, TaskStatus::Skipped);
    assert_eq!(goal.progress(), (1, 3));
    assert_eq!(goal.title(), "Goal");

    assert!(task_snapshot("get_goal", None, Some(&details)).is_some());
    assert_eq!(goal_status_label("reticulating"), "reticulating");
    assert_eq!(goal_status_label("active"), "In progress");
    assert_eq!(goal_status_label("paused"), "Paused");
    assert_eq!(goal_status_label("budget_limited"), "Out of budget");
    assert_eq!(goal_status_label("complete"), "Completed");
}

#[test]
fn dock_selection_open_goal_wins_and_completed_goal_falls_back() {
    let open_goal = task_snapshot(
        "create_goal",
        None,
        Some(&json!({
            "goal": {
                "objective": "goal one",
                "status": "active",
                "taskList": { "tasks": [{ "id": "a", "title": "A", "status": "pending" }] }
            }
        })),
    )
    .unwrap();
    let later_todo = task_snapshot(
        "TodoWrite",
        Some(&json!({ "todos": [{ "content": "Later todo", "status": "pending" }] })),
        None,
    )
    .unwrap();

    let picked = docked_task_list(&[open_goal, later_todo]).expect("docked");
    assert_eq!(
        picked.goal.as_ref().map(|g| g.objective.as_str()),
        Some("goal one")
    );

    let closed_goal = task_snapshot(
        "update_goal",
        None,
        Some(&json!({
            "goal": {
                "objective": "a finished goal",
                "status": "complete",
                "taskList": { "tasks": [{ "id": "a", "title": "A", "status": "complete" }] }
            }
        })),
    )
    .unwrap();
    let fallback_todo = task_snapshot(
        "TodoWrite",
        Some(&json!({ "todos": [{ "content": "Still here", "status": "pending" }] })),
        None,
    )
    .unwrap();
    let docked_after_close = docked_task_list(&[closed_goal, fallback_todo]).expect("fallback");
    assert_eq!(docked_after_close.source, TaskSource::TodoWrite);
}

#[test]
fn emptied_todo_list_docks_nothing_and_does_not_resurrect_older_list() {
    // Oracle test-chat-tasks.ts:288-292:
    //   const emptied = [
    //     row('t3', { name: 'TodoWrite', args: { todos: [{ content: 'Gone', status: 'completed' }] } }),
    //     row('t4', { name: 'TodoWrite', args: { todos: [] } })
    //   ]
    //   expect('an emptied list docks nothing', dockedTaskList(emptied) === null)
    let older = task_snapshot(
        "TodoWrite",
        Some(&json!({ "todos": [{ "content": "Gone", "status": "completed" }] })),
        None,
    )
    .unwrap();
    let empty = task_snapshot("TodoWrite", Some(&json!({ "todos": [] })), None).unwrap();

    // Stateful dock handles emptying:
    let mut state = TaskDockState::default();
    state.observe(older.clone());
    state.observe(empty.clone());
    assert_eq!(state.current(), None);

    // Pure `docked_task_list` MUST also return None instead of resurrecting `older`.
    assert_eq!(
        docked_task_list(&[older, empty]),
        None,
        "an emptied TodoWrite must not resurrect an older non-empty todo list"
    );

    let newest = task_snapshot(
        "TodoWrite",
        Some(&json!({ "todos": [{ "content": "New", "status": "pending" }] })),
        None,
    )
    .unwrap();
    assert!(docked_task_list(&[newest]).is_some());
}

#[test]
fn task_token_and_duration_formatting_matches_oracle() {
    assert_eq!(format_task_tokens(950), "950");
    assert_eq!(format_task_tokens(12_345), "12k");
    // Oracle test-chat-tasks.ts:399: formatTaskTokens(1_250) === '1.3k'
    assert_eq!(format_task_tokens(1_250), "1.3k");
    assert_eq!(format_task_tokens(2_400_000), "2.4m");

    assert_eq!(format_task_duration(45), "45s");
    let d750 = format_task_duration(750);
    assert!(d750 == "13m" || d750 == "12m", "got {d750}");
    assert_eq!(format_task_duration(4_800), "1h 20m");
}
