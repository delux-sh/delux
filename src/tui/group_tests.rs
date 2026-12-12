use super::*;
use std::path::Path;

fn key(worker: &str, session: &str) -> SessionKey {
    SessionKey {
        worker: worker.into(),
        session: session.into(),
    }
}

fn enabled_state() -> State {
    let mut state = State::default();
    state.groups.apply(GroupChange::SetEnabled(true)).unwrap();
    state
}

fn grouped_state(sessions: &[SessionKey]) -> (State, GroupId) {
    let mut state = enabled_state();
    state
        .groups
        .apply(GroupChange::Create {
            name: "Project",
            sessions,
        })
        .unwrap();
    let id = state.groups.groups[0].id;
    (state, id)
}

fn two_computers(mut state: State) -> Harness {
    let left = worker("left", "Studio");
    let right = remote("right", "Buildbox", "user@buildbox");
    state
        .apply(StateChange::UseComputer(
            &crate::state::WorkspaceHost::from_worker(&right),
        ))
        .unwrap();
    Harness::with_state(
        vec![left.clone(), right.clone()],
        vec![
            ready(&left, vec![session("$1", "alpha")]),
            ready(&right, vec![session("$1", "alpha")]),
        ],
        state,
    )
}

#[test]
fn groups_bulk_assignment_distinguishes_computers_and_keeps_pins() {
    let (mut state, id) = grouped_state(&[]);
    state.pins.push(Pin {
        worker: "left".into(),
        session: "alpha".into(),
    });
    let mut harness = two_computers(state);
    harness.press(&[" "]);
    harness.picker.show_session("left", "$1");
    harness.press(&[" "]);
    assert!(
        harness.picker.marked.is_empty(),
        "pin and normal row toggle the same session"
    );
    harness.press(&[" "]);
    harness.picker.show_session("right", "$1");
    harness.press(&[" ", "m", "down", "enter"]);
    assert_eq!(
        harness.picker.state.groups.group_for("left", "alpha"),
        Some(id)
    );
    assert_eq!(
        harness.picker.state.groups.group_for("right", "alpha"),
        Some(id)
    );
    assert!(harness.picker.state.is_pinned("left", "alpha"));
    assert!(harness.picker.marked.is_empty());
    assert!(harness.launched().is_empty());
    let view = harness.rendered(120, 30);
    assert!(
        view.contains("Groups") && view.contains("Project"),
        "{view}"
    );
    let rows: Vec<_> = view.lines().filter(|line| line.contains("alpha")).collect();
    assert!(rows.iter().any(|line| line.contains("Studio")), "{view}");
    assert!(rows.iter().any(|line| line.contains("Buildbox")), "{view}");
}

#[test]
fn groups_single_assignment_and_ungrouping_do_not_attach() {
    let (state, id) = grouped_state(&[]);
    let mut harness = two_computers(state);
    harness.press(&["down", "down", "down", "m", "down", "enter"]);
    assert_eq!(
        harness.picker.state.groups.group_for("left", "alpha"),
        Some(id)
    );
    assert_eq!(
        harness.picker.state.groups.group_for("right", "alpha"),
        None
    );
    harness.press(&["m", "up", "enter"]);
    assert_eq!(harness.picker.state.groups.group_for("left", "alpha"), None);
    assert!(harness.launched().is_empty());
}

#[test]
fn groups_management_works_without_computers_and_delete_only_ungroups() {
    let mut harness = Harness::with_state(vec![], vec![], enabled_state());
    assert!(harness.rendered(80, 20).contains("m groups"));
    harness.press(&["m", "n", "Research", "enter"]);
    let id = harness.picker.state.groups.groups[0].id;
    assert!(harness.rendered(80, 20).contains("Research"));
    harness.press(&["m", "r"]);
    harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    harness.press(&["Renamed", "enter"]);
    assert_eq!(
        harness.picker.state.groups.group(id).unwrap().name,
        "Renamed"
    );
    harness.press(&["m", "d"]);
    assert!(harness.rendered(80, 20).contains("not ended"));
    harness.press(&["esc"]);
    assert!(harness.picker.state.groups.group(id).is_some());
    harness.press(&["m", "d", "y"]);
    assert!(harness.picker.state.groups.group(id).is_none());
    assert!(harness.launched().is_empty());

    let (state, id) = grouped_state(&[key("left", "alpha"), key("right", "alpha")]);
    let mut live = two_computers(state);
    live.press(&["m", "r"]);
    live.picker
        .key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    live.press(&["Work", "enter"]);
    assert_eq!(
        live.picker.state.groups.group_for("right", "alpha"),
        Some(id)
    );
    assert_eq!(live.picker.state.groups.group(id).unwrap().name, "Work");
    live.press(&["m", "d", "y"]);
    assert_eq!(live.picker.state.groups.group_for("left", "alpha"), None);
    assert_eq!(live.picker.state.groups.group_for("right", "alpha"), None);
    live.press(&["down", "enter"]);
    assert_eq!(live.launched()[0].session.as_ref().unwrap().name, "alpha");
}

#[test]
fn groups_collapsed_filter_matches_names_hosts_and_groups_without_saving_expansion() {
    let (state, id) = grouped_state(&[key("left", "alpha"), key("right", "alpha")]);
    let mut harness = two_computers(state);
    harness.press(&["enter"]);
    assert!(harness.picker.state.groups.collapsed.contains(&id));
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::GroupSession(_)))
    );
    assert_eq!(
        harness
            .picker
            .rows
            .iter()
            .filter(|row| row.kind == RowKind::Session)
            .count(),
        0,
        "grouped computer copies start behind their own disclosures"
    );
    assert_eq!(
        harness
            .picker
            .rows
            .iter()
            .filter(|row| { matches!(row.kind, RowKind::OrganizedSessions(1)) })
            .count(),
        2,
    );
    for query in ["PROJECT", "alpha", "Buildbox"] {
        harness.press(&["/", query]);
        let view = harness.rendered(120, 30);
        assert!(
            view.contains("alpha") && view.contains("Buildbox"),
            "{query}: {view}"
        );
        if query == "Buildbox" {
            assert!(!view.contains("Studio"), "{view}");
        }
        assert!(harness.picker.state.groups.collapsed.contains(&id));
        harness.press(&["esc"]);
    }
    let saved = harness.effects.borrow().states.last().unwrap().clone();
    let mut restarted = two_computers(saved);
    assert!(
        !restarted
            .picker
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::GroupSession(_)))
    );
    assert!(!restarted.rendered(120, 30).contains("alpha"));
    restarted.press(&["/", "Project", "enter"]);
    assert!(restarted.rendered(120, 30).contains("alpha"));
}

#[test]
fn groups_refresh_unavailable_and_rediscovery_preserve_target_and_never_fabricate_sessions() {
    let (state, id) = grouped_state(&[key("left", "alpha"), key("right", "alpha")]);
    let mut harness = two_computers(state);
    harness.press(&["down", "down"]);
    assert_eq!(harness.picker.selected_session().unwrap().0.key, "right");
    let right = harness.picker.entries[1].worker.clone();
    harness.picker.update(Message::Inventory {
        generation: harness.picker.generation,
        inventory: None,
    });
    assert_eq!(harness.picker.selected_session().unwrap().0.key, "right");
    harness.picker.update(Message::Checked(failed(
        &right,
        Status::Unreachable,
        "offline",
    )));
    assert!(harness.picker.selected_session().is_none());
    assert!(harness.rendered(120, 30).contains("1 saved session"));
    let Some(Command::Scan { workers, .. }) = harness.picker.activate() else {
        panic!("reconnect retries the unavailable computer");
    };
    assert_eq!(workers, vec![right.clone()]);
    assert!(harness.picker.input.is_none());
    harness.press(&["x", "f", " "]);
    assert!(harness.picker.ending.is_none());
    assert!(harness.picker.marked.is_empty());
    assert!(!harness.picker.state.is_pinned("right", "alpha"));
    assert!(harness.launched().is_empty());
    assert_eq!(
        harness.picker.state.groups.group_for("right", "alpha"),
        Some(id)
    );
    let left = harness.picker.entries[0].worker.clone();
    harness.picker.update(Message::Discovered {
        generation: harness.picker.generation,
        result: Ok(discovery(vec![left], String::new())),
    });
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::Reconnect { .. }))
    );
    assert!(harness.picker.activate().is_none());
    harness.press(&["esc"]);
    harness.picker.update(Message::Discovered {
        generation: harness.picker.generation,
        result: Ok(discovery(vec![right.clone()], String::new())),
    });
    assert!(matches!(
        harness.picker.activate(),
        Some(Command::Scan { .. })
    ));
    harness.press(&["esc"]);
    harness
        .picker
        .update(Message::Checked(ready(&right, vec![])));
    assert!(harness.picker.selected_session().is_none());
    assert_eq!(
        harness.picker.state.groups.group_for("right", "alpha"),
        Some(id)
    );
    harness.press(&["/", "Buildbox", "enter"]);
    assert!(harness.rendered(120, 30).contains("alpha"));
    harness.press(&["esc"]);
    harness.picker.update(Message::Checked(ready(
        &right,
        vec![session("$9", "alpha")],
    )));
    harness.picker.show_session("right", "$9");
    assert_eq!(harness.picker.selected_session().unwrap().1.id, "$9");
    harness.press(&["enter"]);
    assert_eq!(harness.launched()[0].worker.key, "right");
    assert_eq!(harness.launched()[0].session.as_ref().unwrap().id, "$9");
}

#[test]
fn groups_creation_actions_choose_computer_and_assign_only_after_success() {
    for populated in [false, true] {
        for activation in ["header-n", "enter", "tab", "n", "click"] {
            let (mut state, _) = grouped_state(&[key("right", "alpha")]);
            let members = [key("left", "alpha")];
            state
                .groups
                .apply(GroupChange::Create {
                    name: "Research",
                    sessions: if populated { &members } else { &[] },
                })
                .unwrap();
            let id = state.groups.groups[1].id;
            let mut harness = two_computers(state);
            let kind = if activation == "header-n" {
                RowKind::GroupHeader(id)
            } else {
                RowKind::CreateGroupSession(id)
            };
            let index = harness
                .picker
                .rows
                .iter()
                .position(|row| row.kind == kind)
                .unwrap();
            harness.picker.cursor = Some(index);
            harness.picker.remember();
            if activation == "click" {
                harness.press(&["g"]);
                harness.buffer(120, 40);
                let area = harness.picker.list_area;
                let y = index - harness.picker.list_state.offset();
                let command = harness.picker.mouse(wheel(
                    MouseEventKind::Down(event::MouseButton::Left),
                    area.x,
                    area.y + y as u16,
                ));
                harness.drive(command);
            } else {
                harness.press(&[if activation == "header-n" {
                    "n"
                } else {
                    activation
                }]);
            }
            assert!(
                harness
                    .rendered(100, 24)
                    .contains("New session · Research · choose computer")
            );
            assert!(harness.picker.creation.is_none());
            assert!(harness.picker.creation_pending.is_none());
            assert!(harness.launched().is_empty());
            harness.press(&["down", "enter"]);
            let form = harness.picker.creation.as_ref().unwrap();
            assert_eq!(form.worker.key, "right");
            assert_eq!(form.selected_group(), Some(id));
            harness.press(&["new-work", "up"]);
            let Some(Command::Create { worker, .. }) = harness
                .picker
                .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            else {
                panic!("expected explicit creation");
            };
            assert_eq!(
                harness.picker.state.groups.group_for("right", "new-work"),
                None
            );
            let created = session("$7", "new-work");
            let command = harness.picker.update(Message::Created {
                worker,
                result: Ok((created.clone(), vec![created])),
            });
            harness.drive(command);
            assert_eq!(
                harness.picker.state.groups.group_for("right", "new-work"),
                Some(id)
            );
            assert_eq!(harness.launched()[0].worker.key, "right");
        }
    }
}

