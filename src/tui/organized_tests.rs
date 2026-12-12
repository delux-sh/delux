use super::*;

fn mixed_fixture() -> (Harness, Worker, GroupId) {
    let computer = worker("studio", "Studio");
    let mut state = computers::used_state(std::slice::from_ref(&computer));
    state.groups.apply(GroupChange::SetEnabled(true)).unwrap();
    state
        .groups
        .apply(GroupChange::Create {
            name: "Project",
            sessions: &[
                SessionKey {
                    worker: computer.key.clone(),
                    session: "group-only".into(),
                },
                SessionKey {
                    worker: computer.key.clone(),
                    session: "both".into(),
                },
            ],
        })
        .unwrap();
    let group = state.groups.groups[0].id;
    state.pins = ["pin-only", "both"]
        .into_iter()
        .map(|name| Pin {
            worker: computer.key.clone(),
            session: name.into(),
        })
        .collect();
    let harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(
            &computer,
            vec![
                session("$1", "group-only"),
                session("$2", "pin-only"),
                session("$3", "both"),
                session("$4", "ordinary"),
            ],
        )],
        state,
    );
    (harness, computer, group)
}

fn computer_sessions<'a>(harness: &'a Harness, worker: &str) -> Vec<&'a str> {
    harness
        .picker
        .rows
        .iter()
        .filter(|row| {
            row.kind == RowKind::Session && harness.picker.entries[row.entry].worker.key == worker
        })
        .map(|row| harness.picker.session(*row).unwrap().name.as_str())
        .collect()
}

fn disclosure_index(harness: &Harness, worker: &str, count: usize) -> usize {
    harness
        .picker
        .rows
        .iter()
        .position(|row| {
            row.kind == RowKind::OrganizedSessions(count)
                && harness.picker.entries[row.entry].worker.key == worker
        })
        .expect("computer has its counted disclosure")
}

fn select_row(harness: &mut Harness, index: usize) {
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
fn organized_defaults_collapsed_and_counts_the_group_pin_union_once() {
    let (mut harness, computer, group) = mixed_fixture();
    assert_eq!(computer_sessions(&harness, &computer.key), ["ordinary"]);
    let index = disclosure_index(&harness, &computer.key, 3);
    assert!(harness.picker.rows[index - 1].kind == RowKind::CreateSession);
    let view = harness.rendered(140, 40);
    assert!(view.contains("Grouped / pinned (3)"), "{view}");
    assert!(
        view.contains("New session") && view.contains("ordinary"),
        "{view}"
    );
    assert!(
        harness
            .picker
            .rows
            .iter()
            .any(|row| row.kind == RowKind::Pinned)
    );
    assert!(
        harness
            .picker
            .rows
            .iter()
            .any(|row| row.kind == RowKind::GroupSession(group))
    );

    let index = harness
        .picker
        .rows
        .iter()
        .position(|row| row.kind == RowKind::GroupHeader(group))
        .unwrap();
    select_row(&mut harness, index);
    harness.press(&["enter"]);
    assert!(harness.picker.state.groups.collapsed.contains(&group));
    assert_eq!(computer_sessions(&harness, &computer.key), ["ordinary"]);

    let index = disclosure_index(&harness, &computer.key, 3);
    select_row(&mut harness, index);
    harness.press(&["enter"]);
    assert_eq!(
        computer_sessions(&harness, &computer.key),
        ["ordinary", "group-only", "pin-only", "both"]
    );
    assert!(harness.picker.state.groups.collapsed.contains(&group));
    let buffer = harness.buffer(140, 40);
    assert!(
        harness
            .selected_rows(&buffer)
            .iter()
            .any(|row| row.contains("Grouped / pinned (3)"))
    );
    harness.press(&["down", "enter"]);
    let launched = harness.launched();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].worker, computer);
    assert_eq!(launched[0].session.as_ref().unwrap().name, "group-only");
}

