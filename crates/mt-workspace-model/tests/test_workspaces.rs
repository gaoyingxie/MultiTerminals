//! Port of `tests/test-workspaces.ts` plus boundary checks.

use mt_workspace_model::reorder::reorder;
use mt_workspace_model::workspaces::*;

fn ws(id: &str, name: &str) -> WorkspaceRecord {
    WorkspaceRecord {
        id: id.into(),
        name: name.into(),
        collapsed: false,
    }
}

fn p(id: &str, workspace_id: Option<&str>) -> ProjectRecord {
    ProjectRecord {
        id: id.into(),
        name: id.into(),
        path: format!("C:\\{id}"),
        collapsed: false,
        workspace_id: workspace_id.map(str::to_string),
    }
}

fn workspaces() -> Vec<WorkspaceRecord> {
    vec![ws("w_a", "A"), ws("w_b", "B")]
}

fn ids(items: &[ProjectRecord]) -> String {
    items.iter().map(|i| i.id.as_str()).collect()
}

fn groups(items: &[ProjectRecord]) -> String {
    items
        .iter()
        .map(|i| i.workspace_id.as_deref().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

// --- groupProjects is the one funnel ---

#[test]
fn every_project_ends_up_under_a_workspace_that_exists() {
    let out = group_projects(&[p("p1", Some("w_b")), p("p2", Some("w_a"))], &workspaces());
    assert_eq!(ids(&out), "p2p1");
    assert_eq!(groups(&out), "w_a w_b");
}

#[test]
fn a_project_with_no_workspace_is_folded_into_the_first_one_not_dropped() {
    let out = group_projects(
        &[p("p1", None), p("p2", Some("w_gone")), p("p3", Some("w_b"))],
        &workspaces(),
    );
    assert_eq!(ids(&out), "p1p2p3");
    assert_eq!(groups(&out), "w_a w_a w_b");
}

#[test]
fn grouping_is_stable_within_a_group() {
    let out = group_projects(
        &[
            p("p3", Some("w_a")),
            p("p1", Some("w_a")),
            p("p2", Some("w_a")),
        ],
        &workspaces(),
    );
    assert_eq!(ids(&out), "p3p1p2");
}

#[test]
fn an_empty_wait_of_workspaces_is_refused_rather_than_guessed_at() {
    let input = [p("p1", None)];
    assert_eq!(group_projects(&input, &[]), input);
}

#[test]
fn group_projects_preserves_extra_fields_through_the_trait() {
    #[derive(Clone, PartialEq, Debug)]
    struct Rich {
        id: String,
        workspace_id: Option<String>,
        git_branch: Option<String>,
        dirty: bool,
    }
    impl ProjectLike for Rich {
        fn id(&self) -> &str {
            &self.id
        }
        fn workspace_id(&self) -> Option<&str> {
            self.workspace_id.as_deref()
        }
        fn set_workspace_id(&mut self, workspace_id: Option<String>) {
            self.workspace_id = workspace_id;
        }
    }
    let rich = Rich {
        id: "p1".into(),
        workspace_id: Some("stale".into()),
        git_branch: Some("main".into()),
        dirty: true,
    };
    let out = group_projects(&[rich], &workspaces());
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].workspace_id.as_deref(), Some("w_a"));
    assert_eq!(out[0].git_branch.as_deref(), Some("main"));
    assert!(out[0].dirty);

    let moved = move_project_to(&out, &workspaces(), "p1", "w_b", 0);
    assert_eq!(moved[0].workspace_id.as_deref(), Some("w_b"));
    assert_eq!(moved[0].git_branch.as_deref(), Some("main"));
}

// --- moving a project into another group ---

#[test]
fn a_cross_group_move_lands_at_the_index_it_was_aimed_at() {
    let projects = [
        p("p1", Some("w_b")),
        p("p2", Some("w_a")),
        p("p3", Some("w_a")),
    ];
    let ws = workspaces();
    assert_eq!(
        ids(&move_project_to(&projects, &ws, "p1", "w_a", 0)),
        "p1p2p3"
    );
    assert_eq!(
        ids(&move_project_to(&projects, &ws, "p1", "w_a", 1)),
        "p2p1p3"
    );
    assert_eq!(
        ids(&move_project_to(&projects, &ws, "p1", "w_a", 2)),
        "p2p3p1"
    );
}