#[test]
fn group_creation_action_keeps_its_group_through_filter_reorder_and_cancel() {
    let (mut state, group) = grouped_state(&[]);
    state
        .groups
        .apply(GroupChange::Create {
            name: "Other",
            sessions: &[],
        })
        .unwrap();
    let mut harness = two_computers(state);
    harness.press(&["g", "down"]);
    assert_eq!(
        harness.picker.selection,
        Selection::CreateGroupSession(group)
    );
    harness.press(&["/", "Project"]);
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::CreateGroupSession(_)))
    );
    harness.press(&["esc"]);
    harness.picker.state.groups.groups.reverse();
    harness.picker.entries.reverse();
    harness.picker.rebuild();
    assert_eq!(
        harness.picker.selection,
        Selection::CreateGroupSession(group)
    );
    assert!(harness.picker.current_row().unwrap().kind == RowKind::CreateGroupSession(group));
    harness.press(&["enter", "enter"]);
    let form = harness.picker.creation.as_ref().unwrap();
    assert_eq!(form.worker.key, "right");
    assert_eq!(form.selected_group(), Some(group));
    harness.press(&["esc"]);
    assert!(harness.picker.creation.is_none());
    assert!(harness.effects.borrow().states.is_empty());
    assert!(harness.launched().is_empty());
    harness.press(&["m", "d", "y"]);
    assert!(harness.picker.state.groups.group(group).is_none());
    assert_eq!(harness.picker.selection, Selection::CreateGroup);
    assert!(harness.picker.current_row().unwrap().kind == RowKind::CreateGroup);
}

#[test]
fn group_creation_actions_follow_collapse_and_groups_enablement_without_computers() {
    let (state, group) = grouped_state(&[]);
    let mut harness = Harness::with_state(vec![], vec![], state);
    harness.press(&["g", "down", "enter", "enter"]);
    assert!(harness.rendered(100, 24).contains("No computer selected"));
    assert!(harness.picker.creation.is_none());
    harness.press(&["esc", "g", "enter"]);
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::CreateGroupSession(_)))
    );
    harness.press(&["enter", "down"]);
    assert_eq!(
        harness.picker.selection,
        Selection::CreateGroupSession(group)
    );
    open_groups_setting(&mut harness);
    harness.press(&["enter", "esc"]);
    assert!(!harness.picker.state.groups.enabled);
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::CreateGroupSession(_)))
    );
    assert!(!matches!(
        harness.picker.selection,
        Selection::CreateGroupSession(_)
    ));
    assert!(harness.launched().is_empty());
}

#[test]
fn groups_creation_can_explicitly_ungroup_a_recreated_session() {
    let (state, _) = grouped_state(&[key("right", "new-work")]);
    let mut harness = two_computers(state);
    select_create_session(&mut harness, "right");
    harness.press(&["n", "new-work", "up"]);
    let Some(Command::Create { worker, .. }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("expected explicit creation");
    };
    let created = session("$7", "new-work");
    let command = harness.picker.update(Message::Created {
        worker,
        result: Ok((created.clone(), vec![created])),
    });
    harness.drive(command);
    assert_eq!(
        harness.picker.state.groups.group_for("right", "new-work"),
        None
    );
    assert_eq!(harness.launched()[0].worker.key, "right");
}

#[test]
fn groups_failed_creation_and_membership_save_do_not_claim_assignment() {
    for created in [false, true] {
        let (state, _) = grouped_state(&[]);
        let mut harness = two_computers(state);
        harness.press(&["n", "enter", "new-work", "up"]);
        let Some(Command::Create { worker, .. }) = harness
            .picker
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected explicit creation");
        };
        harness.picker.services.update_state = Box::new(|_| Err("read only".into()));
        let result = if created {
            let session = session("$7", "new-work");
            Ok((session.clone(), vec![session]))
        } else {
            Err(CreateError::Failed {
                status: Status::ProbeFailed,
                detail: "creation failed".into(),
                uncertain: true,
            })
        };
        let command = harness.picker.update(Message::Created { worker, result });
        assert!(!matches!(command, Some(Command::Launch(_))));
        assert_eq!(
            harness.picker.state.groups.group_for("left", "new-work"),
            None
        );
        if created {
            assert_eq!(
                harness.picker.selected_session().unwrap().1.name,
                "new-work"
            );
            assert!(harness.rendered(120, 30).contains("could not be saved"));
        } else {
            assert!(matches!(command, Some(Command::Discover { .. })));
            assert!(
                harness
                    .picker
                    .creation
                    .as_ref()
                    .unwrap()
                    .error
                    .contains("creation failed")
            );
        }
    }
}

#[test]
fn groups_validation_and_unreadable_catalog_remain_visible_and_do_not_mutate() {
    let mut empty = Harness::with_state(vec![], vec![], enabled_state());
    empty.press(&["m", "n", "Ungrouped", "enter"]);
    assert!(empty.picker.state.groups.groups.is_empty());
    assert!(empty.rendered(100, 24).contains("Could not save groups"));
    empty.press(&["esc"]);
    let mut broken = Harness::with_loaded_state(vec![], vec![], Err("catalog malformed".into()));
    broken.press(&["m", "n", "Project", "enter"]);
    assert!(broken.picker.state.groups.groups.is_empty());
    assert!(broken.effects.borrow().states.is_empty());
    assert!(broken.rendered(100, 24).contains("catalog malformed"));
}

#[test]
fn groups_headers_and_dialogs_remain_usable_in_narrow_terminals() {
    let mut harness = Harness::with_state(vec![], vec![], enabled_state());
    harness.press(&["g", "enter", "Project", "enter"]);
    for (width, height) in [(80, 24), (40, 12), (20, 8), (2, 2), (1, 1)] {
        let view = harness.rendered(width, height);
        if width >= 20 {
            assert!(view.contains("Project"), "{view}");
        }
        harness.press(&["m"]);
        let view = harness.rendered(width, height);
        if width >= 20 {
            assert!(view.contains("Project"), "{view}");
        }
        harness.press(&["esc"]);
    }
    harness.press(&["enter", "n", "enter", "enter"]);
    assert!(harness.picker.creation.is_none());
    assert!(harness.rendered(80, 24).contains("No computer"));
}

#[test]
fn groups_create_from_attention_or_pin_moves_one_membership_without_attaching() {
    let (mut state, old_group) = grouped_state(&[key("left", "alpha")]);
    state.pins.push(Pin {
        worker: "left".into(),
        session: "alpha".into(),
    });
    let computer = worker("left", "Studio");
    let mut waiting = session("$1", "alpha");
    waiting.agent = Some(crate::tmux::AgentStatus {
        state: AgentState::Waiting,
        since: Some(NOW),
    });
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![waiting])],
        state,
    );
    harness.press(&["g", " ", "down", " "]);
    assert!(
        harness.picker.marked.is_empty(),
        "attention and pinned shortcuts share one bulk key"
    );
    harness.press(&["m", "n", "Moved", "enter"]);
    let new_group = harness
        .picker
        .state
        .groups
        .group_for("left", "alpha")
        .unwrap();
    assert_ne!(new_group, old_group);
    assert_eq!(
        harness.picker.state.groups.group(new_group).unwrap().name,
        "Moved"
    );
    assert!(harness.picker.state.is_pinned("left", "alpha"));
    assert!(harness.launched().is_empty());
    harness.press(&["v", "/", "Moved", "enter"]);
    let view = harness.rendered(100, 24);
    assert!(
        view.contains("Attention") && view.contains("alpha") && view.contains("Studio"),
        "{view}"
    );
    harness.press(&["1"]);
    assert_eq!(
        harness.launched()[0].session.as_ref().unwrap().name,
        "alpha"
    );
}

#[test]
fn groups_management_leaves_the_connected_client_running() {
    let mut harness = terminal_harness(&["/bin/cat"]);
    assert!(harness.picker.persist_group(GroupChange::SetEnabled(true)));
    let started = harness.picker.active.as_ref().unwrap().started;
    harness
        .picker
        .key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    harness.press(&["m", "n", "Connected", "enter"]);
    let group = harness.picker.state.groups.groups[0].id;
    assert_eq!(
        harness.picker.state.groups.group(group).unwrap().name,
        "Connected"
    );
    assert_eq!(
        harness.picker.state.groups.group_for("box", "work"),
        Some(group)
    );
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(!harness.picker.terminal_focused);
    harness.press(&["m", "r"]);
    harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    harness.press(&["Renamed", "enter"]);
    assert_eq!(
        harness.picker.state.groups.group(group).unwrap().name,
        "Renamed"
    );
    harness.press(&["m", "d", "y"]);
    assert!(harness.picker.state.groups.groups.is_empty());
    assert_eq!(harness.picker.state.groups.group_for("box", "work"), None);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(!harness.picker.terminal_focused);
    assert!(harness.launched().is_empty());
}

#[test]
fn groups_pinned_selection_cannot_jump_to_another_live_session_during_outage() {
    let (mut state, id) = grouped_state(&[key("left", "alpha")]);
    state.pins.push(Pin {
        worker: "left".into(),
        session: "alpha".into(),
    });
    let mut harness = two_computers(state);
    harness.press(&["g"]);
    assert_eq!(harness.picker.selected_session().unwrap().0.key, "left");
    let left = harness.picker.entries[0].worker.clone();
    harness.picker.update(Message::Checked(failed(
        &left,
        Status::Unreachable,
        "offline",
    )));
    assert!(harness.picker.selected_session().is_none());
    assert!(harness.rendered(120, 40).contains("1 saved session"));
    let command = harness.picker.activate();
    assert!(matches!(command, Some(Command::Scan { .. })));
    assert!(harness.launched().is_empty());
    assert_eq!(
        harness.picker.state.groups.group_for("left", "alpha"),
        Some(id)
    );
    harness
        .picker
        .update(Message::Checked(ready(&left, vec![session("$8", "alpha")])));
    assert!(matches!(
        harness.picker.current_row().unwrap().kind,
        RowKind::Pinned
    ));
    assert!(harness.launched().is_empty());
    harness.press(&["enter"]);
    assert_eq!(harness.launched()[0].worker.key, "left");
    assert_eq!(harness.launched()[0].session.as_ref().unwrap().id, "$8");
}

