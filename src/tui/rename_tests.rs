use super::*;

fn ctrl(harness: &mut Harness, ch: char) -> Option<Command> {
    harness.picker.update(Message::Key(KeyEvent::new(
        KeyCode::Char(ch),
        KeyModifiers::CONTROL,
    )))
}

fn shift_r(harness: &mut Harness) {
    let next = harness.picker.update(Message::Key(KeyEvent::new(
        KeyCode::Char('R'),
        KeyModifiers::SHIFT,
    )));
    assert!(next.is_none());
}

fn submit(harness: &mut Harness) -> Option<Command> {
    harness.picker.update(Message::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )))
}

/// Opens rename on the selected row, replaces the name and sends it once.
fn request(harness: &mut Harness, name: &str) -> (Worker, Session, String) {
    shift_r(harness);
    assert!(ctrl(harness, 'u').is_none());
    harness.press(&[name]);
    let Some(Command::Rename {
        worker,
        session,
        name,
        cancel,
    }) = submit(harness)
    else {
        panic!("expected one rename request");
    };
    assert!(!cancel.is_cancelled());
    (worker, session, name)
}

fn renamed(session: &Session, name: &str) -> Session {
    Session {
        name: name.into(),
        ..session.clone()
    }
}

fn select(harness: &mut Harness, kind: impl Fn(RowKind) -> bool) {
    let index = harness
        .picker
        .rows
        .iter()
        .position(|row| kind(row.kind))
        .expect("row is visible");
    harness.picker.cursor = Some(index);
    harness.picker.remember();
}

fn pinned_grouped_state(enabled: bool) -> State {
    let mut state = State::default();
    state.groups.apply(GroupChange::SetEnabled(true)).unwrap();
    state
        .groups
        .apply(GroupChange::Create {
            name: "Project",
            sessions: &[SessionKey {
                worker: "box".into(),
                session: "work".into(),
            }],
        })
        .unwrap();
    state
        .groups
        .apply(GroupChange::Create {
            name: "Stale",
            sessions: &[SessionKey {
                worker: "box".into(),
                session: "new".into(),
            }],
        })
        .unwrap();
    state
        .groups
        .apply(GroupChange::SetEnabled(enabled))
        .unwrap();
    for session in ["new", "work"] {
        state.pins.push(Pin {
            worker: "box".into(),
            session: session.into(),
        });
    }
    state
}

#[test]
fn rename_is_offered_only_on_live_session_rows() {
    let local = worker("box", "box");
    let offline = remote("far", "far", "alice@far");
    let mut state = pinned_grouped_state(true);
    state.computers = computers::used_state(std::slice::from_ref(&offline)).computers;
    state.pins.push(Pin {
        worker: "far".into(),
        session: "remembered".into(),
    });
    let mut harness = Harness::with_state(
        vec![local.clone(), offline.clone()],
        vec![
            ready(&local, vec![session("$0", "work"), session("$1", "ended")]),
            failed(&offline, Status::AuthRequired, "Permission denied"),
        ],
        state,
    );
    // An observed session that has ended becomes cached history.
    harness
        .picker
        .update(Message::Checked(ready(&local, vec![session("$0", "work")])));
    select(&mut harness, |kind| {
        matches!(kind, RowKind::OrganizedSessions(_))
    });
    harness.press(&["enter"]);
    select(&mut harness, |kind| {
        matches!(kind, RowKind::SessionHistory(_))
    });
    harness.press(&["enter"]);
    let mut seen = HashSet::new();
    for index in 0..harness.picker.rows.len() {
        let row = harness.picker.rows[index];
        if !Picker::selectable(row) {
            continue;
        }
        harness.picker.cursor = Some(index);
        harness.picker.remember();
        let offered = matches!(
            row.kind,
            RowKind::Session | RowKind::Pinned | RowKind::GroupSession(_)
        );
        shift_r(&mut harness);
        assert_eq!(harness.picker.renaming.is_some(), offered, "row {index}");
        seen.insert(std::mem::discriminant(&row.kind));
        if offered {
            let dialog = harness.picker.renaming.as_ref().unwrap();
            assert_eq!(dialog.text, "work");
            assert_eq!(dialog.session.id, "$0");
            harness.press(&["esc"]);
        } else {
            assert!(!harness.picker.notice.is_empty());
        }
    }
    for kind in [
        RowKind::Session,
        RowKind::Pinned,
        RowKind::GroupSession(GroupId(1)),
        RowKind::GroupHeader(GroupId(1)),
        RowKind::Computer,
        RowKind::CreateSession,
        RowKind::CreateGroupSession(GroupId(1)),
        RowKind::CreateGroup,
        RowKind::SessionHistory(0),
        RowKind::OrganizedSessions(1),
        RowKind::Cached(0, WorkSection::Computer),
        RowKind::Reconnect {
            count: 0,
            section: WorkSection::Pinned,
        },
    ] {
        assert!(seen.contains(&std::mem::discriminant(&kind)));
    }

    // Attention rows are live sessions too.
    harness.press(&["v"]);
    harness.picker.update(Message::AgentStatuses {
        generation: harness.picker.generation,
        results: vec![(
            local.clone(),
            Ok(vec![AgentStatusRow {
                server_pid: 1,
                server_start: 1,
                session_id: "$0".into(),
                output: 1,
                agent: Some(crate::tmux::AgentStatus {
                    state: AgentState::Waiting,
                    since: None,
                }),
            }]),
        )],
    });
    select(&mut harness, |kind| kind == RowKind::AttentionSession);
    shift_r(&mut harness);
    assert_eq!(harness.picker.renaming.as_ref().unwrap().session.id, "$0");
    harness.press(&["esc", "v"]);

    // Filters, help and terminals keep R as input.
    harness.press(&["/", "R"]);
    assert_eq!(harness.picker.filter, "R");
    assert!(harness.picker.renaming.is_none());
    harness.press(&["esc"]);
    harness.picker.update(Message::Key(KeyEvent::new(
        KeyCode::F(1),
        KeyModifiers::NONE,
    )));
    shift_r(&mut harness);
    assert!(harness.picker.help.is_some() && harness.picker.renaming.is_none());
    assert!(harness.launched().is_empty());
}