#[test]
fn the_result_is_grouped_which_is_the_invariant_the_sidebar_draws_on() {
    let projects = [
        p("p1", Some("w_a")),
        p("p2", Some("w_b")),
        p("p3", Some("w_b")),
    ];
    let out = move_project_to(&projects, &workspaces(), "p1", "w_b", 1);
    assert_eq!(ids(&out), "p2p1p3");
    assert_eq!(groups(&out), "w_b w_b w_b");
}

#[test]
fn a_same_group_move_agrees_with_reorder_case_for_case() {
    let projects = [
        p("p1", Some("w_a")),
        p("p2", Some("w_a")),
        p("p3", Some("w_a")),
    ];
    let ws = workspaces();
    for from in 0..3usize {
        for to in 0..=3isize {
            let moved = move_project_to(&projects, &ws, &projects[from].id, "w_a", to);
            let want = reorder(&projects, from, to);
            assert_eq!(ids(&moved), ids(&want), "from={from} to={to}");
        }
    }
}

#[test]
fn an_index_outside_the_target_group_lands_at_one_end_of_it_and_never_throws() {
    let projects = [
        p("p1", Some("w_b")),
        p("p2", Some("w_a")),
        p("p3", Some("w_a")),
    ];
    let ws = workspaces();
    assert_eq!(
        ids(&move_project_to(&projects, &ws, "p1", "w_a", 99)),
        "p2p3p1"
    );
    assert_eq!(
        ids(&move_project_to(&projects, &ws, "p1", "w_a", -5)),
        "p1p2p3"
    );
    assert_eq!(
        ids(&move_project_to(&projects, &ws, "p1", "w_a", 2)),
        "p2p3p1"
    );
}

#[test]
fn a_stale_project_id_or_workspace_id_is_a_no_op_not_a_crash() {
    let projects = [p("p1", Some("w_a"))];
    let ws = workspaces();
    assert_eq!(
        ids(&move_project_to(&projects, &ws, "p_gone", "w_b", 0)),
        "p1"
    );
    assert_eq!(
        ids(&move_project_to(&projects, &ws, "p1", "w_gone", 0)),
        "p1"
    );
}

#[test]
fn the_input_list_is_not_mutated() {
    let projects = [p("p1", Some("w_b")), p("p2", Some("w_a"))];
    let before = ids(&projects) + &groups(&projects);
    let _ = move_project_to(&projects, &workspaces(), "p1", "w_a", 1);
    assert_eq!(ids(&projects) + &groups(&projects), before);
}

#[test]
fn moving_a_project_with_a_stale_workspace_id_repairs_it() {
    let projects = [p("p1", Some("w_gone")), p("p2", Some("w_b"))];
    let out = move_project_to(&projects, &workspaces(), "p2", "w_a", 0);
    assert_eq!(ids(&out), "p2p1");
    assert_eq!(groups(&out), "w_a w_a");
}

// --- removing a workspace ---

#[test]
fn its_projects_move_to_the_first_remaining_group_and_nothing_is_dropped() {
    let projects = [
        p("p1", Some("w_a")),
        p("p2", Some("w_b")),
        p("p3", Some("w_b")),
    ];
    let out = remove_workspace_from(&workspaces(), &projects, "w_a").unwrap();
    let ws_ids: Vec<&str> = out.workspaces.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(ws_ids, vec!["w_b"]);
    assert_eq!(ids(&out.projects), "p1p2p3");
    assert_eq!(groups(&out.projects), "w_b w_b w_b");
}

#[test]
fn the_last_workspace_cannot_be_removed() {
    let out = remove_workspace_from(&[ws("w_a", "A")], &[p("p1", Some("w_a"))], "w_a");
    assert_eq!(out, None);
}

#[test]
fn an_unknown_id_changes_nothing() {
    let out = remove_workspace_from(&workspaces(), &[p("p1", Some("w_a"))], "w_gone");
    assert_eq!(out, None);
}

// --- naming and asking ---

#[test]
fn the_next_name_is_the_smallest_free_number() {
    assert_eq!(next_workspace_name(&[]), "workspace 2");
    assert_eq!(next_workspace_name(&[ws("w_a", "default")]), "workspace 2");
    assert_eq!(
        next_workspace_name(&[ws("w_a", "default"), ws("w_b", "workspace 2")]),
        "workspace 3"
    );
    assert_eq!(
        next_workspace_name(&[ws("w_a", "workspace 3"), ws("w_b", "workspace 4")]),
        "workspace 2"
    );
}

#[test]
fn one_workspace_means_there_is_nothing_to_ask() {
    assert!(!needs_workspace_picker(&[ws("w_a", "default")]));
    assert!(needs_workspace_picker(&workspaces()));
    assert!(!needs_workspace_picker(&[]));
}