#[test]
fn groups_bulk_marks_survive_clearing_filters_before_assignment() {
    let (state, id) = grouped_state(&[]);
    let mut harness = two_computers(state);
    harness.press(&[
        "/", "Studio", "enter", " ", "esc", "/", "Buildbox", "enter", " ", "esc", "m", "down",
        "enter",
    ]);
    assert_eq!(
        harness.picker.state.groups.group_for("left", "alpha"),
        Some(id)
    );
    assert_eq!(
        harness.picker.state.groups.group_for("right", "alpha"),
        Some(id)
    );
    assert!(harness.launched().is_empty());
}

#[test]
fn groups_creation_on_a_session_preserves_computer_and_directory_but_defaults_ungrouped() {
    let (state, _) = grouped_state(&[key("right", "alpha")]);
    let mut harness = two_computers(state);
    let right = harness.picker.entries[1].worker.clone();
    let mut existing = session("$1", "alpha");
    existing.path = "/srv/project".into();
    harness
        .picker
        .update(Message::Checked(ready(&right, vec![existing])));
    harness.picker.show_session("right", "$1");
    harness.press(&["n"]);
    let form = harness
        .picker
        .creation
        .as_ref()
        .expect("form opens directly");
    assert_eq!(form.worker, right);
    assert_eq!(form.selected_group(), None);
    assert!(harness.picker.group_dialog.is_none());
    harness.press(&["new-work", "up"]);
    let Some(Command::Create {
        worker, request, ..
    }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("expected explicit creation");
    };
    assert_eq!(worker, right);
    assert_eq!(request.directory, "/srv/project");
}

#[test]
fn groups_do_not_add_ungrouped_filter_matches_to_computers_or_attention() {
    for attention in [false, true] {
        let computer = worker("box", "Computer");
        let waiting = with_agent(session("$1", "task"), AgentState::Waiting, None);
        let mut harness = Harness::with_state(
            vec![computer.clone()],
            vec![ready(&computer, vec![waiting])],
            enabled_state(),
        );
        if attention {
            harness.press(&["v"]);
        }
        harness.press(&["/", "ungrouped", "enter", "enter"]);
        assert!(!harness.rendered(120, 30).contains("task"));
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn groups_inline_queue_removal_while_filtering_cannot_retarget_enter() {
    let (state, _) = grouped_state(&[]);
    let computer = worker("box", "Computer");
    let first = with_agent(session("$1", "task"), AgentState::Waiting, None);
    let second = with_agent(session("$2", "team"), AgentState::Waiting, None);
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![first.clone(), second.clone()])],
        state,
    );
    harness.press(&["/", "t"]);
    harness.picker.update(Message::AgentStatuses {
        generation: harness.picker.generation,
        results: vec![(
            computer,
            Ok(status_rows(&[
                with_agent(first, AgentState::Done, None),
                second,
            ])),
        )],
    });
    harness.press(&["enter", "enter"]);
    assert!(harness.launched().is_empty());
}

#[test]
fn groups_keep_the_preview_visible_at_standard_terminal_widths() {
    let (state, _) = grouped_state(&[]);
    let mut harness = two_computers(state);
    for width in [80, 89, 90, 120] {
        let view = harness.rendered(width, 24);
        assert!(harness.picker.preview_visible, "{width}: {view}");
        assert!(view.contains("Session group"), "{width}: {view}");
    }
}

#[test]
fn browse_sections_keep_groups_and_all_computers_together() {
    let local = worker("left", "Studio");
    let remote = remote("offline", "Offline", "user@offline");
    let (mut state, _) = grouped_state(&[key("left", "alpha"), key("offline", "saved")]);
    state.pins.push(Pin {
        worker: "left".into(),
        session: "alpha".into(),
    });
    state.computers = computers::used_state(std::slice::from_ref(&remote)).computers;
    let waiting = with_agent(session("$1", "alpha"), AgentState::Waiting, None);
    let mut harness = Harness::with_state(
        vec![local.clone(), remote.clone()],
        vec![
            ready(&local, vec![waiting]),
            failed(&remote, Status::Unreachable, "offline"),
        ],
        state,
    );
    let view = harness.rendered(120, 40);
    let positions: Vec<_> = [
        "Needs input",
        "Pinned sessions",
        "Groups",
        "Project",
        "+ New group…",
        "Computers",
    ]
    .iter()
    .map(|label| {
        view.find(label)
            .unwrap_or_else(|| panic!("{label}: {view}"))
    })
    .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{view}");
    assert!(!view.contains("Ungrouped"), "{view}");
    assert!(view.contains("1 saved session"), "{view}");
    harness.press(&["g", "down", "down", "enter"]);
    assert!(!harness.picker.rows.iter().any(|row| matches!(
        row.kind,
        RowKind::GroupSession(_) | RowKind::Reconnect { .. }
    )));
    harness.picker.cursor = harness
        .picker
        .rows
        .iter()
        .position(|row| matches!(row.kind, RowKind::OrganizedSessions(_)));
    harness.picker.remember();
    harness.press(&["enter", "down", "enter"]);
    assert_eq!(harness.launched()[0].worker.key, "left");
    harness.press(&["G"]);
    let Some(Command::Scan { workers, .. }) = harness.picker.activate() else {
        panic!("unavailable computer is explicitly retried");
    };
    assert_eq!(workers, vec![remote]);
    assert!(harness.picker.input.is_none());
}

#[test]
fn create_group_row_is_reachable_without_changing_startup_attach() {
    for with_computer in [false, true] {
        let computer = worker("box", "Computer");
        let mut harness = if with_computer {
            Harness::with_state(
                vec![computer.clone()],
                vec![ready(&computer, vec![session("$1", "work")])],
                enabled_state(),
            )
        } else {
            Harness::with_state(vec![], vec![], enabled_state())
        };
        if with_computer {
            assert_eq!(harness.picker.selected_session().unwrap().1.name, "work");
        } else {
            assert!(
                harness
                    .picker
                    .current_row()
                    .is_some_and(|row| row.kind == RowKind::CreateGroup)
            );
        }
        assert!(harness.rendered(100, 24).contains("+ New group…"));
        harness.press(&["g", "enter"]);
        assert!(matches!(
            harness.picker.group_dialog,
            Some(crate::tui::groups::Dialog::Name { id: None, ref sessions, .. }) if sessions.is_empty()
        ));
        assert!(harness.picker.creation.is_none());
        assert!(harness.picker.creation_pending.is_none());
        harness.press(&["Project", "enter"]);
        assert_eq!(harness.picker.state.groups.groups[0].name, "Project");
        assert!(harness.picker.state.groups.memberships.is_empty());
        assert!(harness.launched().is_empty());
        harness.press(&["/", "unmatched"]);
        assert!(!harness.picker.rows.iter().any(|row| matches!(
            row.kind,
            RowKind::GroupsHeader | RowKind::CreateGroup | RowKind::GroupHeader(_)
        )));
        harness.press(&["esc"]);
        assert!(harness.rendered(100, 24).contains("+ New group…"));
    }
}

#[test]
fn group_pin_and_computer_copies_share_one_bulk_assignment_key() {
    let (mut state, _) = grouped_state(&[key("left", "alpha"), key("right", "alpha")]);
    state.pins.push(Pin {
        worker: "left".into(),
        session: "alpha".into(),
    });
    let mut harness = two_computers(state);
    harness.press(&["g", " ", "down", "down", " "]);
    assert!(
        harness.picker.marked.is_empty(),
        "group copy toggles the pin's mark"
    );
    harness.press(&["down", " "]);
    harness.picker.show_session("left", "$1");
    harness.press(&[" "]);
    harness.picker.show_session("right", "$1");
    harness.press(&[" "]);
    assert_eq!(harness.picker.marked, HashSet::from([key("left", "alpha")]));
    harness.press(&["g", " "]);
    assert!(
        harness.picker.marked.is_empty(),
        "pin copy toggles the computer's mark"
    );
    harness.press(&[" ", "down", "down", "down", " ", "m"]);
    assert!(harness.rendered(100, 24).contains("Groups · 2 selected"));
    harness.press(&["n", "Moved", "enter"]);
    let assigned = harness
        .picker
        .state
        .groups
        .group_for("left", "alpha")
        .unwrap();
    assert_eq!(
        harness.picker.state.groups.group_for("right", "alpha"),
        Some(assigned)
    );
    assert_eq!(
        harness.picker.state.groups.group(assigned).unwrap().name,
        "Moved"
    );
    assert!(harness.picker.state.is_pinned("left", "alpha"));
    assert!(harness.picker.marked.is_empty());
    assert!(harness.launched().is_empty());
}

#[test]
fn duplicate_rows_retain_their_section_across_refresh_filter_and_disappearance() {
    for navigation in [
        vec!["g"],
        vec!["g", "down"],
        vec!["g", "down", "down", "down"],
        vec!["G", "up", "up", "enter", "down"],
    ] {
        let (mut state, _) = grouped_state(&[key("left", "alpha"), key("right", "alpha")]);
        state.pins.push(Pin {
            worker: "left".into(),
            session: "alpha".into(),
        });
        let left = worker("left", "Studio");
        let right = worker("right", "Buildbox");
        let waiting = with_agent(session("$1", "alpha"), AgentState::Waiting, None);
        let mut harness = Harness::with_state(
            vec![left.clone(), right.clone()],
            vec![
                ready(&left, vec![waiting.clone()]),
                ready(&right, vec![session("$1", "alpha")]),
            ],
            state,
        );
        harness.press(&navigation);
        let kind = harness.picker.current_row().unwrap().kind;
        let selected = harness.picker.selection.clone();
        harness.picker.update(Message::Checked(ready(
            &right,
            vec![session("$2", "new"), session("$1", "alpha")],
        )));
        assert_eq!(harness.picker.selection, selected);
        assert!(harness.picker.current_row().unwrap().kind == kind);
        harness.press(&["/", "alpha", "esc"]);
        assert_eq!(harness.picker.selection, selected);
        assert!(harness.picker.current_row().unwrap().kind == kind);
        harness
            .picker
            .update(Message::Checked(ready(&left, vec![])));
        assert!(harness.picker.current_row().is_none());
        harness.press(&["enter"]);
        assert!(harness.launched().is_empty());
        assert!(harness.picker.creation.is_none());
        if harness.picker.continuity.panel.is_some() {
            assert!(harness.rendered(120, 30).contains("Work: alpha"));
            harness.press(&["esc"]);
        }
        harness
            .picker
            .update(Message::Checked(ready(&left, vec![waiting])));
        assert!(harness.picker.current_row().unwrap().kind == kind);
        harness.press(&["enter"]);
        assert_eq!(harness.launched()[0].worker.key, "left");
    }
}