#[test]
fn rename_cancel_validation_paste_and_busy_never_send_twice() {
    let computer = remote("box", "Build box", "alice@box");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(
            &computer,
            vec![session("$0", "work"), session("$1", "other")],
        )],
    );
    shift_r(&mut harness);
    let view = harness.rendered(120, 30);
    assert!(view.contains("Rename work on Build box: work"), "{view}");
    assert!(view.contains("enter rename"), "{view}");
    harness.press(&["esc"]);
    assert!(harness.picker.renaming.is_none());
    shift_r(&mut harness);
    assert!(ctrl(&mut harness, 'c').is_none());
    assert!(harness.picker.renaming.is_none() && !harness.picker.quit);

    shift_r(&mut harness);
    for (text, error) in [
        ("", "Enter a session name"),
        ("work", "current name"),
        ("bad.name", "'.'"),
        ("bad:name", "':'"),
    ] {
        ctrl(&mut harness, 'u');
        harness.press(&[text]);
        assert!(submit(&mut harness).is_none(), "{text:?}");
        let dialog = harness.picker.renaming.as_ref().unwrap();
        assert!(dialog.error.contains(error), "{text:?}: {}", dialog.error);
        assert!(harness.rendered(120, 30).contains(error));
        assert!(harness.picker.renaming_pending.is_none());
    }
    ctrl(&mut harness, 'u');
    harness
        .picker
        .update(Message::Paste("new\nna\u{1b}me ?".into()));
    assert_eq!(harness.picker.renaming.as_ref().unwrap().text, "newname ?");
    assert!(harness.picker.renaming.as_ref().unwrap().error.is_empty());
    let Some(Command::Rename {
        worker,
        session,
        name,
        cancel,
    }) = submit(&mut harness)
    else {
        panic!("expected a rename request");
    };
    assert_eq!(
        (worker, session.id.as_str(), name.as_str()),
        (computer.clone(), "$0", "newname ?")
    );
    assert!(harness.rendered(120, 30).contains("Renaming…"));
    // Busy: repeated Enter, typing and paste cannot send or change the request.
    assert!(submit(&mut harness).is_none());
    harness.press(&["abc"]);
    harness.picker.update(Message::Paste("more".into()));
    assert_eq!(harness.picker.renaming.as_ref().unwrap().text, "newname ?");
    harness.press(&["esc"]);
    assert!(cancel.is_cancelled());
    assert!(harness.picker.renaming.is_none());
    for key in ["R", "x", "n"] {
        harness.press(&[key]);
        assert!(harness.picker.renaming.is_none() && harness.picker.ending.is_none());
        assert!(harness.picker.creation.is_none());
    }
    // A refusal that arrives after cancelling is still reported.
    let command = harness.picker.update(Message::Renamed {
        worker: computer.clone(),
        session: session.clone(),
        result: Err(RenameError::Rejected(
            "A session with that name already exists on this computer".into(),
        )),
    });
    assert!(command.is_none());
    assert!(harness.picker.renaming_pending.is_none());
    assert!(harness.picker.notice.contains("already exists"));
    assert_eq!(harness.picker.entries[0].sessions()[0].name, "work");

    // A refusal while the field is open keeps it open for editing.
    let (worker, session, _) = request(&mut harness, "other");
    harness.picker.update(Message::Renamed {
        worker,
        session,
        result: Err(RenameError::Rejected(
            "A session with that name already exists on this computer".into(),
        )),
    });
    let dialog = harness.picker.renaming.as_ref().unwrap();
    assert!(dialog.error.contains("already exists"));
    assert_eq!(dialog.text, "other");
    assert!(harness.effects.borrow().states.is_empty());
    assert!(harness.launched().is_empty());
}

