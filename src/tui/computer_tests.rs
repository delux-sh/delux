use super::*;
use crate::state::WorkspaceHost;

pub(super) fn used_state(workers: &[Worker]) -> State {
    let mut state = State::default();
    for worker in workers {
        state
            .apply(StateChange::UseComputer(&WorkspaceHost::from_worker(
                worker,
            )))
            .unwrap();
    }
    state
}

fn select_control(picker: &mut Picker, kind: RowKind) {
    picker.cursor = picker.rows.iter().position(|row| row.kind == kind);
    assert!(picker.cursor.is_some());
    picker.remember();
}

#[test]
fn unfamiliar_computers_start_collapsed_and_filter_without_probing() {
    let other = remote("other", "Unfamiliar", "user@other");
    let mut harness = Harness::with_state(
        vec![other.clone()],
        vec![ready(&other, vec![session("$1", "project")])],
        State::default(),
    );
    assert!(!harness.picker.computer_ui.other_expanded);
    assert_eq!(harness.picker.entries[0].status(), Status::NotChecked);
    select_control(&mut harness.picker, RowKind::OtherHeader);
    assert_eq!(harness.picker.selection, Selection::OtherComputers);
    assert!(
        harness
            .picker
            .row_entry(harness.picker.current_row().unwrap())
            .is_none()
    );
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| row.kind == RowKind::Computer)
    );
    assert!(harness.rendered(100, 25).contains("Other computers"));

    harness.press(&["/", "Unfamiliar"]);
    assert!(harness.picker.current_row().unwrap().kind == RowKind::Computer);
    assert_eq!(harness.picker.entries[0].status(), Status::NotChecked);
    assert!(!harness.picker.computer_ui.other_expanded);
    assert!(harness.picker.pending.is_empty());
    assert!(harness.picker.state.computers.used.is_empty());
    harness.press(&["esc"]);
    assert_eq!(harness.picker.selection, Selection::OtherComputers);
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| row.kind == RowKind::Computer)
    );
}

#[test]
fn expanding_other_checks_unready_computers_but_success_does_not_promote_them() {
    let first = remote("first", "First", "first.example");
    let second = remote("second", "Second", "second.example");
    let mut harness = Harness::with_state(
        vec![first.clone(), second.clone()],
        vec![
            ready(&first, vec![session("$1", "work")]),
            failed(&second, Status::Unreachable, "timeout"),
        ],
        State::default(),
    );
    let Some(Command::Scan { workers, .. }) = harness.picker.activate() else {
        panic!("expansion checks unfamiliar computers");
    };
    assert!(workers.contains(&first) && workers.contains(&second));
    for inventory in [
        ready(&first, vec![session("$1", "work")]),
        failed(&second, Status::Unreachable, "timeout"),
    ] {
        harness.picker.update(Message::Inventory {
            generation: harness.picker.generation,
            inventory: Some(inventory),
        });
    }
    harness.picker.update(Message::Inventory {
        generation: harness.picker.generation,
        inventory: None,
    });
    assert!(harness.picker.state.computers.used.is_empty());
    assert!(
        harness
            .picker
            .rows
            .iter()
            .any(|row| row.kind == RowKind::Session)
    );
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| row.kind == RowKind::ComputersHeader)
    );
    select_control(&mut harness.picker, RowKind::OtherHeader);
    assert!(harness.picker.activate().is_none());
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| row.kind == RowKind::Session)
    );
    let Some(Command::Scan { workers, .. }) = harness.picker.activate() else {
        panic!("reopening retries failed computers");
    };
    assert_eq!(workers, vec![second]);
}