#[test]
fn collapsing_a_selected_group_child_never_jumps_to_its_computer_copy() {
    let (state, group) = grouped_state(&[key("left", "alpha")]);
    let mut harness = two_computers(state);
    harness.press(&["down"]);
    let selected = harness.picker.selection.clone();
    assert!(
        harness
            .picker
            .persist_group(GroupChange::ToggleCollapsed(group))
    );
    harness.picker.rebuild();
    assert!(harness.picker.current_row().is_none());
    harness.press(&["enter"]);
    assert!(harness.launched().is_empty());
    assert!(
        harness
            .picker
            .persist_group(GroupChange::ToggleCollapsed(group))
    );
    harness.picker.rebuild();
    assert_eq!(harness.picker.selection, selected);
    assert!(matches!(
        harness.picker.current_row().unwrap().kind,
        RowKind::GroupSession(_)
    ));
    harness.picker.show_session("left", "$1");
    assert!(
        harness
            .picker
            .persist_group(GroupChange::ToggleCollapsed(group))
    );
    harness.picker.rebuild();
    assert!(harness.picker.current_row().unwrap().kind == RowKind::Session);
    harness.press(&["enter"]);
    assert_eq!(harness.launched()[0].worker.key, "left");
}

fn select_create_session(harness: &mut Harness, worker: &str) {
    let index = harness
        .picker
        .rows
        .iter()
        .position(|row| {
            row.kind == RowKind::CreateSession
                && harness.picker.entries[row.entry].worker.key == worker
        })
        .expect("ready computer has a create action");
    let steps = harness.picker.rows[..index]
        .iter()
        .filter(|row| Picker::selectable(**row))
        .count();
    harness.press(&["g"]);
    for _ in 0..steps {
        harness.press(&["down"]);
    }
    assert_eq!(harness.picker.cursor, Some(index));
}

#[test]
fn computer_create_actions_preserve_target_and_submit_only_after_confirmation() {
    for remote_target in [false, true] {
        for with_sessions in [false, true] {
            for with_groups in [false, true] {
                for activation in ["enter", "tab", "n", "click"] {
                    let target = if remote_target {
                        remote("target", "Target", "alice@target")
                    } else {
                        worker("target", "Target")
                    };
                    let other = remote("other", "Other", "bob@other");
                    let mut existing = session("$1", "existing");
                    existing.path = "/not/inherited".into();
                    let mut state = if with_groups {
                        grouped_state(&[]).0
                    } else {
                        State::default()
                    };
                    state.computers =
                        computers::used_state(&[other.clone(), target.clone()]).computers;
                    let mut harness = Harness::with_state(
                        vec![other.clone(), target.clone()],
                        vec![
                            ready(&other, vec![session("$9", "other")]),
                            ready(
                                &target,
                                if with_sessions {
                                    vec![existing]
                                } else {
                                    vec![]
                                },
                            ),
                        ],
                        state,
                    );
                    select_create_session(&mut harness, "target");
                    if activation == "click" {
                        harness.buffer(120, 40);
                        let area = harness.picker.list_area;
                        let y = harness.picker.cursor.unwrap() - harness.picker.list_state.offset();
                        let command = harness.picker.mouse(wheel(
                            MouseEventKind::Down(event::MouseButton::Left),
                            area.x,
                            area.y + y as u16,
                        ));
                        harness.drive(command);
                    } else {
                        harness.press(&[activation]);
                    }
                    let form = harness
                        .picker
                        .creation
                        .as_ref()
                        .expect("target's creation form");
                    assert_eq!(form.worker, target);
                    assert_eq!(form.selected_group(), None);
                    assert!(harness.picker.group_dialog.is_none());
                    assert!(harness.picker.creation_pending.is_none());
                    assert!(harness.launched().is_empty());
                    let view = harness.rendered(120, 40);
                    assert_eq!(view.contains("Group (optional)"), with_groups, "{view}");
                    assert_eq!(view.contains("Ungrouped"), with_groups, "{view}");
                    assert!(
                        !view.contains("choose computer") && !view.contains("choose group"),
                        "{view}"
                    );
                    harness.press(&["new-work", "up"]);
                    let Some(Command::Create {
                        worker, request, ..
                    }) = harness
                        .picker
                        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                    else {
                        panic!("explicit confirmation submits creation");
                    };
                    assert_eq!(worker, target);
                    assert_eq!(request.name, "new-work");
                    assert_eq!(request.directory, "~");
                    let created = session("$7", "new-work");
                    let command = harness.picker.update(Message::Created {
                        worker,
                        result: Ok((created.clone(), vec![created])),
                    });
                    harness.drive(command);
                    assert_eq!(harness.launched()[0].worker, target);
                    assert_eq!(
                        harness.picker.state.groups.group_for("target", "new-work"),
                        None,
                    );
                    assert_eq!(
                        harness.picker.state.groups.group_for("other", "new-work"),
                        None
                    );
                }
            }
        }
    }
}

#[test]
fn computer_create_actions_follow_sessions_hide_during_filter_and_require_ready_status() {
    let target = remote("target", "Target", "alice@target");
    let mut harness = Harness::new(
        vec![target.clone()],
        vec![ready(&target, vec![session("$1", "existing")])],
    );
    assert_eq!(
        harness.picker.selected_session().unwrap().1.name,
        "existing"
    );
    harness.press(&["down"]);
    assert!(harness.picker.current_row().unwrap().kind == RowKind::CreateSession);
    harness.press(&["/", "existing"]);
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::CreateSession | RowKind::CreateGroup))
    );
    harness.press(&["esc"]);
    assert!(harness.picker.current_row().unwrap().kind == RowKind::CreateSession);
    harness
        .picker
        .update(Message::Checked(ready(&target, vec![])));
    assert!(harness.picker.current_row().unwrap().kind == RowKind::CreateSession);
    harness.press(&["enter"]);
    assert_eq!(harness.picker.creation.as_ref().unwrap().worker, target);
    harness.press(&["esc"]);
    for status in [Status::AuthRequired, Status::HostTrust, Status::Unreachable] {
        harness
            .picker
            .update(Message::Checked(failed(&target, status, "access required")));
        assert!(
            !harness
                .picker
                .rows
                .iter()
                .any(|row| row.kind == RowKind::CreateSession)
        );
        assert!(harness.picker.current_row().is_none());
        harness.press(&["enter", "tab"]);
        assert!(harness.picker.creation.is_none());
        assert!(harness.picker.input.is_none());
        assert!(harness.launched().is_empty());
        harness.picker.cursor = harness.picker.rows.iter().position(|row| {
            row.kind == RowKind::Computer
                && harness
                    .picker
                    .row_entry(*row)
                    .is_some_and(|entry| entry.worker == target)
        });
        harness.picker.remember();
        if status == Status::Unreachable {
            let Some(Command::Scan { workers, .. }) = harness.picker.activate() else {
                panic!("failed computer should retry without a sign-in prompt");
            };
            assert_eq!(workers, vec![target.clone()]);
            assert!(harness.picker.input.is_none());
            harness.picker.update(Message::Inventory {
                generation: harness.picker.generation,
                inventory: None,
            });
        } else {
            harness.press(&["enter"]);
            assert_eq!(harness.picker.input.as_ref().unwrap().key, "target");
            harness.press(&["esc"]);
        }
        harness
            .picker
            .update(Message::Checked(ready(&target, vec![])));
        select_create_session(&mut harness, "target");
    }
}

#[test]
fn computer_creation_form_rejects_changed_endpoint_without_creating_elsewhere() {
    let target = remote("target", "Target", "alice@target");
    let (mut state, _) = grouped_state(&[]);
    state.computers = computers::used_state(std::slice::from_ref(&target)).computers;
    let mut harness =
        Harness::with_state(vec![target.clone()], vec![ready(&target, vec![])], state);
    select_create_session(&mut harness, "target");
    harness.press(&["enter"]);
    harness.picker.entries[0].worker.destination = Some("bob@replacement".into());
    harness.press(&["new-work", "up", "enter"]);
    assert!(harness.picker.creation.is_some());
    assert!(harness.picker.creation_pending.is_none());
    assert!(harness.launched().is_empty());
    assert!(
        harness
            .picker
            .creation
            .as_ref()
            .unwrap()
            .error
            .contains("no longer ready")
    );
}