#[test]
fn rename_refuses_a_changed_endpoint_lifetime_or_unfinished_scan() {
    let computer = remote("box", "box", "alice@box");
    let original = session("$0", "work");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![original.clone()])],
    );
    shift_r(&mut harness);
    ctrl(&mut harness, 'u');
    harness.press(&["new"]);
    harness.picker.entries[0].worker.destination = Some("bob@box".into());
    assert!(submit(&mut harness).is_none());
    assert!(
        harness
            .picker
            .renaming
            .as_ref()
            .unwrap()
            .error
            .contains("changed")
    );
    harness.picker.entries[0].worker = computer.clone();
    // A same-name replacement is not the captured lifetime.
    let replacement = Session {
        created: 2,
        ..original.clone()
    };
    harness.picker.update(Message::Checked(ready(
        &computer,
        vec![replacement.clone()],
    )));
    assert!(submit(&mut harness).is_none());
    assert!(
        harness
            .picker
            .renaming
            .as_ref()
            .unwrap()
            .error
            .contains("changed")
    );
    harness.picker.update(Message::Checked(ready(
        &computer,
        vec![renamed(&original, "elsewhere")],
    )));
    assert!(submit(&mut harness).is_none());
    harness
        .picker
        .update(Message::Checked(ready(&computer, vec![original])));
    let _scan = harness.picker.rescan(false);
    assert!(submit(&mut harness).is_none());
    assert!(
        harness
            .picker
            .renaming
            .as_ref()
            .unwrap()
            .error
            .contains("rescan")
    );
    assert!(harness.picker.renaming_pending.is_none());
}