#[test]
fn used_computer_failures_stay_in_computers() {
    for status in [
        Status::AuthRequired,
        Status::HostTrust,
        Status::MissingTools,
        Status::MissingTmux,
        Status::Unreachable,
        Status::ProbeFailed,
    ] {
        let used = remote("used", "Used computer", "used.example");
        let unknown = remote("unknown", "Unknown computer", "unknown.example");
        let mut harness = Harness::with_state(
            vec![used.clone(), unknown],
            vec![failed(&used, status, "unavailable")],
            used_state(std::slice::from_ref(&used)),
        );
        assert_eq!(
            harness
                .picker
                .entries
                .iter()
                .find(|entry| entry.worker.key == "used")
                .unwrap()
                .status(),
            status
        );
        let divider = harness
            .picker
            .rows
            .iter()
            .position(|row| row.kind == RowKind::OtherHeader)
            .unwrap();
        let computer = harness
            .picker
            .rows
            .iter()
            .position(|row| {
                row.kind == RowKind::Computer && harness.picker.entries[row.entry].worker == used
            })
            .unwrap();
        assert!(computer < divider);
        harness.picker.update(Message::Checked(ready(
            &used,
            vec![session("$1", "returned")],
        )));
        harness
            .picker
            .update(Message::Checked(failed(&used, status, "unavailable")));
        assert!(harness.picker.rows[..divider].iter().any(|row| {
            row.kind == RowKind::Computer && harness.picker.entries[row.entry].worker == used
        }));
    }
}

#[test]
fn explicit_open_checks_unfamiliar_without_a_sign_in_prompt() {
    let other = remote("other", "Other", "other.example");
    let mut harness = Harness::with_state(vec![other.clone()], vec![], State::default());
    harness.press(&["/", "Other", "enter"]);
    let Some(Command::Scan { workers, .. }) = harness.picker.activate() else {
        panic!("open checks the selected computer");
    };
    assert_eq!(workers, vec![other]);
    assert!(harness.picker.input.is_none());
    assert!(harness.picker.state.computers.used.is_empty());
}

#[test]
fn hiding_removes_attention_pins_and_groups_without_deleting_metadata() {
    let remote = remote("remote", "Remote", "user@remote");
    let waiting = with_agent(session("$1", "review"), AgentState::Waiting, Some(NOW));
    let mut state = used_state(std::slice::from_ref(&remote));
    state
        .apply(StateChange::TogglePin {
            worker: &remote.key,
            session: &waiting.name,
        })
        .unwrap();
    state.groups.apply(GroupChange::SetEnabled(true)).unwrap();
    state
        .groups
        .apply(GroupChange::Create {
            name: "Project",
            sessions: &[SessionKey {
                worker: remote.key.clone(),
                session: waiting.name.clone(),
            }],
        })
        .unwrap();
    let groups = state.groups.clone();
    let mut workspace = saved_workspace_fixture();
    workspace.host = WorkspaceHost::from_worker(&remote);
    state.workspaces.push(workspace.clone());
    let mut harness = Harness::with_state(
        vec![remote.clone()],
        vec![ready(&remote, vec![waiting])],
        state,
    );
    harness.press(&["h"]);
    assert!(harness.picker.entries.is_empty());
    assert_eq!(
        harness.picker.state.computers.hidden,
        vec![WorkspaceHost::from_worker(&remote)]
    );
    assert!(harness.picker.state.is_pinned(&remote.key, "review"));
    assert_eq!(harness.picker.state.groups, groups);
    assert_eq!(harness.picker.state.workspaces, vec![workspace.clone()]);
    assert!(harness.picker.rows.iter().all(|row| !matches!(
        row.kind,
        RowKind::Pinned
            | RowKind::GroupSession(_)
            | RowKind::AttentionSession
            | RowKind::Cached(_, _)
            | RowKind::Reconnect { .. }
    )));
    assert!(
        harness
            .picker
            .rows
            .iter()
            .any(|row| row.kind == RowKind::ManageHidden)
    );
    assert!(harness.picker.notice.contains("Checks stopped"));
    assert!(harness.picker.notice.contains("not terminated"));
    harness.press(&["v"]);
    assert_eq!(harness.picker.attention_count(AgentState::Waiting), 0);
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::AttentionSession | RowKind::Computer))
    );
    let saved = harness.effects.borrow().states.last().unwrap().clone();
    let restarted = Harness::with_state(
        vec![remote.clone()],
        vec![ready(&remote, vec![session("$1", "review")])],
        saved,
    );
    assert!(restarted.picker.entries.is_empty());
    assert!(restarted.picker.state.is_pinned(&remote.key, "review"));
    assert_eq!(restarted.picker.state.workspaces, vec![workspace]);
}