#[test]
fn organized_children_are_indented_but_filtered_results_stay_flat() {
    for width in [140, 70] {
        let (mut harness, computer, _) = mixed_fixture();
        let index = disclosure_index(&harness, &computer.key, 3);
        select_row(&mut harness, index);
        harness.press(&["enter"]);
        for filtered in [false, true] {
            if filtered {
                harness.press(&["/", "Studio"]);
            }
            let buffer = harness.buffer(width, 60);
            let column = |index: usize, name: &str| {
                let area = harness.picker.list_area;
                let y = area.y + (index - harness.picker.list_state.offset()) as u16;
                let text: String = (area.left()..area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                text[..text.find(name).expect("session label is visible")]
                    .chars()
                    .count()
            };
            let ordinary = harness
                .picker
                .rows
                .iter()
                .position(|row| {
                    row.kind == RowKind::Session
                        && harness.picker.session(*row).unwrap().name == "ordinary"
                })
                .unwrap();
            let ordinary_column = column(ordinary, "ordinary");
            for name in ["group-only", "pin-only", "both"] {
                let child = harness
                    .picker
                    .rows
                    .iter()
                    .position(|row| {
                        row.kind == RowKind::Session
                            && harness.picker.session(*row).unwrap().name == name
                    })
                    .unwrap();
                let child_column = column(child, name);
                assert_eq!(child_column, ordinary_column + if filtered { 0 } else { 2 });
                if !filtered {
                    assert!(child_column > column(index, "Grouped / pinned"));
                }
            }
            if filtered {
                assert!(
                    !harness
                        .picker
                        .rows
                        .iter()
                        .any(|row| matches!(row.kind, RowKind::OrganizedSessions(_)))
                );
            }
        }
    }
}

#[test]
fn organized_expansion_is_independent_for_same_named_sessions_on_two_computers() {
    let left = worker("left", "Studio");
    let right = remote("right", "Buildbox", "user@buildbox");
    let workers = vec![left.clone(), right.clone()];
    let mut state = computers::used_state(&workers);
    state.pins = workers
        .iter()
        .map(|computer| Pin {
            worker: computer.key.clone(),
            session: "alpha".into(),
        })
        .collect();
    let mut harness = Harness::with_state(
        workers,
        vec![
            ready(&left, vec![session("$1", "alpha")]),
            ready(&right, vec![session("$1", "alpha")]),
        ],
        state,
    );
    assert!(computer_sessions(&harness, "left").is_empty());
    assert!(computer_sessions(&harness, "right").is_empty());
    let index = disclosure_index(&harness, "left", 1);
    select_row(&mut harness, index);
    harness.press(&["enter"]);
    assert_eq!(computer_sessions(&harness, "left"), ["alpha"]);
    assert!(computer_sessions(&harness, "right").is_empty());
    let index = disclosure_index(&harness, "right", 1);
    select_row(&mut harness, index);
    harness.press(&["enter"]);
    assert_eq!(computer_sessions(&harness, "left"), ["alpha"]);
    assert_eq!(computer_sessions(&harness, "right"), ["alpha"]);
    let index = disclosure_index(&harness, "left", 1);
    select_row(&mut harness, index);
    harness.press(&["enter"]);
    assert!(computer_sessions(&harness, "left").is_empty());
    assert_eq!(computer_sessions(&harness, "right"), ["alpha"]);
    let index = disclosure_index(&harness, "right", 1);
    select_row(&mut harness, index);
    harness.press(&["down", "enter"]);
    assert_eq!(harness.launched()[0].worker, right);
    assert_eq!(harness.launched()[0].session.as_ref().unwrap().id, "$1");
}

#[test]
fn organized_all_or_zero_live_members_keep_new_session_reachable() {
    for (live, pinned) in [(true, true), (true, false), (false, true)] {
        let computer = worker("studio", "Studio");
        let mut state = computers::used_state(std::slice::from_ref(&computer));
        if pinned {
            state.pins.push(Pin {
                worker: computer.key.clone(),
                session: "alpha".into(),
            });
        }
        let sessions = if live {
            vec![session("$1", "alpha")]
        } else {
            vec![]
        };
        let mut harness = Harness::with_state(
            vec![computer.clone()],
            vec![ready(&computer, sessions)],
            state,
        );
        let view = harness.rendered(120, 30);
        assert!(view.contains("New session"), "{view}");
        if live && pinned {
            assert!(view.contains("Grouped / pinned (1)"), "{view}");
            assert!(computer_sessions(&harness, &computer.key).is_empty());
        } else {
            assert!(!view.contains("Grouped / pinned"), "{view}");
            assert!(
                !harness
                    .picker
                    .rows
                    .iter()
                    .any(|row| matches!(row.kind, RowKind::OrganizedSessions(_)))
            );
            if live {
                assert_eq!(computer_sessions(&harness, &computer.key), ["alpha"]);
            }
        }
        let index = harness
            .picker
            .rows
            .iter()
            .position(|row| row.kind == RowKind::CreateSession)
            .unwrap();
        select_row(&mut harness, index);
        harness.press(&["enter"]);
        assert_eq!(harness.picker.creation.as_ref().unwrap().worker, computer);
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn organized_filter_matches_sessions_groups_and_computers_without_changing_expansion() {
    for expanded in [false, true] {
        let (mut harness, computer, group) = mixed_fixture();
        let index = harness
            .picker
            .rows
            .iter()
            .position(|row| row.kind == RowKind::GroupHeader(group))
            .unwrap();
        select_row(&mut harness, index);
        harness.press(&["enter"]);
        let index = disclosure_index(&harness, &computer.key, 3);
        select_row(&mut harness, index);
        if expanded {
            harness.press(&["enter"]);
        }
        let expansion = harness.picker.computer_ui.organized_expanded.clone();
        let writes = harness.effects.borrow().states.len();
        for (query, expected) in [
            ("group-only", vec!["group-only"]),
            ("pin-only", vec!["pin-only"]),
            ("PROJECT", vec!["group-only", "both"]),
            ("Studio", vec!["group-only", "pin-only", "both", "ordinary"]),
        ] {
            harness.press(&["/", query]);
            assert_eq!(computer_sessions(&harness, &computer.key), expected);
            let view = harness.rendered(140, 40);
            assert!(!view.contains("Grouped / pinned"), "{query}: {view}");
            for name in expected {
                assert!(view.contains(name), "{query}: {view}");
            }
            assert_eq!(harness.picker.computer_ui.organized_expanded, expansion);
            assert!(harness.picker.state.groups.collapsed.contains(&group));
            harness.press(&["esc"]);
            assert_eq!(harness.picker.computer_ui.organized_expanded, expansion);
            assert_eq!(
                harness.picker.selection,
                Selection::OrganizedSessions(computer.key.clone())
            );
            disclosure_index(&harness, &computer.key, 3);
            assert_eq!(
                computer_sessions(&harness, &computer.key),
                if expanded {
                    vec!["ordinary", "group-only", "pin-only", "both"]
                } else {
                    vec!["ordinary"]
                }
            );
        }
        assert_eq!(harness.effects.borrow().states.len(), writes);
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn organized_disabling_groups_restores_group_only_sessions_but_keeps_pins_hidden() {
    let (mut harness, computer, _) = mixed_fixture();
    let groups = harness.picker.state.groups.groups.clone();
    let index = disclosure_index(&harness, &computer.key, 3);
    select_row(&mut harness, index);
    harness
        .picker
        .key(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE));
    harness.press(&["down", "down", "down", "down", "enter", "esc"]);
    assert!(!harness.picker.state.groups.enabled);
    assert_eq!(harness.picker.state.groups.groups, groups);
    assert_eq!(
        computer_sessions(&harness, &computer.key),
        ["group-only", "ordinary"]
    );
    let view = harness.rendered(140, 40);
    assert!(view.contains("Grouped / pinned (2)"), "{view}");
    let index = disclosure_index(&harness, &computer.key, 2);
    select_row(&mut harness, index);
    harness.press(&["enter"]);
    assert_eq!(
        computer_sessions(&harness, &computer.key),
        ["group-only", "ordinary", "pin-only", "both"]
    );
    assert!(harness.launched().is_empty());
}

#[test]
fn organized_enter_and_single_click_only_toggle_local_visibility() {
    for (width, height) in [(140, 40), (70, 60)] {
        let (mut harness, computer, _) = mixed_fixture();
        let writes = harness.effects.borrow().states.len();
        let generation = harness.picker.generation;
        let pending = harness.picker.pending.clone();
        let index = disclosure_index(&harness, &computer.key, 3);
        select_row(&mut harness, index);
        for expanded in [true, false] {
            assert!(
                harness
                    .picker
                    .update(Message::Key(KeyEvent::new(
                        KeyCode::Enter,
                        KeyModifiers::NONE
                    )))
                    .is_none()
            );
            assert_eq!(
                computer_sessions(&harness, &computer.key),
                if expanded {
                    vec!["ordinary", "group-only", "pin-only", "both"]
                } else {
                    vec!["ordinary"]
                }
            );
        }
        harness.press(&["g"]);
        harness.buffer(width, height);
        let index = disclosure_index(&harness, &computer.key, 3);
        assert_ne!(harness.picker.cursor, Some(index));
        let click = harness.row_click(index);
        assert!(harness.picker.update(Message::Mouse(click)).is_none());
        assert_eq!(
            computer_sessions(&harness, &computer.key),
            ["ordinary", "group-only", "pin-only", "both"]
        );
        let buffer = harness.buffer(width, height);
        assert!(
            harness
                .selected_rows(&buffer)
                .iter()
                .any(|row| row.contains("Grouped / pinned (3)"))
        );
        let click = harness.row_click(harness.picker.cursor.unwrap());
        assert!(harness.picker.update(Message::Mouse(click)).is_none());
        assert_eq!(computer_sessions(&harness, &computer.key), ["ordinary"]);
        assert_eq!(harness.picker.generation, generation);
        assert_eq!(harness.picker.pending, pending);
        assert!(!harness.picker.scanning);
        assert!(harness.picker.probe_tick(Instant::now()).is_none());
        assert_eq!(harness.effects.borrow().states.len(), writes);
        assert!(harness.effects.borrow().previews.is_empty());
        assert!(harness.launched().is_empty());
        assert!(harness.picker.creation.is_none());
    }
}

#[test]
fn organized_refresh_and_reorder_keep_collapsed_disclosure_identity_and_update_count() {
    let left = worker("left", "Studio");
    let right = worker("right", "Buildbox");
    let workers = vec![left.clone(), right.clone()];
    let mut state = computers::used_state(&workers);
    state.pins = [
        ("left", "one"),
        ("left", "two"),
        ("left", "later"),
        ("right", "one"),
    ]
    .into_iter()
    .map(|(worker, session)| Pin {
        worker: worker.into(),
        session: session.into(),
    })
    .collect();
    let mut harness = Harness::with_state(
        workers,
        vec![
            ready(&left, vec![session("$1", "one"), session("$2", "two")]),
            ready(&right, vec![session("$1", "one")]),
        ],
        state,
    );
    let index = disclosure_index(&harness, "left", 2);
    select_row(&mut harness, index);
    harness.press(&["enter", "enter"]);
    let selection = Selection::OrganizedSessions("left".into());
    assert_eq!(harness.picker.selection, selection);
    harness
        .picker
        .update(Message::Checked(ready(&left, vec![session("$2", "two")])));
    assert_eq!(harness.picker.selection, selection);
    assert!(harness.picker.current_row().unwrap().kind == RowKind::OrganizedSessions(1));
    assert!(computer_sessions(&harness, "left").is_empty());
    let workers = vec![right.clone(), left.clone()];
    let inventories = vec![
        ready(&right, vec![session("$1", "one")]),
        ready(&left, vec![session("$3", "later"), session("$2", "two")]),
    ];
    harness.picker.services.discover =
        Arc::new(move |_| Ok(discovery(workers.clone(), String::new())));
    harness.picker.services.scan = Arc::new(move |_, _| {
        let (sender, receiver) = mpsc::channel();
        for inventory in &inventories {
            sender.send(inventory.clone()).unwrap();
        }
        receiver
    });
    harness.press(&["r"]);
    assert_eq!(harness.picker.selection, selection);
    assert!(harness.picker.current_row().unwrap().kind == RowKind::OrganizedSessions(2));
    assert_eq!(
        harness.picker.entries[harness.picker.current_row().unwrap().entry].worker,
        left
    );
    assert!(computer_sessions(&harness, "left").is_empty());
    assert!(computer_sessions(&harness, "right").is_empty());
    let buffer = harness.buffer(140, 40);
    assert!(
        harness
            .selected_rows(&buffer)
            .iter()
            .any(|row| row.contains("Grouped / pinned (2)"))
    );
    harness.press(&["enter"]);
    let mut names = computer_sessions(&harness, "left");
    names.sort_unstable();
    assert_eq!(names, ["later", "two"]);
    assert!(computer_sessions(&harness, "right").is_empty());
}

#[test]
fn organized_pinning_the_selected_session_keeps_its_computer_copy_selected() {
    let computer = worker("studio", "Studio");
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(
            &computer,
            vec![session("$1", "alpha"), session("$2", "ordinary")],
        )],
        computers::used_state(std::slice::from_ref(&computer)),
    );
    let index = harness
        .picker
        .rows
        .iter()
        .position(|row| {
            row.kind == RowKind::Session && harness.picker.session(*row).unwrap().name == "alpha"
        })
        .unwrap();
    select_row(&mut harness, index);
    let selected = harness.picker.selection.clone();
    harness.press(&["f"]);
    assert!(harness.picker.state.is_pinned(&computer.key, "alpha"));
    assert_eq!(harness.picker.selection, selected);
    assert!(harness.picker.current_row().unwrap().kind == RowKind::Session);
    assert_eq!(
        computer_sessions(&harness, &computer.key),
        ["ordinary", "alpha"]
    );
    let buffer = harness.buffer(140, 30);
    assert!(
        harness
            .selected_rows(&buffer)
            .iter()
            .any(|row| row.contains("alpha"))
    );
    let index = disclosure_index(&harness, &computer.key, 1);
    select_row(&mut harness, index);
    harness.press(&["enter"]);
    assert_eq!(computer_sessions(&harness, &computer.key), ["ordinary"]);
    harness.picker.update(Message::Checked(ready(
        &computer,
        vec![session("$1", "alpha"), session("$2", "ordinary")],
    )));
    assert_eq!(
        harness.picker.selection,
        Selection::OrganizedSessions(computer.key.clone())
    );
    assert_eq!(computer_sessions(&harness, &computer.key), ["ordinary"]);
    assert!(harness.launched().is_empty());
}

#[test]
fn organized_waiting_work_stays_prominent_and_keyboard_openable_in_needs_input() {
    let (mut harness, computer, _) = mixed_fixture();
    let waiting = with_agent(session("$3", "both"), AgentState::Waiting, None);
    harness.picker.update(Message::Checked(ready(
        &computer,
        vec![
            session("$1", "group-only"),
            session("$2", "pin-only"),
            waiting.clone(),
            session("$4", "ordinary"),
        ],
    )));
    assert!(harness.picker.rows[0].kind == RowKind::NeedsInputHeader);
    assert_eq!(computer_sessions(&harness, &computer.key), ["ordinary"]);
    let view = harness.rendered(140, 40);
    let attention = view.find("Needs input").unwrap();
    let pinned = view.find("Pinned").unwrap();
    let computers = view.find("Computers").unwrap();
    assert!(attention < pinned && pinned < computers, "{view}");
    assert!(view[attention..pinned].contains("both"), "{view}");
    assert!(view.contains("Grouped / pinned (3)"), "{view}");
    harness.press(&["1"]);
    assert_eq!(harness.launched()[0].worker, computer);
    assert_eq!(harness.launched()[0].session.as_ref(), Some(&waiting));
    assert_eq!(computer_sessions(&harness, &computer.key), ["ordinary"]);
}

#[test]
fn organized_and_session_history_disclosures_expand_independently() {
    let (mut harness, computer, _) = mixed_fixture();
    harness.picker.update(Message::Checked(ready(
        &computer,
        vec![
            session("$1", "group-only"),
            session("$2", "pin-only"),
            session("$3", "both"),
        ],
    )));
    let organized = disclosure_index(&harness, &computer.key, 3);
    let history = harness
        .picker
        .rows
        .iter()
        .position(|row| matches!(row.kind, RowKind::SessionHistory(_)))
        .unwrap();
    assert!(organized < history);
    harness.select_history(&computer.key);
    harness.press(&["enter"]);
    assert!(harness.rendered(140, 40).contains("ordinary"));
    assert!(computer_sessions(&harness, &computer.key).is_empty());
    let index = disclosure_index(&harness, &computer.key, 3);
    select_row(&mut harness, index);
    harness.press(&["enter"]);
    assert_eq!(
        computer_sessions(&harness, &computer.key),
        ["group-only", "pin-only", "both"]
    );
    assert!(harness.rendered(140, 40).contains("ordinary"));
    harness.select_history(&computer.key);
    harness.press(&["enter"]);
    assert!(!harness.rendered(140, 40).contains("ordinary"));
    assert_eq!(
        computer_sessions(&harness, &computer.key),
        ["group-only", "pin-only", "both"]
    );
    assert!(harness.launched().is_empty());
}

#[test]
fn organized_cached_selection_reveals_only_the_same_returning_lifetime() {
    for replacement in [false, true] {
        let (mut harness, computer, _) = mixed_fixture();
        harness.picker.update(Message::Checked(failed(
            &computer,
            Status::Unreachable,
            "offline",
        )));
        harness.select_history(&computer.key);
        harness.press(&["enter"]);
        let index = harness
            .picker
            .rows
            .iter()
            .position(|row| {
                if let RowKind::Cached(index, WorkSection::Computer) = row.kind {
                    harness.picker.continuity.catalog.work[index].name == "both"
                } else {
                    false
                }
            })
            .unwrap();
        select_row(&mut harness, index);
        let mut returning = session("$3", "both");
        if replacement {
            returning.created += 1;
        }
        harness
            .picker
            .update(Message::Checked(ready(&computer, vec![returning.clone()])));
        if replacement {
            assert!(harness.picker.selected_session().is_none());
            assert!(computer_sessions(&harness, &computer.key).is_empty());
        } else {
            assert_eq!(
                harness.picker.selected_session(),
                Some((computer.clone(), returning))
            );
            assert_eq!(computer_sessions(&harness, &computer.key), ["both"]);
        }
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn organized_returning_sessions_keep_selected_computer_reachable() {
    for name in ["group-only", "pin-only"] {
        let computer = worker("studio", "Studio");
        let mut state = computers::used_state(std::slice::from_ref(&computer));
        if name == "group-only" {
            state.groups.apply(GroupChange::SetEnabled(true)).unwrap();
            state
                .groups
                .apply(GroupChange::Create {
                    name: "Project",
                    sessions: &[SessionKey {
                        worker: computer.key.clone(),
                        session: name.into(),
                    }],
                })
                .unwrap();
        } else {
            state.pins.push(Pin {
                worker: computer.key.clone(),
                session: name.into(),
            });
        }
        let mut harness = Harness::with_state(
            vec![computer.clone()],
            vec![ready(&computer, vec![])],
            state,
        );
        let index = harness
            .picker
            .rows
            .iter()
            .position(|row| {
                row.kind == RowKind::Computer
                    && harness.picker.entries[row.entry].worker.key == computer.key
            })
            .unwrap();
        select_row(&mut harness, index);
        let returning = session("$9", name);
        let inventory = ready(&computer, vec![returning.clone()]);
        harness.picker.services.scan = Arc::new(move |_, _| {
            let (sender, receiver) = mpsc::channel();
            sender.send(inventory.clone()).unwrap();
            receiver
        });
        harness.press(&["r"]);
        assert_eq!(
            harness.picker.selection,
            Selection::OrganizedSessions(computer.key.clone())
        );
        assert!(harness.picker.current_row().unwrap().kind == RowKind::OrganizedSessions(1));
        assert!(computer_sessions(&harness, &computer.key).is_empty());
        assert!(harness.launched().is_empty());
        harness.press(&["enter", "down", "enter"]);
        assert_eq!(harness.launched()[0].worker, computer);
        assert_eq!(harness.launched()[0].session.as_ref(), Some(&returning));
    }
}