#[test]
fn successful_rename_moves_pin_and_group_and_selection_follows() {
    for enabled in [true, false] {
        let computer = worker("box", "box");
        let original = session("$0", "work");
        let other = session("$1", "other");
        let state = pinned_grouped_state(enabled);
        let project = state.groups.groups[0].id;
        let stale = state.groups.groups[1].id;
        let mut harness = Harness::with_state(
            vec![computer.clone()],
            vec![ready(&computer, vec![original.clone(), other.clone()])],
            state,
        );
        select(&mut harness, |kind| kind == RowKind::Pinned);
        let (worker, session, name) = request(&mut harness, "new");
        assert_eq!((session.clone(), name.as_str()), (original.clone(), "new"));
        let result = renamed(&original, "new");
        let command = harness.picker.update(Message::Renamed {
            worker,
            session,
            result: Ok((result.clone(), vec![result.clone(), other.clone()])),
        });
        assert!(command.is_none(), "{enabled}");
        let state = &harness.picker.state;
        let pins: Vec<_> = state.pins.iter().map(|pin| pin.session.as_str()).collect();
        assert_eq!(pins, ["new"], "{enabled}");
        assert_eq!(state.groups.group_for("box", "new"), Some(project));
        assert_eq!(state.groups.group_for("box", "work"), None);
        assert!(state.groups.group(stale).is_some());
        assert_eq!(state.groups.enabled, enabled);
        assert_eq!(harness.effects.borrow().states.len(), 2);
        let (selected_worker, selected) = harness.picker.selected_session().unwrap();
        assert_eq!(selected_worker.key, "box");
        assert_eq!(selected, result);
        assert_eq!(
            harness.picker.selection,
            Selection::Pinned(SessionKey {
                worker: "box".into(),
                session: "new".into(),
            })
        );
        assert_eq!(harness.picker.notice, "Renamed work to new on box.");
        assert!(
            harness
                .picker
                .continuity
                .catalog
                .work
                .iter()
                .any(|work| work.runtime.id == "$0" && work.name == "new")
        );
        let view = harness.rendered(120, 30);
        // Only the confirmation notice still names the old session.
        assert_eq!(view.matches("work").count(), 1, "{view}");
        assert!(!view.contains("Session history"), "{view}");
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn rename_keeps_other_sessions_eligible_for_reconnect_after_the_host_goes_offline() {
    let computer = remote("box", "box", "alice@box");
    let original = session("$0", "work");
    let other = session("$1", "other");
    let mut state = computers::used_state(std::slice::from_ref(&computer));
    state.groups.apply(GroupChange::SetEnabled(true)).unwrap();
    let sessions = ["work", "other"].map(|name| SessionKey {
        worker: computer.key.clone(),
        session: name.into(),
    });
    state
        .groups
        .apply(GroupChange::Create {
            name: "Project",
            sessions: &sessions,
        })
        .unwrap();
    let project = state.groups.groups[0].id;
    for key in sessions {
        state.pins.push(Pin {
            worker: key.worker,
            session: key.session,
        });
    }
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![original.clone(), other.clone()])],
        state,
    );
    harness.picker.show_session(&computer.key, &original.id);
    let (worker, session, _) = request(&mut harness, "new");
    assert_eq!(session, original);
    let result = renamed(&original, "new");
    harness.picker.update(Message::Renamed {
        worker,
        session,
        result: Ok((result.clone(), vec![result, other.clone()])),
    });
    let observed = harness
        .picker
        .continuity
        .catalog
        .work
        .iter()
        .find(|work| work.runtime.id == other.id)
        .unwrap();
    assert!(!observed.missing);
    harness.picker.update(Message::Checked(failed(
        &computer,
        Status::Unreachable,
        "connection refused",
    )));
    assert!(harness.picker.entries[0].sessions().is_empty());
    for section in [WorkSection::Pinned, WorkSection::Group(project)] {
        assert!(
            harness
                .picker
                .rows
                .iter()
                .any(|row| { row.kind == RowKind::Reconnect { count: 2, section } })
        );
    }
    assert!(harness.launched().is_empty());
}

#[test]
fn rename_from_computer_rows_follows_and_older_scans_cannot_restore_the_old_name() {
    let computer = worker("box", "box");
    let original = session("$0", "work");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![original.clone()])],
    );
    // Another Delux process pinned and grouped the session after this one loaded.
    let mut disk = pinned_grouped_state(true);
    harness.picker.services.update_state = Box::new(move |change| {
        disk.apply(change)?;
        Ok(disk.clone())
    });
    assert!(!harness.picker.state.is_pinned("box", "work"));
    select(&mut harness, |kind| kind == RowKind::Session);
    let (worker, session, _) = request(&mut harness, "new");
    let Command::Discover { generation, .. } = harness.picker.rescan(false) else {
        panic!("expected discovery");
    };
    harness.picker.update(Message::Discovered {
        generation,
        result: Ok(discovery(vec![computer.clone()], String::new())),
    });
    let result = renamed(&original, "new");
    harness.picker.update(Message::Renamed {
        worker,
        session,
        result: Ok((result.clone(), vec![result.clone()])),
    });
    harness.picker.update(Message::Inventory {
        generation,
        inventory: Some(ready(&computer, vec![original])),
    });
    assert_eq!(
        harness.picker.entries[0].sessions(),
        std::slice::from_ref(&result)
    );
    assert_eq!(harness.picker.selected_session().unwrap().1, result);
    assert!(harness.picker.state.is_pinned("box", "new"));
    assert!(!harness.picker.state.is_pinned("box", "work"));
    assert!(
        harness
            .picker
            .state
            .groups
            .group_for("box", "new")
            .is_some()
    );
    assert!(
        harness
            .picker
            .state
            .groups
            .group_for("box", "work")
            .is_none()
    );
}

#[test]
fn rename_metadata_save_failure_keeps_the_rename_and_names_what_was_not_moved() {
    let computer = worker("box", "box");
    let original = session("$0", "work");
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![original.clone()])],
        pinned_grouped_state(true),
    );
    harness.picker.services.update_state = Box::new(|_| Err("disk full".into()));
    harness.picker.show_session(&computer.key, &original.id);
    let (worker, session, _) = request(&mut harness, "new");
    let result = renamed(&original, "new");
    harness.picker.update(Message::Renamed {
        worker,
        session,
        result: Ok((result.clone(), vec![result.clone()])),
    });
    assert_eq!(
        harness.picker.entries[0].sessions(),
        std::slice::from_ref(&result)
    );
    assert_eq!(
        harness.picker.notice,
        "Renamed work to new on box. Not moved: its pin (disk full); its group membership (disk full). The session keeps its new name."
    );
    assert!(harness.picker.state.is_pinned("box", "work"));
    assert_eq!(harness.picker.selected_session().unwrap().1, result);
}