#[test]
fn hiding_cached_grouped_work_removes_history_and_resume_without_forgetting_it() {
    let computer = remote("archive", "Archive", "archive.example");
    let work = session("$1", "cached-project");
    let mut state = used_state(std::slice::from_ref(&computer));
    state
        .apply(StateChange::TogglePin {
            worker: &computer.key,
            session: &work.name,
        })
        .unwrap();
    state.groups.apply(GroupChange::SetEnabled(true)).unwrap();
    state
        .groups
        .apply(GroupChange::Create {
            name: "Project",
            sessions: &[SessionKey {
                worker: computer.key.clone(),
                session: work.name.clone(),
            }],
        })
        .unwrap();
    let groups = state.groups.clone();
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![work.clone()])],
        state,
    );
    harness.picker.update(Message::Checked(failed(
        &computer,
        Status::Unreachable,
        "offline",
    )));
    harness.select_history(&computer.key);
    harness.press(&["enter"]);
    harness.picker.cursor = harness
        .picker
        .rows
        .iter()
        .position(|row| matches!(row.kind, RowKind::Cached(_, _)));
    assert!(harness.picker.cursor.is_some());
    harness.picker.remember();
    harness.press(&["h"]);
    assert!(harness.picker.entries.is_empty());
    assert!(harness.picker.state.is_pinned(&computer.key, &work.name));
    assert_eq!(harness.picker.state.groups, groups);
    assert!(
        harness
            .picker
            .continuity
            .catalog
            .work
            .iter()
            .any(|cached| { cached.host.matches(&computer) && cached.name == work.name })
    );
    assert!(!harness.picker.rows.iter().any(|row| matches!(
        row.kind,
        RowKind::Cached(_, _) | RowKind::Reconnect { .. } | RowKind::SessionHistory(_)
    )));
    harness.press(&["/", &work.name]);
    assert!(!harness.rendered(120, 30).contains("Cached observation"));
    assert!(
        !harness
            .picker
            .rows
            .iter()
            .any(|row| matches!(row.kind, RowKind::Cached(_, _) | RowKind::Reconnect { .. }))
    );
    harness.press(&["esc", "w"]);
    assert!(!harness.rendered(120, 30).contains(&work.name));
    assert!(harness.picker.probe_tick(Instant::now()).is_none());
}

#[test]
fn local_active_and_parked_shell_computers_cannot_be_hidden() {
    let local = worker("local", "Local");
    let mut local_harness = Harness::new(vec![local.clone()], vec![ready(&local, vec![])]);
    local_harness.press(&["h"]);
    assert!(
        local_harness
            .picker
            .notice
            .contains("local computer cannot")
    );
    assert!(!local_harness.picker.entries.is_empty());
    assert!(local_harness.picker.state.computers.hidden.is_empty());

    let _env = crate::test_support::env_read();
    let remote = remote("remote", "Remote", "remote.example");
    let work = session("$1", "work");
    let mut harness = Harness::with_state(
        vec![remote.clone()],
        vec![ready(&remote, vec![work.clone()])],
        used_state(std::slice::from_ref(&remote)),
    );
    attach_fixture(&mut harness, &remote, &work);
    harness.picker.terminal_focused = false;
    harness.press(&["h"]);
    assert!(harness.picker.notice.contains("Detach the active session"));
    assert!(harness.picker.active.is_some());
    assert!(harness.picker.state.computers.hidden.is_empty());
    let shell = shell_fixture(&harness, "exec /bin/cat");
    harness.picker.parked_shells.push(shell);
    harness.picker.active = None;
    harness.press(&["h"]);
    assert!(harness.picker.notice.contains("companion shells"));
    assert_eq!(harness.picker.parked_shells.len(), 1);
    assert!(harness.picker.state.computers.hidden.is_empty());
}