#[test]
fn empty_computer_creation_opens_form_directly_even_with_groups() {
    for activation in ["enter", "n"] {
        let computer = remote("box", "Buildbox", "alice@box");
        let (mut state, _) = grouped_state(&[]);
        state.computers = computers::used_state(std::slice::from_ref(&computer)).computers;
        let mut harness = Harness::with_state(
            vec![computer.clone()],
            vec![ready(&computer, vec![])],
            state,
        );
        harness.press(&["G", "up", activation]);
        let view = harness.rendered(120, 40);
        assert!(
            view.contains("Group") && view.contains("Ungrouped"),
            "{view}"
        );
        assert!(
            !view.contains("choose computer") && !view.contains("choose group"),
            "{view}"
        );
        let form = harness.picker.creation.as_ref().expect("direct form");
        assert_eq!(form.worker, computer);
        assert_eq!(form.selected_group(), None);
        harness.press(&["esc"]);
        assert!(harness.picker.creation.is_none());
        assert!(harness.effects.borrow().states.is_empty());
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn form_group_choice_uses_opening_snapshot_and_assigns_only_after_success() {
    let (mut state, project) = grouped_state(&[]);
    state
        .groups
        .apply(GroupChange::Create {
            name: "Second group",
            sessions: &[],
        })
        .unwrap();
    let mut harness = two_computers(state);
    select_create_session(&mut harness, "right");
    harness.press(&["enter", "new-work"]);
    harness.picker.state.groups.groups.reverse();
    harness.press(&["down", "down", "down", "enter", "tab", "down"]);
    let Some(Command::Create {
        worker, request, ..
    }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("form submission creates the selected work");
    };
    assert_eq!(worker.key, "right");
    assert_eq!(request.name, "new-work");
    assert!(harness.effects.borrow().states.is_empty());
    assert_eq!(
        harness.picker.state.groups.group_for("right", "new-work"),
        None
    );
    let created = session("$7", "new-work");
    let command = harness.picker.update(Message::Created {
        worker,
        result: Ok((created.clone(), vec![created])),
    });
    harness.drive(command);
    assert_eq!(
        harness.picker.state.groups.group_for("right", "new-work"),
        Some(project)
    );
    assert_eq!(harness.launched()[0].worker.key, "right");
}

#[test]
fn cancelled_group_creation_never_assigns_a_late_success() {
    let (state, _) = grouped_state(&[]);
    let mut harness = two_computers(state);
    harness.press(&["n", "enter", "new-work", "up"]);
    let Some(Command::Create { worker, cancel, .. }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("explicit form submission");
    };
    harness.press(&["esc"]);
    let created = session("$7", "new-work");
    let command = harness.picker.update(Message::Created {
        worker,
        result: Ok((created.clone(), vec![created])),
    });
    assert!(matches!(command, Some(Command::Discover { .. })));
    assert!(cancel.is_cancelled());
    assert_eq!(
        harness.picker.state.groups.group_for("left", "new-work"),
        None
    );
    assert!(harness.effects.borrow().states.is_empty());
    assert!(harness.launched().is_empty());
}

#[test]
fn trailing_create_actions_align_below_items_at_wide_and_narrow_widths() {
    for with_groups in [false, true] {
        for (width, height) in [(120, 40), (60, 72)] {
            let left = worker("left", "Studio");
            let right = remote("right", "Buildbox", "alice@buildbox");
            let empty = remote("empty", "Vacant", "alice@vacant");
            let offline = remote("offline", "Offline", "alice@offline");
            let locked = remote("locked", "Locked", "alice@locked");
            let mut state = enabled_state();
            state.computers = computers::used_state(&[
                right.clone(),
                empty.clone(),
                offline.clone(),
                locked.clone(),
            ])
            .computers;
            if with_groups {
                for (name, sessions) in [
                    ("Project", vec![key("left", "alpha")]),
                    ("Research", vec![key("right", "beta")]),
                    ("Empty group", vec![]),
                ] {
                    state
                        .groups
                        .apply(GroupChange::Create {
                            name,
                            sessions: &sessions,
                        })
                        .unwrap();
                }
            }
            let mut harness = Harness::with_state(
                vec![
                    left.clone(),
                    right.clone(),
                    empty.clone(),
                    offline.clone(),
                    locked.clone(),
                ],
                vec![
                    ready(
                        &left,
                        vec![
                            session("$1", "alpha"),
                            session("$2", "zeta"),
                            session("$3", "finished"),
                        ],
                    ),
                    ready(&right, vec![session("$1", "beta")]),
                    ready(&empty, vec![]),
                    failed(&offline, Status::Unreachable, "offline"),
                    failed(&locked, Status::AuthRequired, "sign in"),
                ],
                state,
            );
            harness.picker.update(Message::Checked(ready(
                &left,
                vec![session("$1", "alpha"), session("$2", "zeta")],
            )));
            let buffer = harness.buffer(width, height);
            let area = harness.picker.list_area;
            let rows: Vec<String> = (area.y..area.bottom())
                .map(|y| {
                    (area.x..area.right())
                        .map(|x| buffer[(x, y)].symbol())
                        .collect()
                })
                .collect();
            let position = |label: &str| {
                rows.iter()
                    .position(|row| row.contains(label))
                    .unwrap_or_else(|| panic!("{label}: {rows:#?}"))
            };
            let column = |row: &str, label: &str| row[..row.find(label).unwrap()].chars().count();
            let groups = position("Groups");
            let new_group = position("+ New group…");
            if with_groups {
                let project = position("Project");
                let research = position("Research");
                let empty_group = position("Empty group");
                assert!(groups < project && project + 1 < research);
                assert!(rows[project + 1].contains("alpha"));
                assert!(rows[research + 1].contains("beta"));
                assert_eq!(empty_group, research + 3);
                assert_eq!(new_group, empty_group + 2);
                for action in [project + 2, research + 2, empty_group + 1] {
                    assert!(rows[action].contains("+ New session…"));
                    assert_eq!(
                        column(&rows[action], "+"),
                        column(&rows[project + 1], "alpha")
                    );
                }
                assert_eq!(column(&rows[new_group], "+"), column(&rows[project], "▾"));
            } else {
                assert_eq!(new_group, groups + 1);
            }
            let computers = position("Computers");
            assert!(new_group < computers);
            let studio = rows
                .iter()
                .enumerate()
                .skip(computers + 1)
                .find(|(_, row)| row.contains("Studio"))
                .unwrap()
                .0;
            let studio_action = if with_groups {
                assert!(rows[studio + 1].contains("zeta"));
                assert!(rows[studio + 3].contains("Grouped / pinned (1)"));
                studio + 2
            } else {
                assert!(rows[studio + 1].contains("alpha"));
                assert!(rows[studio + 2].contains("zeta"));
                studio + 3
            };
            assert!(rows[studio_action].contains("+ New session…"));
            assert!(rows[studio + 4].contains("Session history (1)"));
            assert!(!rows.iter().any(|row| row.contains("finished")));
            let buildbox = rows
                .iter()
                .enumerate()
                .skip(computers + 1)
                .find(|(_, row)| row.contains("Buildbox"))
                .unwrap()
                .0;
            let buildbox_action = if with_groups {
                assert!(rows[buildbox + 2].contains("Grouped / pinned (1)"));
                buildbox + 1
            } else {
                assert!(rows[buildbox + 1].contains("beta"));
                buildbox + 2
            };
            assert!(rows[buildbox_action].contains("+ New session…"));
            let vacant = position("Vacant");
            assert!(rows[vacant + 1].contains("+ New session…"));
            let name_column = column(
                &rows[studio + 1],
                if with_groups { "zeta" } else { "alpha" },
            );
            for index in [studio_action, buildbox_action, vacant + 1] {
                assert_eq!(column(&rows[index], "+"), name_column);
                let cell = &buffer[(area.x + name_column as u16, area.y + index as u16)];
                assert_eq!(cell.fg, harness.picker.tint.secondary().fg.unwrap());
                assert!(cell.modifier.contains(Modifier::DIM));
            }
            let group_column = column(&rows[new_group], "+");
            let group_cell = &buffer[(area.x + group_column as u16, area.y + new_group as u16)];
            assert_eq!(group_cell.fg, harness.picker.tint.secondary().fg.unwrap());
            assert!(group_cell.modifier.contains(Modifier::DIM));
            for name in ["Offline", "Locked"] {
                let unavailable = position(name);
                assert!(
                    rows.get(unavailable + 1)
                        .is_none_or(|row| !row.contains("+ New session"))
                );
            }
            assert!(harness.launched().is_empty());
            assert!(harness.picker.creation.is_none());
        }
    }
}

#[test]
fn trailing_create_actions_keep_selected_labels_visible() {
    let computer = worker("box", "Computer");
    for (width, height) in [(120, 30), (60, 24)] {
        let mut harness = Harness::with_state(
            vec![computer.clone()],
            vec![ready(&computer, vec![session("$1", "work")])],
            enabled_state(),
        );
        for (navigation, label) in [("g", "+ New group…"), ("G", "+ New session…")] {
            harness.press(&[navigation]);
            let buffer = harness.buffer(width, height);
            let area = harness.picker.list_area;
            let y = area.y
                + (harness.picker.cursor.unwrap() - harness.picker.list_state.offset()) as u16;
            let row: String = (area.x..area.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            assert!(row.contains(label), "{row}");
            assert_eq!(harness.selected_rows(&buffer), [row.trim_end()]);
            let x = row[..row.find('+').unwrap()].chars().count() as u16 + area.x;
            let cell = &buffer[(x, y)];
            assert!(cell.modifier.contains(Modifier::BOLD | Modifier::REVERSED));
            assert!(!cell.modifier.contains(Modifier::DIM));
        }
        assert!(harness.launched().is_empty());
        assert!(harness.picker.creation.is_none());
    }
}

#[test]
fn trailing_create_actions_keep_targets_through_filter_rescan_and_reorder() {
    for create_group in [false, true] {
        let (mut state, _) = grouped_state(&[]);
        state
            .groups
            .apply(GroupChange::Create {
                name: "Second",
                sessions: &[],
            })
            .unwrap();
        let mut harness = two_computers(state);
        let target = harness.picker.entries[1].worker.clone();
        if create_group {
            harness.press(&["g", "down", "down", "down", "down"]);
        } else {
            select_create_session(&mut harness, "right");
        }
        let selection = harness.picker.selection.clone();
        let kind = harness.picker.current_row().unwrap().kind;
        harness.press(&["/", "alpha"]);
        let filtered = harness.rendered(120, 40);
        assert!(!filtered.contains("+ New session") && !filtered.contains("+ New group"));
        harness.press(&["esc"]);
        assert_eq!(harness.picker.selection, selection);
        harness.picker.state.groups.groups.reverse();
        let left = harness.picker.entries[0].worker.clone();
        let mut newer = session("$2", "newer");
        newer.activity = NOW + 1;
        let inventories = [
            ready(&left, vec![newer.clone(), session("$1", "alpha")]),
            ready(&target, vec![session("$1", "alpha"), newer]),
        ];
        harness.picker.services.scan = Arc::new(move |_, _| {
            let (sender, receiver) = mpsc::channel();
            for inventory in &inventories {
                sender.send(inventory.clone()).unwrap();
            }
            receiver
        });
        harness.press(&["r"]);
        assert_eq!(harness.picker.selection, selection);
        assert!(harness.picker.current_row().unwrap().kind == kind);
        let buffer = harness.buffer(120, 40);
        let selected = harness.selected_rows(&buffer);
        let label = if create_group {
            "+ New group…"
        } else {
            "+ New session…"
        };
        assert!(
            matches!(selected.as_slice(), [row] if row.contains(label)),
            "{selected:?}"
        );
        assert!(harness.launched().is_empty());
        assert!(harness.picker.creation_pending.is_none());
        harness.press(&["enter"]);
        if create_group {
            assert!(matches!(
                harness.picker.group_dialog,
                Some(crate::tui::groups::Dialog::Name { id: None, ref sessions, .. })
                    if sessions.is_empty()
            ));
            assert!(harness.picker.creation.is_none());
        } else {
            assert_eq!(harness.picker.creation.as_ref().unwrap().worker, target);
            assert!(harness.picker.group_dialog.is_none());
        }
        assert!(harness.launched().is_empty());
        assert!(harness.picker.creation_pending.is_none());
    }
}

fn reconnect_fixture() -> (Harness, Worker, GroupId) {
    let local = worker("local", "Laptop");
    let computer = remote("box", "d3vbox", "alice@d3vbox");
    let (mut state, group) = grouped_state(&[
        key("local", "running"),
        key("box", "alpha"),
        key("box", "beta"),
    ]);
    for name in ["alpha", "beta", "alpha"] {
        state.pins.push(Pin {
            worker: "box".into(),
            session: name.into(),
        });
    }
    state.computers = computers::used_state(std::slice::from_ref(&computer)).computers;
    let mut harness = Harness::with_state(
        vec![local.clone(), computer.clone()],
        vec![
            ready(&local, vec![session("$1", "running")]),
            ready(
                &computer,
                vec![session("$2", "alpha"), session("$3", "beta")],
            ),
        ],
        state,
    );
    let mut replacement = session("$2", "alpha");
    replacement.created += 1;
    harness.picker.update(Message::Checked(ready(
        &computer,
        vec![replacement, session("$3", "beta")],
    )));
    harness.picker.update(Message::Checked(failed(
        &computer,
        Status::Unreachable,
        "connection refused",
    )));
    (harness, computer, group)
}

fn select_reconnect(harness: &mut Harness, section: WorkSection) {
    let index = harness.picker.rows.iter().position(|row| {
        matches!(row.kind, RowKind::Reconnect { section: current, .. } if current == section)
    }).expect("saved-session summary");
    harness.picker.cursor = Some(index);
    harness.picker.remember();
}

#[test]
fn reconnect_summaries_count_names_filter_members_and_preserve_collapse() {
    let (mut harness, _, group) = reconnect_fixture();
    let view = harness.rendered(120, 40);
    assert!(
        view.contains("2 saved sessions") && !view.contains("3 saved sessions"),
        "{view}"
    );
    assert!(
        view.contains("running") && view.contains("d3vbox"),
        "{view}"
    );
    assert!(
        !view.contains("Cached") && !view.contains("alpha"),
        "{view}"
    );
    select_reconnect(&mut harness, WorkSection::Group(group));
    let selected = harness.picker.selection.clone();
    for (query, count) in [("ALPHA", 1), ("beta", 1), ("Project", 2), ("d3vbox", 2)] {
        harness.press(&["/", query]);
        for section in [WorkSection::Pinned, WorkSection::Group(group)] {
            assert!(harness.picker.rows.iter().any(|row| {
                matches!(row.kind, RowKind::Reconnect { count: current, section: s } if current == count && s == section)
            }), "{query}");
        }
        harness.press(&["esc"]);
        assert_eq!(harness.picker.selection, selected);
    }
    harness
        .picker
        .persist_group(GroupChange::ToggleCollapsed(group));
    harness.picker.rebuild();
    assert!(harness.picker.current_row().is_none());
    harness.press(&["enter"]);
    assert!(harness.picker.input.is_none());
    harness.press(&["/", "alpha"]);
    assert!(harness.picker.current_row().is_some());
    assert!(harness.picker.state.groups.collapsed.contains(&group));
    harness.press(&["esc"]);
    assert!(harness.picker.current_row().is_none());
    harness
        .picker
        .persist_group(GroupChange::ToggleCollapsed(group));
    harness.picker.rebuild();
    assert_eq!(harness.picker.selection, selected);
    assert!(harness.launched().is_empty());
}

#[test]
fn reconnect_summary_sign_in_cancel_failure_and_refresh_keep_exact_section() {
    for section_is_pin in [false, true] {
        let (mut harness, computer, group) = reconnect_fixture();
        let section = if section_is_pin {
            WorkSection::Pinned
        } else {
            WorkSection::Group(group)
        };
        select_reconnect(&mut harness, section);
        let selected = harness.picker.selection.clone();
        let state = harness.picker.state.clone();
        harness.press(&[" ", "f", "x", "m"]);
        assert!(harness.picker.marked.is_empty());
        assert!(harness.picker.ending.is_none());
        let Some(super::super::groups::Dialog::Manage { sessions, cursor }) =
            &harness.picker.group_dialog
        else {
            panic!("group management");
        };
        assert!(sessions.is_empty());
        assert_eq!(*cursor, if section_is_pin { 0 } else { 1 });
        harness.press(&["esc"]);
        let Some(Command::Scan { workers, .. }) = harness
            .picker
            .key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
        else {
            panic!("Tab retries the saved computer");
        };
        assert_eq!(workers, vec![computer.clone()]);
        assert!(harness.picker.input.is_none());
        harness.picker.update(Message::Inventory {
            generation: harness.picker.generation,
            inventory: None,
        });
        assert_eq!(harness.picker.selection, selected);
        assert_eq!(harness.picker.state.pins, state.pins);
        assert_eq!(harness.picker.state.groups, state.groups);
        assert!(harness.launched().is_empty());
        harness.picker.update(Message::Checked(failed(
            &computer,
            Status::AuthRequired,
            "permission denied",
        )));
        harness.press(&["enter", "enter"]);
        assert_eq!(harness.launched().len(), 1);
        assert_eq!(harness.launched()[0].worker, computer);
        assert!(harness.launched()[0].session.is_none());
        harness.picker.update(Message::Checked(failed(
            &computer,
            Status::AuthRequired,
            "permission denied",
        )));
        assert_eq!(harness.picker.selection, selected);
        assert!(matches!(
            harness.picker.current_row().unwrap().kind,
            RowKind::Reconnect { count: 2, .. }
        ));
        let command = harness.picker.rescan(false);
        assert!(matches!(command, Command::Discover { .. }));
        assert!(harness.picker.activate().is_none());
        assert!(harness.picker.notice.contains("Still probing"));
        assert!(harness.picker.input.is_none());
        harness.picker.update(Message::Checked(ready(
            &computer,
            vec![session("$9", "beta"), session("$8", "alpha")],
        )));
        let row = harness.picker.current_row().unwrap();
        assert!(match section {
            WorkSection::Pinned => row.kind == RowKind::Pinned,
            WorkSection::Group(id) => row.kind == RowKind::GroupSession(id),
            WorkSection::Computer => false,
        });
        assert_eq!(harness.picker.selected_session().unwrap().0, computer);
        assert_eq!(harness.launched().len(), 1, "refresh must not attach");
    }
}

#[test]
fn reconnect_summaries_exclude_ended_absent_retired_and_out_of_scope_routes() {
    for change in ["ready", "absent", "route", "local-only", "invalid"] {
        let (mut harness, computer, _) = reconnect_fixture();
        let state = harness.picker.state.clone();
        match change {
            "ready" => {
                harness
                    .picker
                    .update(Message::Checked(ready(&computer, vec![])));
            }
            "absent" => {
                harness.picker.update(Message::Discovered {
                    generation: harness.picker.generation,
                    result: Ok(discovery(vec![], String::new())),
                });
            }
            "route" => {
                let replacement = remote("box", "d3vbox", "other@replacement");
                harness.picker.update(Message::Discovered {
                    generation: harness.picker.generation,
                    result: Ok(discovery(vec![replacement.clone()], String::new())),
                });
                harness.picker.update(Message::Checked(failed(
                    &replacement,
                    Status::AuthRequired,
                    "sign in",
                )));
            }
            "local-only" => {
                let mut report = discovery(vec![computer], String::new());
                report.scope = crate::workers::DiscoveryScope::new(
                    &Default::default(),
                    &crate::options::Options {
                        local_only: true,
                        ..Default::default()
                    },
                )
                .unwrap();
                harness.picker.update(Message::Discovered {
                    generation: harness.picker.generation,
                    result: Ok(report),
                });
            }
            "invalid" => {
                harness.picker.update(Message::Discovered {
                    generation: harness.picker.generation,
                    result: Err("configuration unavailable".into()),
                });
            }
            _ => unreachable!(),
        }
        assert!(
            !harness
                .picker
                .rows
                .iter()
                .any(|row| matches!(row.kind, RowKind::Reconnect { .. })),
            "{change}"
        );
        assert_eq!(harness.picker.state.pins, state.pins);
        assert_eq!(harness.picker.state.groups, state.groups);
        assert!(harness.launched().is_empty());
        if change == "ready" {
            harness.select_history("box");
            harness.press(&["enter"]);
            let view = harness.rendered(120, 40);
            assert!(view.contains("Cached") && view.contains("alpha"), "{view}");
        }
    }
}

#[test]
fn reconnect_activation_rechecks_scope_and_prompt_rechecks_route() {
    let (mut harness, computer, group) = reconnect_fixture();
    select_reconnect(&mut harness, WorkSection::Group(group));
    harness.picker.continuity.probe_targets.clear();
    assert!(harness.picker.activate().is_none());
    assert!(harness.picker.input.is_none());
    assert!(harness.picker.notice.contains("remembered only"));
    harness
        .picker
        .continuity
        .probe_targets
        .push(crate::state::WorkspaceHost::from_worker(&computer));
    harness.picker.update(Message::Checked(failed(
        &computer,
        Status::AuthRequired,
        "permission denied",
    )));
    harness.press(&["enter"]);
    assert!(harness.picker.input.is_some());
    let replacement = remote("box", "d3vbox", "other@replacement");
    harness.picker.update(Message::Discovered {
        generation: harness.picker.generation,
        result: Ok(discovery(vec![replacement], String::new())),
    });
    harness.press(&["enter"]);
    assert!(harness.launched().is_empty());
    assert!(harness.picker.notice.contains("changed"));
    harness.press(&["esc"]);
    assert!(harness.picker.input.is_none());
}

#[test]
fn reconnect_summary_mouse_selects_then_connects_and_compact_hints_name_action() {
    let (mut harness, _, group) = reconnect_fixture();
    for width in [60, 100, 120] {
        select_reconnect(&mut harness, WorkSection::Group(group));
        let view = harness.rendered(width, 30);
        assert!(
            view.contains("d3vbox") && view.contains("reconnect"),
            "{view}"
        );
        assert!(
            !view.contains("end session") && !view.contains("space select"),
            "{view}"
        );
    }
    let screen = harness.picker.screen();
    assert!(screen.detail.contains("unknown"));
    assert!(
        screen
            .lines
            .iter()
            .any(|line| line.to_string().contains("alice@d3vbox"))
    );
    let computer = harness
        .picker
        .entries
        .iter()
        .position(|entry| entry.worker.key == "box")
        .unwrap();
    let original = std::mem::replace(
        &mut harness.picker.entries[computer].worker.name,
        "group-fixture".into(),
    );
    let compact = harness.rendered(80, 24);
    assert!(compact.contains("2 saved · group-fixture"), "{compact}");
    harness.picker.entries[computer].worker.name = original;
    harness.press(&["g"]);
    harness.buffer(120, 40);
    let index = harness.picker.rows.iter().position(|row| {
        matches!(row.kind, RowKind::Reconnect { section: WorkSection::Group(id), .. } if id == group)
    }).unwrap();
    let click = harness.row_click(index);
    assert!(harness.picker.mouse(click).is_none());
    assert!(harness.picker.input.is_none());
    assert!(harness.launched().is_empty());
    let Some(Command::Scan { workers, .. }) = harness.picker.mouse(click) else {
        panic!("second click retries the selected computer");
    };
    assert_eq!(workers[0].destination.as_deref(), Some("alice@d3vbox"));
    assert!(harness.picker.input.is_none());
    harness.press(&["i"]);
    assert!(matches!(
        harness.picker.continuity.panel,
        Some(super::super::continuity::Panel::Computer(_))
    ));
    assert!(harness.launched().is_empty());
}

#[test]
fn reconnect_all_offline_and_empty_groups_keep_metadata_without_session_actions() {
    let computer = remote("box", "d3vbox", "alice@d3vbox");
    let (mut state, group) =
        grouped_state(&[key("box", "never-observed"), key("missing", "absent")]);
    state
        .groups
        .apply(GroupChange::Create {
            name: "Empty",
            sessions: &[],
        })
        .unwrap();
    state.computers = computers::used_state(std::slice::from_ref(&computer)).computers;
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![failed(&computer, Status::Unreachable, "offline")],
        state,
    );
    let view = harness.rendered(120, 30);
    assert!(
        view.contains("Project") && view.contains("Empty") && view.contains("1 saved session"),
        "{view}"
    );
    assert!(
        !view.contains("never-observed") && !view.contains("absent"),
        "{view}"
    );
    select_reconnect(&mut harness, WorkSection::Group(group));
    harness.press(&[" ", "f", "x"]);
    let Some(Command::Scan { workers, .. }) = harness.picker.activate() else {
        panic!("reconnect retries unavailable computer");
    };
    assert_eq!(workers, vec![computer]);
    assert!(harness.picker.marked.is_empty());
    assert!(harness.picker.state.pins.is_empty());
    assert!(harness.picker.ending.is_none());
    assert!(harness.picker.input.is_none());
    assert_eq!(
        harness.picker.state.groups.group_for("missing", "absent"),
        Some(group)
    );
    assert!(harness.launched().is_empty());
}

#[test]
fn reconnect_sign_in_terminal_failure_and_cancel_preserve_group_selection() {
    let _environment = crate::test_support::env_read();
    for result in [Ok(exit_codes::INTERRUPTED), Err("Connection lost".into())] {
        let mut harness = sign_in_harness();
        assert!(harness.picker.persist_group(GroupChange::SetEnabled(true)));
        harness.picker.persist_group(GroupChange::Create {
            name: "Remote work",
            sessions: &[key("box", "saved-name")],
        });
        let group = harness.picker.state.groups.groups[0].id;
        harness.picker.rebuild();
        select_reconnect(&mut harness, WorkSection::Group(group));
        let selected = harness.picker.selection.clone();
        harness.picker.terminal_focused = false;
        assert!(harness.picker.activate().is_none());
        assert!(harness.picker.terminal_focused);
        assert!(harness.picker.input.is_none());
        assert!(harness.picker.finish_terminal(result).is_none());
        assert_eq!(harness.picker.selection, selected);
        assert!(harness.picker.active.is_none());
        assert!(matches!(
            harness.picker.current_row().unwrap().kind,
            RowKind::Reconnect { count: 1, .. }
        ));
        assert!(harness.launched().is_empty());
    }
}

fn open_groups_setting(harness: &mut Harness) {
    harness
        .picker
        .key(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
    harness.press(&["down", "down", "down", "down"]);
}

#[test]
fn experimental_groups_default_off_and_fifth_settings_row_persists_across_restart() {
    let dir = crate::test_support::TempDir::new();
    let path = dir.path().join("state.json").to_str().unwrap().to_owned();
    let mut harness = two_computers(load_state(&path).unwrap());
    let saved_path = path.clone();
    harness.picker.services.update_state =
        Box::new(move |change| update_state(&saved_path, change));
    let before = harness.rendered(120, 30);
    assert!(
        !before.contains("Groups") && !before.contains("New group"),
        "{before}"
    );
    assert!(
        before.contains("Computers") && before.contains("New session"),
        "{before}"
    );
    open_groups_setting(&mut harness);
    let settings = harness.rendered(140, 30);
    let labels = [
        "Remember workspaces (experimental)",
        "Saved workspaces",
        "Computer:",
        "Set up exact OMP recovery",
        "[ ] Groups (experimental)",
    ];
    let positions: Vec<_> = labels
        .iter()
        .map(|label| settings.find(label).unwrap())
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{settings}"
    );
    let buffer = harness.buffer(140, 30);
    let bar = harness.picker.tint.selected();
    let selected: Vec<String> = (0..30)
        .flat_map(|y| {
            let cells: Vec<_> = (0..140).map(|x| &buffer[(x, y)]).collect();
            cells
                .split(|cell| cell.symbol() == "│")
                .filter(|panel| !panel.is_empty() && panel.iter().all(|cell| is_bar(cell, bar)))
                .map(|panel| panel.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
        })
        .filter(|panel| labels.iter().any(|label| panel.contains(label)))
        .collect();
    assert!(
        matches!(selected.as_slice(), [row] if row.trim_end() == labels[4]),
        "{selected:?}"
    );
    harness.press(&["enter", "esc"]);
    assert!(harness.rendered(120, 30).contains("+ New group"));
    assert!(load_state(&path).unwrap().groups.enabled);
    assert!(!harness.picker.state.remember_workspaces);
    harness.press(&["m", "n", "Restored project", "enter"]);
    let id = harness.picker.state.groups.groups[0].id;
    assert!(harness.picker.persist_group(GroupChange::Assign {
        sessions: &[key("left", "alpha")],
        group: Some(id),
    }));
    assert!(
        harness
            .picker
            .persist_group(GroupChange::ToggleCollapsed(id))
    );
    let saved = harness.picker.state.groups.clone();
    open_groups_setting(&mut harness);
    harness.press(&[" ", "esc"]);
    assert!(!harness.rendered(120, 30).contains("Restored project"));
    let mut restarted = two_computers(load_state(&path).unwrap());
    assert!(!restarted.picker.state.groups.enabled);
    let saved_path = path.clone();
    restarted.picker.services.update_state =
        Box::new(move |change| update_state(&saved_path, change));
    open_groups_setting(&mut restarted);
    restarted.press(&["enter", "esc"]);
    assert_eq!(restarted.picker.state.groups, saved);
    assert!(restarted.rendered(120, 30).contains("Restored project"));
    assert!(restarted.launched().is_empty());
    assert!(!Path::new(&path).exists());
}

#[test]
fn experimental_groups_failed_toggle_keeps_effective_state_and_reports_failure() {
    for enabled in [false, true] {
        let (mut state, _) = grouped_state(&[key("left", "alpha")]);
        state
            .groups
            .apply(GroupChange::SetEnabled(enabled))
            .unwrap();
        let mut harness = two_computers(state);
        let before = harness.picker.state.clone();
        harness.picker.services.update_state = Box::new(|_| Err("disk full".into()));
        open_groups_setting(&mut harness);
        harness.press(&[" "]);
        assert_eq!(harness.picker.state, before);
        let settings = harness.rendered(140, 30);
        assert!(settings.contains("disk full"), "{settings}");
        harness.press(&["esc"]);
        assert_eq!(harness.rendered(120, 30).contains("Project"), enabled);
        assert!(harness.effects.borrow().states.is_empty());
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn disabled_groups_hide_metadata_from_browse_attention_history_forms_and_actions() {
    let left = worker("left", "Studio");
    let right = remote("right", "Buildbox", "alice@buildbox");
    let live = with_agent(session("$1", "alpha"), AgentState::Waiting, None);
    let old = session("$2", "old");
    let (mut state, _) = grouped_state(&[
        key("left", "alpha"),
        key("left", "old"),
        key("right", "saved"),
    ]);
    state.groups.apply(GroupChange::SetEnabled(false)).unwrap();
    state.pins.push(Pin {
        worker: "right".into(),
        session: "saved".into(),
    });
    state.computers = computers::used_state(std::slice::from_ref(&right)).computers;
    let catalog = state.groups.clone();
    let mut harness = Harness::with_state(
        vec![left.clone(), right.clone()],
        vec![
            ready(&left, vec![live.clone(), old]),
            failed(&right, Status::Unreachable, "offline"),
        ],
        state,
    );
    harness
        .picker
        .update(Message::Checked(ready(&left, vec![live])));
    harness.select_history("left");
    harness.press(&["enter"]);
    let view = harness.rendered(180, 40);
    for hidden in ["Groups", "Project", "New group", "m groups", "space select"] {
        assert!(!view.contains(hidden), "{hidden}: {view}");
    }
    assert!(
        view.contains("Session history") && view.contains("old"),
        "{view}"
    );
    assert!(
        view.contains("Pinned") && view.contains("1 saved session"),
        "{view}"
    );
    harness.press(&["/", "Project"]);
    assert!(!harness.picker.rows.iter().copied().any(Picker::selectable));
    harness.press(&["esc", "v", "/", "Project"]);
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| harness.picker.session(*row).is_some())
    );
    harness.press(&["esc", "v"]);
    harness.picker.show_session("left", "$1");
    harness.press(&[" ", "m"]);
    assert!(harness.picker.marked.is_empty());
    assert!(harness.picker.group_dialog.is_none());
    assert_eq!(harness.picker.state.groups, catalog);
    assert!(harness.effects.borrow().states.is_empty());
    select_create_session(&mut harness, "left");
    harness.press(&["enter"]);
    let form = harness.rendered(120, 40);
    assert!(
        !form.contains("Group") && !form.contains("Ungrouped"),
        "{form}"
    );
    harness.press(&["new-work", "up"]);
    let Some(Command::Create {
        worker, request, ..
    }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("normal creation must remain available");
    };
    assert_eq!(request.name, "new-work");
    assert!(!request.create_directory);
    let created = session("$3", "new-work");
    let command = harness.picker.update(Message::Created {
        worker,
        result: Ok((created.clone(), vec![created])),
    });
    assert!(matches!(command, Some(Command::Launch(_))));
    assert!(harness.effects.borrow().states.is_empty());
    assert_eq!(harness.picker.state.groups, catalog);
}

#[test]
fn disabling_groups_clears_transient_selection_without_touching_agent_or_companion() {
    let _environment = crate::test_support::env_read();
    let mut harness = terminal_harness(&["/bin/cat"]);
    harness.picker.shell = Some(shell_fixture(&harness, "exec /bin/cat"));
    let started = harness.picker.active.as_ref().unwrap().started;
    let computer = harness.picker.active.as_ref().unwrap().worker.clone();
    let session = harness
        .picker
        .active
        .as_ref()
        .unwrap()
        .session
        .clone()
        .unwrap();
    harness
        .picker
        .key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    open_groups_setting(&mut harness);
    harness.press(&["enter", "esc", " ", "m", "n", "Project", "enter"]);
    let group = harness.picker.state.groups.groups[0].id;
    harness.press(&["down", " "]);
    assert!(matches!(
        harness.picker.selection,
        Selection::Grouped { .. }
    ));
    assert!(!harness.picker.marked.is_empty());
    let continuity = harness.picker.continuity.catalog.clone();
    open_groups_setting(&mut harness);
    harness.press(&[" ", "esc"]);
    assert!(harness.picker.marked.is_empty());
    assert!(harness.picker.group_dialog.is_none());
    assert!(matches!(
        harness.picker.selection,
        Selection::Session { .. }
    ));
    assert_eq!(
        harness.picker.selected_session(),
        Some((computer.clone(), session.clone()))
    );
    assert_eq!(
        harness
            .picker
            .state
            .groups
            .group_for(&computer.key, &session.name),
        Some(group)
    );
    assert_eq!(harness.picker.continuity.catalog, continuity);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(harness.picker.has_session_shell());
    assert!(!harness.picker.state.remember_workspaces);
    assert!(harness.launched().is_empty());
    harness
        .picker
        .key(KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE));
    harness.buffer(120, 30);
    assert!(harness.picker.shell_focused && harness.picker.shell_visible);
}

#[test]
fn fresh_preferences_clear_a_disabled_group_dialog_and_open_form_group_field() {
    let dir = crate::test_support::TempDir::new();
    let path = dir.path().join("state.json").to_str().unwrap().to_owned();
    update_state(&path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
    for form_open in [false, true] {
        update_state(&path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
        let mut harness = two_computers(load_state(&path).unwrap());
        let saved_path = path.clone();
        harness.picker.services.update_state =
            Box::new(move |change| update_state(&saved_path, change));
        if form_open {
            select_create_session(&mut harness, "left");
            harness.press(&["enter"]);
            assert!(harness.rendered(120, 40).contains("Group (optional)"));
        } else {
            harness.press(&[" ", "m"]);
            assert!(harness.picker.group_dialog.is_some());
        }
        update_state(&path, StateChange::Groups(GroupChange::SetEnabled(false))).unwrap();
        harness.picker.persist_state(StateChange::TogglePin {
            worker: "left",
            session: "alpha",
        });
        assert!(!harness.picker.state.groups.enabled);
        assert!(harness.picker.marked.is_empty());
        assert!(harness.picker.group_dialog.is_none());
        assert_eq!(harness.picker.creation.is_some(), form_open);
        let screen = harness.rendered(120, 40);
        assert!(
            !screen.contains("Group (optional)") && !screen.contains("New group"),
            "{screen}"
        );
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn groups_wait_for_cancelled_rename_to_settle_before_capturing_assignment() {
    let (mut state, _) = grouped_state(&[key("left", "alpha")]);
    state
        .groups
        .apply(GroupChange::Create {
            name: "Next",
            sessions: &[],
        })
        .unwrap();
    let next_group = state.groups.groups[1].id;
    let mut harness = two_computers(state);
    harness.picker.show_session("left", "$1");
    harness.press(&["R"]);
    harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    harness.press(&["renamed"]);
    let Some(Command::Rename {
        worker,
        session: original,
        ..
    }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("rename request");
    };
    harness.press(&["esc", "m"]);
    assert!(harness.picker.group_dialog.is_none());
    assert!(
        harness
            .rendered(120, 30)
            .contains("Waiting for the previous session request")
    );
    let renamed = Session {
        name: "renamed".into(),
        ..original.clone()
    };
    harness.picker.update(Message::Renamed {
        worker,
        session: original,
        result: Ok((renamed.clone(), vec![renamed])),
    });
    harness.press(&["m", "down", "enter"]);
    assert_eq!(
        harness.picker.state.groups.group_for("left", "renamed"),
        Some(next_group)
    );
    assert_eq!(harness.picker.state.groups.group_for("left", "alpha"), None);
    assert!(
        harness
            .rendered(120, 30)
            .contains("Assigned 1 sessions to Next")
    );
}

#[test]
fn group_changes_preserve_independent_storage_warnings() {
    for recovery in [false, true] {
        let dir = crate::test_support::TempDir::new();
        let path = dir.path().join("state.json").to_str().unwrap().to_owned();
        update_state(&path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
        let damaged = if recovery {
            format!("{path}.workspaces.json")
        } else {
            path.clone()
        };
        std::fs::write(&damaged, "{").unwrap();
        let state = crate::state::load_picker_state(&path).unwrap();
        let warning = state.storage_errors.join("\n");
        assert!(!warning.is_empty());
        let mut harness = Harness::with_state(vec![], vec![], state);
        let saved_path = path.clone();
        harness.picker.services.update_state =
            Box::new(move |change| update_state(&saved_path, change));
        harness.press(&["g", "enter", "Project", "enter"]);
        assert_eq!(harness.picker.state.groups.groups[0].name, "Project");
        let view = harness.rendered(240, 30);
        assert!(view.contains(&warning), "{view}");
        harness.press(&["enter"]);
        assert!(harness.rendered(240, 30).contains(&warning));
        assert_eq!(std::fs::read_to_string(damaged).unwrap(), "{");
    }
}

#[test]
fn narrow_group_dialogs_show_validation_and_save_errors_before_hints() {
    for (width, height) in [(20, 8), (40, 12), (80, 24)] {
        for (name, expected) in [
            ("", "Group name cannot be empty"),
            ("Ungrouped", "Ungrouped is reserved"),
        ] {
            let mut harness = Harness::with_state(vec![], vec![], enabled_state());
            harness.press(&["g", "enter", name, "enter"]);
            let view = harness.rendered(width, height);
            let plain = view.replace('│', " ");
            let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(plain.contains(expected), "{view}");
            assert!(view.contains('▏'), "{view}");
            assert!(harness.picker.state.groups.groups.is_empty());
        }
        let mut harness = Harness::with_state(vec![], vec![], enabled_state());
        harness.picker.services.update_state = Box::new(|_| Err("disk full".into()));
        harness.press(&["g", "enter", "Project", "enter"]);
        let view = harness.rendered(width, height);
        assert!(view.contains("disk full"), "{view}");
        assert!(view.contains("Project▏"), "{view}");
    }
}

#[test]
fn long_group_name_edits_keep_the_suffix_and_caret_visible() {
    for name in [
        format!("{}tail", "a".repeat(90)),
        format!("{}tail", "界".repeat(30)),
    ] {
        let mut harness = Harness::with_state(vec![], vec![], enabled_state());
        harness.press(&["g", "enter", &name]);
        for width in [20, 40, 80, 120] {
            let view = harness.rendered(width, 12);
            assert!(view.contains("tail▏"), "{view}");
        }
        harness.press(&["enter", "m", "r"]);
        for width in [20, 80] {
            let view = harness.rendered(width, 12);
            assert!(view.contains("tail▏"), "{view}");
        }
        harness.press(&["backspace"]);
        assert!(harness.rendered(20, 12).contains("tai▏"));
        harness.press(&["Z", "enter"]);
        assert_eq!(
            harness.picker.state.groups.groups[0].name,
            format!("{}Z", &name[..name.len() - 1])
        );
    }
}

#[test]
fn ended_group_and_pin_members_stay_hidden_after_outage_and_restart() {
    let dir = crate::test_support::TempDir::new();
    let path = dir
        .path()
        .join("continuity.json")
        .to_str()
        .unwrap()
        .to_owned();
    let (mut harness, computer, group) = reconnect_fixture();
    harness.picker.continuity.path = Some(path.clone());
    harness.picker.update(Message::Checked(ready(
        &computer,
        vec![session("$2", "alpha"), session("$3", "beta")],
    )));
    harness.picker.update(Message::Checked(ready(
        &computer,
        vec![session("$3", "beta")],
    )));
    harness.picker.update(Message::Checked(failed(
        &computer,
        Status::Unreachable,
        "offline",
    )));
    let state = harness.picker.state.clone();
    let catalog = crate::continuity::load(&path).unwrap();
    let mut restarted = Harness::with_state(
        vec![computer.clone()],
        vec![failed(&computer, Status::Unreachable, "offline")],
        state.clone(),
    );
    restarted.picker.continuity.catalog = catalog;
    restarted.picker.continuity.path = Some(path);
    restarted.picker.rebuild();
    for current in [&harness, &restarted] {
        for section in [WorkSection::Pinned, WorkSection::Group(group)] {
            assert!(current.picker.rows.iter().any(|row| matches!(
                row.kind,
                RowKind::Reconnect { count: 1, section: s } if s == section
            )));
            assert!(!current.picker.rows.iter().any(|row| matches!(
                row.kind,
                RowKind::Reconnect { count, section: s } if s == section && count != 1
            )));
        }
    }
    restarted
        .picker
        .update(Message::Checked(ready(&computer, vec![])));
    restarted.picker.update(Message::Checked(failed(
        &computer,
        Status::Unreachable,
        "offline",
    )));
    assert!(
        !restarted
            .picker
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::Reconnect { .. }))
    );
    assert!(
        restarted
            .picker
            .continuity
            .catalog
            .work
            .iter()
            .any(|work| work.name == "alpha")
    );
    restarted.picker.update(Message::Checked(ready(
        &computer,
        vec![session("$7", "alpha")],
    )));
    restarted.picker.update(Message::Checked(failed(
        &computer,
        Status::Unreachable,
        "offline",
    )));
    assert!(restarted.picker.rows.iter().any(|row| matches!(
        row.kind,
        RowKind::Reconnect { count: 1, section: WorkSection::Group(id) } if id == group
    )));
    assert_eq!(restarted.picker.state.groups, state.groups);
    assert_eq!(restarted.picker.state.pins, state.pins);
}

#[test]
fn creation_observes_other_live_group_members_in_its_inventory() {
    let computer = worker("left", "Studio");
    let existing = session("$1", "alpha");
    let (state, group) = grouped_state(&[key("left", "alpha")]);
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![existing.clone()])],
        state,
    );
    select_create_session(&mut harness, "left");
    harness.press(&["enter", "new-work", "up"]);
    let Some(Command::Create { worker, .. }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("creation request");
    };
    let created = session("$2", "new-work");
    let next = harness.picker.update(Message::Created {
        worker,
        result: Ok((created.clone(), vec![existing, created])),
    });
    assert!(matches!(next, Some(Command::Launch(_))));
    harness.picker.update(Message::Checked(failed(
        &computer,
        Status::Unreachable,
        "offline",
    )));
    assert!(harness.picker.rows.iter().any(|row| matches!(
        row.kind,
        RowKind::Reconnect { count: 1, section: WorkSection::Group(id) } if id == group
    )));
}