#[test]
fn uncertain_or_changed_rename_rescans_without_retrying_or_moving_metadata() {
    for error in [
        RenameError::Uncertain("Connection reset. The session may have been renamed".into()),
        RenameError::Changed,
    ] {
        let computer = worker("box", "box");
        let original = session("$0", "work");
        let mut harness = Harness::with_state(
            vec![computer.clone()],
            vec![ready(&computer, vec![original.clone()])],
            pinned_grouped_state(true),
        );
        harness.picker.show_session(&computer.key, &original.id);
        let (worker, session, _) = request(&mut harness, "new");
        let generation = harness.picker.generation;
        let command = harness.picker.update(Message::Renamed {
            worker,
            session,
            result: Err(error.clone()),
        });
        assert!(
            matches!(command, Some(Command::Discover { .. })),
            "{error:?}"
        );
        assert!(harness.picker.generation > generation);
        assert!(harness.picker.renaming.is_none());
        assert!(harness.picker.renaming_pending.is_none());
        assert!(
            harness.picker.notice.contains("no retry was sent")
                || harness.picker.notice.contains("No retry was sent")
        );
        assert_eq!(harness.picker.entries[0].sessions(), [original]);
        assert!(harness.picker.state.is_pinned("box", "work"));
        assert!(harness.effects.borrow().states.is_empty());
    }
}

#[test]
fn stale_rename_does_not_move_pins_or_groups() {
    let computer = worker("box", "box");
    let original = session("$0", "work");
    let state = pinned_grouped_state(true);
    let project = state.groups.groups[0].id;
    let stale = state.groups.groups[1].id;
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![original.clone()])],
        state,
    );
    harness.picker.show_session(&computer.key, &original.id);
    let (worker, session, _) = request(&mut harness, "new");
    let middle = renamed(&original, "middle");
    harness
        .picker
        .update(Message::Checked(ready(&computer, vec![middle.clone()])));
    let command = harness.picker.update(Message::Renamed {
        worker,
        session,
        result: Err(RenameError::Changed),
    });
    assert!(matches!(command, Some(Command::Discover { .. })));
    assert_eq!(harness.picker.entries[0].sessions(), [middle]);
    let state = &harness.picker.state;
    assert!(state.is_pinned("box", "work"));
    assert!(state.is_pinned("box", "new"));
    assert!(!state.is_pinned("box", "middle"));
    assert_eq!(state.groups.group_for("box", "work"), Some(project));
    assert_eq!(state.groups.group_for("box", "new"), Some(stale));
    assert_eq!(state.groups.group_for("box", "middle"), None);
    assert!(harness.effects.borrow().states.is_empty());
    assert!(harness.launched().is_empty());
}

#[test]
fn rename_keeps_the_attached_terminal_and_companion_shell() {
    let _env = crate::test_support::env_read();
    let mut harness = terminal_harness(&["/bin/cat"]);
    harness.picker.shell = Some(shell_fixture(&harness, "exec /bin/cat"));
    let started = harness.picker.active.as_ref().unwrap().started;
    harness
        .picker
        .key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    select(&mut harness, |kind| kind == RowKind::Session);
    assert_eq!(harness.picker.selected_session().unwrap().1.id, "$0");
    let (worker, session, _) = request(&mut harness, "renamed");
    let result = renamed(&session, "renamed");
    harness.picker.update(Message::Renamed {
        worker,
        session: session.clone(),
        result: Ok((
            result.clone(),
            vec![result.clone(), self::session("$1", "other")],
        )),
    });
    let active = harness.picker.active.as_ref().unwrap();
    assert_eq!(active.started, started);
    assert_eq!(active.session.as_ref().unwrap(), &result);
    assert!(harness.picker.has_session_shell());
    assert_eq!(harness.picker.shell.as_ref().unwrap().session, result);
    assert!(harness.picker.shows_terminal());
    harness.press(&["tab"]);
    assert!(harness.picker.terminal_focused);
    assert!(harness.launched().is_empty());
}