#[test]
fn hidden_manager_restores_exact_identity_and_rediscovery_respects_scope() {
    let restored = remote("same-key", "Restore me", "restored.example");
    let keep_hidden = remote("same-key", "Keep hidden", "other.example");
    let mut state = State::default();
    for worker in [&restored, &keep_hidden] {
        state
            .apply(StateChange::HideComputer(&WorkspaceHost::from_worker(
                worker,
            )))
            .unwrap();
    }
    let mut harness = Harness::with_state(vec![restored.clone()], vec![], state);
    select_control(&mut harness.picker, RowKind::ManageHidden);
    assert!(
        harness
            .picker
            .row_entry(harness.picker.current_row().unwrap())
            .is_none()
    );
    harness.press(&["enter"]);
    let view = harness.rendered(120, 20);
    assert!(
        view.contains("restored.example") && view.contains("other.example"),
        "{view}"
    );
    let Some(command @ Command::Discover { .. }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("restore must rediscover rather than directly probe a saved endpoint");
    };
    assert_eq!(
        harness.picker.state.computers.hidden,
        vec![WorkspaceHost::from_worker(&keep_hidden)]
    );
    assert!(harness.picker.state.computers.used.is_empty());
    harness.press(&["esc"]);
    assert!(harness.picker.computer_ui.manager.is_none());
    assert!(harness.picker.current_row().is_none());
    assert!(harness.picker.activate().is_none());
    assert!(harness.picker.computer_ui.manager.is_none());
    let ignored = restored.key.clone();
    harness.picker.services.discover = Arc::new(move |_| {
        let config = crate::workers::Config {
            ignore: vec![ignored.clone()],
            ..Default::default()
        };
        let mut report = discovery(vec![], String::new());
        report.scope =
            crate::workers::DiscoveryScope::new(&config, &crate::options::Options::default())?;
        Ok(report)
    });
    harness.drive(Some(command));
    assert!(
        harness.picker.entries.is_empty(),
        "restoring cannot bypass discovery exclusions"
    );
    assert!(
        harness
            .effects
            .borrow()
            .states
            .last()
            .unwrap()
            .computers
            .hidden
            .iter()
            .all(|host| !host.matches(&restored))
    );
    harness.press(&["esc"]);
    assert!(harness.picker.computer_ui.manager.is_none());
}

#[test]
fn hidden_manager_blocks_paste_mouse_and_repeat_restore_and_has_contextual_help() {
    let hidden = remote("hidden", "Hidden", "hidden.example");
    let mut state = State::default();
    state
        .apply(StateChange::HideComputer(&WorkspaceHost::from_worker(
            &hidden,
        )))
        .unwrap();
    let mut harness = Harness::with_state(vec![], vec![], state);
    harness.press(&["H"]);
    harness.picker.paste("\u{1b}hqr\n");
    harness.picker.key(KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    harness
        .picker
        .mouse(wheel(MouseEventKind::Down(event::MouseButton::Left), 1, 1));
    assert_eq!(
        harness.picker.state.computers.hidden,
        vec![WorkspaceHost::from_worker(&hidden)]
    );
    assert!(!harness.picker.quit);
    assert!(harness.picker.filter.is_empty());
    harness
        .picker
        .key(KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE));
    assert!(
        harness
            .rendered(120, 35)
            .contains("Manage hidden computers")
    );
    harness.press(&["esc"]);
    assert!(harness.picker.computer_ui.manager.is_some());
    harness.press(&["esc"]);
    assert!(harness.picker.computer_ui.manager.is_none());
}

#[test]
fn clearing_accepted_other_search_restores_disclosure_selection() {
    let unknown = remote("unknown", "Unfamiliar", "unknown");
    for check in [false, true] {
        let mut harness = Harness::with_state(
            vec![unknown.clone()],
            vec![ready(&unknown, vec![session("$1", "work")])],
            State::default(),
        );
        harness.press(&["/", "Unfamiliar", "enter"]);
        if check {
            harness.press(&["enter"]);
        }
        harness.press(&["esc"]);
        assert_eq!(harness.picker.selection, Selection::OtherComputers);
        assert!(harness.picker.current_row().unwrap().kind == RowKind::OtherHeader);
        assert!(!harness.picker.computer_ui.other_expanded);
        assert!(harness.picker.pending.is_empty());
    }
}

#[test]
fn hidden_manager_control_c_closes_without_quitting_or_changing_preferences() {
    let mut harness = Harness::new(vec![], vec![]);
    harness.press(&["H"]);
    assert!(harness.picker.computer_ui.manager.is_some());
    let state = harness.picker.state.clone();
    harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(harness.picker.computer_ui.manager.is_none());
    assert!(!harness.picker.quit);
    assert_eq!(harness.picker.state, state);
}

