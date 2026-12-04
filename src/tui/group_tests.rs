use super::*;

fn key(worker: &str, session: &str) -> SessionKey {
    SessionKey {
        worker: worker.into(),
        session: session.into(),
    }
}

fn grouped_state(sessions: &[SessionKey]) -> (State, GroupId) {
    let mut state = State::default();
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

fn two_computers(state: State) -> Harness {
    let left = worker("left", "Studio");
    let right = remote("right", "Buildbox", "user@buildbox");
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
    state
        .groups
        .apply(GroupChange::SetLayout(GroupLayout::Computers))
        .unwrap();
    state.pins.push(Pin {
        worker: "left".into(),
        session: "alpha".into(),
    });
    let mut harness = two_computers(state);
    harness.press(&[" ", "down", " "]);
    assert!(
        harness.picker.marked.is_empty(),
        "pin and normal row toggle the same session"
    );
    harness.press(&[" ", "down", " ", "m", "down", "enter"]);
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
    harness.press(&["b"]);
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
    harness.press(&["down", "down", "m", "down", "enter"]);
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
    let mut harness = Harness::new(vec![], vec![]);
    assert!(harness.rendered(80, 20).contains("m groups"));
    harness.press(&["m", "n", "Research", "enter"]);
    let id = harness.picker.state.groups.groups[0].id;
    assert_eq!(harness.picker.state.groups.layout, GroupLayout::Groups);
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
    assert!(!harness.rendered(120, 30).contains("alpha"));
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
    assert!(!restarted.rendered(120, 30).contains("alpha"));
    restarted.press(&["b"]);
    let saved = restarted.effects.borrow().states.last().unwrap().clone();
    assert_eq!(
        two_computers(saved).picker.state.groups.layout,
        GroupLayout::Computers
    );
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
    assert!(harness.rendered(120, 30).contains("unavailable"));
    harness.press(&["enter", "x", "f"]);
    assert!(harness.picker.ending.is_none());
    assert!(harness.picker.state.pins.is_empty());
    assert!(harness.launched().is_empty());
    assert_eq!(
        harness.picker.state.groups.group_for("right", "alpha"),
        Some(id)
    );
    let left = harness.picker.entries[0].worker.clone();
    harness.picker.update(Message::Discovered {
        generation: harness.picker.generation,
        result: Ok((vec![left], String::new())),
    });
    assert!(harness.rendered(120, 30).contains("unavailable"));
    assert!(harness.picker.activate().is_none());
    harness.picker.update(Message::Discovered {
        generation: harness.picker.generation,
        result: Ok((vec![right.clone()], String::new())),
    });
    assert!(harness.picker.activate().is_none());
    harness
        .picker
        .update(Message::Checked(ready(&right, vec![])));
    assert!(harness.picker.selected_session().is_none());
    assert_eq!(
        harness.picker.state.groups.group_for("right", "alpha"),
        Some(id)
    );
    harness.press(&["/", "Buildbox", "enter"]);
    assert!(!harness.rendered(120, 30).contains("alpha"));
    harness.press(&["esc"]);
    harness.picker.update(Message::Checked(ready(
        &right,
        vec![session("$9", "alpha")],
    )));
    assert_eq!(harness.picker.selected_session().unwrap().1.id, "$9");
    harness.press(&["enter"]);
    assert_eq!(harness.launched()[0].worker.key, "right");
    assert_eq!(harness.launched()[0].session.as_ref().unwrap().id, "$9");
}

#[test]
fn groups_creation_requires_explicit_computer_and_assigns_only_after_success() {
    let (state, id) = grouped_state(&[]);
    let mut harness = two_computers(state);
    harness.press(&["n"]);
    assert!(harness.rendered(100, 24).contains("choose group"));
    assert!(harness.picker.creation.is_none());
    harness.press(&["enter"]);
    assert!(harness.rendered(100, 24).contains("choose computer"));
    assert!(harness.picker.creation.is_none());
    assert!(harness.picker.creation_pending.is_none());
    harness.press(&["down", "enter"]);
    assert_eq!(
        harness.picker.creation.as_ref().unwrap().worker.key,
        "right"
    );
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

#[test]
fn groups_creation_can_explicitly_ungroup_a_recreated_session() {
    let (state, _) = grouped_state(&[key("right", "new-work")]);
    let mut harness = two_computers(state);
    harness.press(&["n", "up", "enter", "down", "enter", "new-work", "up"]);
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
        harness.press(&["n", "enter", "enter", "new-work", "up"]);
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
            Err((Status::ProbeFailed, "creation failed".into()))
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
    let mut empty = Harness::new(vec![], vec![]);
    empty.press(&["m", "n", "Ungrouped", "enter"]);
    assert!(empty.picker.state.groups.groups.is_empty());
    assert!(empty.rendered(100, 24).contains("Could not save groups"));
    empty.press(&["esc"]);
    let mut broken = Harness::with_loaded_state(vec![], vec![], Err("catalog malformed".into()));
    broken.press(&["b", "m", "n", "Project", "enter"]);
    assert!(broken.picker.state.groups.groups.is_empty());
    assert!(broken.effects.borrow().states.is_empty());
    assert!(broken.rendered(100, 24).contains("catalog malformed"));
}

#[test]
fn groups_headers_and_dialogs_remain_usable_in_narrow_terminals() {
    let mut harness = Harness::new(vec![], vec![]);
    harness.press(&["b", "m", "n", "Project", "enter"]);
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
fn groups_layout_and_management_leave_the_connected_client_running() {
    let mut harness = terminal_harness(&["/bin/cat"]);
    let started = harness.picker.active.as_ref().unwrap().started;
    harness
        .picker
        .key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    harness.press(&["b", "m", "n", "Connected", "enter"]);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(!harness.picker.terminal_focused);
    harness.press(&["m", "r"]);
    harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    harness.press(&["Renamed", "enter", "m", "d", "y", "b"]);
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
    harness.press(&["enter"]);
    assert!(harness.launched().is_empty());
    assert_eq!(
        harness.picker.state.groups.group_for("left", "alpha"),
        Some(id)
    );
    harness
        .picker
        .update(Message::Checked(ready(&left, vec![session("$8", "alpha")])));
    harness.press(&["enter"]);
    assert_eq!(harness.launched()[0].worker.key, "left");
    assert_eq!(harness.launched()[0].session.as_ref().unwrap().id, "$8");
}

#[test]
fn groups_bulk_marks_survive_clearing_filters_before_assignment() {
    let (mut state, id) = grouped_state(&[]);
    state.groups.layout = GroupLayout::Computers;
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
fn groups_creation_preserves_selected_computer_and_directory_until_computer_changes() {
    for change_computer in [false, true] {
        let (mut state, _) = grouped_state(&[]);
        state.groups.layout = GroupLayout::Computers;
        let mut harness = two_computers(state);
        let right = harness.picker.entries[1].worker.clone();
        let mut existing = session("$1", "alpha");
        existing.path = "/srv/project".into();
        harness
            .picker
            .update(Message::Checked(ready(&right, vec![existing])));
        harness.press(&["G", "n", "enter"]);
        assert!(harness.picker.creation.is_none());
        if change_computer {
            harness.press(&["up"]);
        }
        harness.press(&["enter", "new-work", "up"]);
        let Some(Command::Create {
            worker, request, ..
        }) = harness
            .picker
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("expected explicit creation");
        };
        assert_eq!(worker.key, if change_computer { "left" } else { "right" });
        assert_eq!(
            request.directory,
            if change_computer { "~" } else { "/srv/project" }
        );
    }
}

#[test]
fn groups_do_not_add_ungrouped_filter_matches_to_computers_or_attention() {
    for attention in [false, true] {
        let computer = worker("box", "Computer");
        let waiting = with_agent(session("$1", "task"), AgentState::Waiting, None);
        let mut harness = Harness::new(
            vec![computer.clone()],
            vec![ready(&computer, vec![waiting])],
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