#[test]
fn hiding_cancels_only_that_computers_background_recovery_checks() {
    use crate::workspaces::{Action, Reply, Snapshot};

    for mode in 0..3 {
        for hide_target in [false, true] {
            let target = remote("box", "Box", "box");
            let other = remote("other", "Other", "other");
            let mut saved = saved_workspace_fixture();
            saved.host = WorkspaceHost::from_worker(&target);
            let mut state = used_state(&[target.clone(), other.clone()]);
            state.remember_workspaces = mode == 0;
            if mode == 1 {
                state.workspaces.push(saved.clone());
            } else if mode == 2 {
                state.workspace_recorders.push(saved.host.clone());
            }
            let mut harness = Harness::with_state(
                vec![target.clone(), other.clone()],
                vec![
                    ready(&target, vec![]),
                    failed(&other, Status::AuthRequired, "Sign in required"),
                ],
                state,
            );
            let Command::Workspace {
                epoch,
                worker,
                action,
                cancel,
            } = harness.picker.workspace_tick(Instant::now()).unwrap()
            else {
                panic!()
            };
            assert_eq!(worker, target);
            assert!(matches!(
                (mode, &action),
                (0, Action::Scan) | (1, Action::Inspect) | (2, Action::Disable)
            ));
            harness.picker.selection =
                Selection::Computer(if hide_target { &target } else { &other }.key.clone());
            harness.picker.rebuild();
            harness.press(&["h"]);
            assert_eq!(cancel.is_cancelled(), hide_target);
            let after_hide = harness.picker.state.clone();
            let writes = harness.effects.borrow().states.len();
            saved.record.name = "late-result".into();
            harness.picker.update(Message::Workspace {
                epoch,
                worker,
                action,
                result: Ok(Reply {
                    snapshot: Snapshot {
                        records: vec![saved.record],
                        live: vec![],
                        recording: mode == 0,
                        pending_restarts: vec![],
                    },
                    restored: None,
                    recorder_path: None,
                    detail: String::new(),
                }),
            });
            if hide_target {
                assert_eq!(harness.picker.state, after_hide);
                assert_eq!(harness.effects.borrow().states.len(), writes);
            } else {
                assert!(harness.effects.borrow().states.len() > writes);
                if mode == 2 {
                    assert!(harness.picker.state.workspace_recorders.is_empty());
                } else {
                    assert_eq!(
                        harness.picker.state.workspaces[0].record.name,
                        "late-result"
                    );
                }
            }
        }
    }
}

#[test]
fn hiding_waits_for_an_explicit_recovery_mutation() {
    let target = remote("box", "Box", "box");
    let mut harness = Harness::new(vec![target.clone()], vec![ready(&target, vec![])]);
    harness.picker.workspace_ui.panel = Some(super::super::workspaces::Panel::Confirm {
        worker: target.clone(),
        action: crate::workspaces::Action::Forget("a".repeat(64)),
        description: "Forget saved record".into(),
    });
    let command = harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    let Command::Workspace { cancel, .. } = command.unwrap() else {
        panic!()
    };
    harness.press(&["esc"]);
    harness.picker.selection = Selection::Computer(target.key.clone());
    harness.picker.rebuild();
    harness.press(&["h"]);
    assert!(!cancel.is_cancelled());
    assert!(!harness.picker.computer_hidden(&target));
    assert!(harness.picker.notice.contains("recovery operation"));
}

#[test]
fn mouse_expands_other_and_opens_hidden_manager_without_entry_lookup() {
    let unknown = remote("unknown", "Unknown", "unknown.example");
    let hidden = remote("hidden", "Hidden", "hidden.example");
    let mut state = State::default();
    state
        .apply(StateChange::HideComputer(&WorkspaceHost::from_worker(
            &hidden,
        )))
        .unwrap();
    let mut harness = Harness::with_state(vec![unknown], vec![], state);
    harness.buffer(120, 30);
    let index = harness
        .picker
        .rows
        .iter()
        .position(|row| row.kind == RowKind::OtherHeader)
        .unwrap();
    let click = harness.row_click(index);
    assert!(matches!(
        harness.picker.mouse(click),
        Some(Command::Scan { .. })
    ));
    assert!(harness.picker.computer_ui.other_expanded);
    harness.buffer(120, 30);
    let index = harness
        .picker
        .rows
        .iter()
        .position(|row| row.kind == RowKind::ManageHidden)
        .unwrap();
    let click = harness.row_click(index);
    assert!(harness.picker.mouse(click).is_none());
    assert_eq!(harness.picker.selection, Selection::ManageHidden);
    assert!(harness.picker.computer_ui.manager.is_some());
    for (width, height) in [(120, 30), (40, 8), (2, 2)] {
        harness.buffer(width, height);
    }
}
