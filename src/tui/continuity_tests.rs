use super::*;
use crate::continuity::{Change, Intent, WorkId};
use crate::state::WorkspaceHost;
use crate::workspaces::{Action, Identity, Reply, Snapshot};

fn refresh_failure(harness: &mut Harness, computer: &Worker) {
    let generation = match harness.picker.rescan(false) {
        Command::Discover { generation, .. } => generation,
        _ => unreachable!(),
    };
    harness.picker.update(Message::Discovered {
        generation,
        result: Ok(discovery(
            vec![computer.clone()],
            "Tailscale service unavailable".into(),
        )),
    });
    harness.picker.update(Message::Inventory {
        generation,
        inventory: Some(failed(computer, Status::Unreachable, "connection refused")),
    });
    harness.picker.update(Message::Inventory {
        generation,
        inventory: None,
    });
}

#[test]
fn continuity_kept_running_work_attaches_without_recovery_recording() {
    let computer = worker("local", "Laptop");
    let live = session("$3", "project");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![live.clone()])],
    );
    harness.press(&["w"]);
    assert!(harness.rendered(80, 24).contains("No work to resume"));
    harness.press(&["esc", "i", "k", "esc", "w", "enter"]);
    assert_eq!(harness.launched().len(), 1);
    assert_eq!(harness.launched()[0].session.as_ref(), Some(&live));
    assert!(!harness.picker.state.remember_workspaces);
    assert!(harness.picker.workspace_tick(Instant::now()).is_none());
}

#[test]
fn continuity_complete_is_user_owned_and_reopen_is_reversible() {
    let computer = worker("local", "Laptop");
    let mut live = session("$3", "project");
    live.agent = Some(crate::tmux::AgentStatus {
        state: AgentState::Done,
        since: Some(NOW),
    });
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![live.clone()])],
    );
    harness.press(&["i", "k", "esc", "w"]);
    assert!(harness.rendered(80, 24).contains("Kept"));
    harness.press(&["i", "c", "esc"]);
    assert!(harness.rendered(80, 24).contains("No work to resume"));
    harness.press(&["c"]);
    assert!(harness.rendered(80, 24).contains("Complete"));
    harness.press(&["i", "o", "k", "esc"]);
    assert!(harness.rendered(80, 24).contains("Kept"));
    assert_eq!(harness.picker.entries[0].sessions(), &[live]);
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_cached_pins_and_groups_survive_failure_empty_inventory_and_restart() {
    let dir = crate::test_support::TempDir::new();
    let path = dir
        .path()
        .join("continuity.json")
        .to_str()
        .unwrap()
        .to_owned();
    let computer = remote("node-id", "Buildbox", "alice@box");
    let live = session("$3", "project");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![live.clone()])],
    );
    assert!(harness.picker.persist_group(GroupChange::SetEnabled(true)));
    harness.picker.continuity.path = Some(path.clone());
    harness.picker.observe_work(&computer, &[live]);
    harness.press(&[
        "f",
        "i",
        "k",
        "esc",
        "m",
        "n",
        "Project group",
        "enter",
        "esc",
    ]);
    refresh_failure(&mut harness, &computer);
    let view = harness.rendered(120, 40);
    assert!(
        view.contains("1 saved session") && view.contains("Pinned"),
        "{view}"
    );
    assert!(harness.picker.entries[0].sessions().is_empty());
    assert!(harness.picker.selected_session().is_none());
    harness.press(&["w", "enter"]);
    assert!(harness.launched().is_empty());
    let details = harness.rendered(80, 24);
    assert!(details.contains("Work: project"), "{details}");
    assert!(details.contains("Press r to refresh"), "{details}");
    harness.press(&["esc"]);
    assert!(harness.rendered(80, 24).contains("Resume work"));
    let state = harness.picker.state.clone();
    let mut restarted = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![])],
        state,
    );
    restarted.picker.continuity.catalog = crate::continuity::load(&path).unwrap();
    restarted.picker.continuity.path = Some(path);
    restarted.picker.rebuild();
    let view = restarted.rendered(120, 40);
    assert!(
        view.contains("Project group") && view.contains("Session history"),
        "{view}"
    );
    assert!(
        !view.contains("Cached") && !view.contains("Pinned sessions"),
        "{view}"
    );
    restarted.select_history("node-id");
    restarted.press(&["enter"]);
    let history = restarted.rendered(120, 40);
    assert!(
        history.contains("project") && history.contains("Cached"),
        "{history}"
    );
    assert!(restarted.picker.entries[0].sessions().is_empty());
}

#[test]
fn continuity_unkept_observations_do_not_fill_resume_and_reused_names_do_not_inherit_intent() {
    let computer = worker("local", "Laptop");
    let original = session("$3", "project");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![original.clone()])],
    );
    refresh_failure(&mut harness, &computer);
    harness.press(&["w"]);
    assert!(harness.rendered(80, 24).contains("No work to resume"));
    let host = WorkspaceHost::from_worker(&computer);
    harness.picker.save_continuity(Change::Intent {
        host: &host,
        id: &WorkId::Runtime(Identity::from_session(&original)),
        intent: Intent::Kept,
    });
    let mut replacement = original.clone();
    replacement.created += 1;
    harness
        .picker
        .observe_work(&computer, &[replacement.clone()]);
    harness.picker.entries[0].update_inventory(ready(&computer, vec![replacement]), false);
    assert!(harness.picker.resume_work(0).is_none());
    assert!(harness.launched().is_empty());
    assert_eq!(
        harness.picker.continuity.catalog.work[1].intent,
        Intent::Open
    );
}

#[test]
fn continuity_scope_hides_cached_work_and_blocks_recovery_after_destination_change() {
    let computer = remote("box", "Buildbox", "alice@box");
    let live = session("$3", "project");
    let mut harness = Harness::new(vec![computer.clone()], vec![ready(&computer, vec![live])]);
    harness.press(&["i", "k", "esc"]);
    let opts = crate::options::Options {
        local_only: true,
        ..Default::default()
    };
    let report =
        crate::workers::discover(&Cancel::new(), &crate::workers::Config::default(), &opts)
            .unwrap();
    let generation = harness.picker.generation;
    let command = harness.picker.update(Message::Discovered {
        generation,
        result: Ok(report),
    });
    if let Some(Command::Scan { workers, .. }) = command {
        assert!(workers.iter().all(|worker| worker.destination.is_none()));
    }
    assert!(!harness.rendered(100, 30).contains("Buildbox"));
    harness.press(&["w"]);
    assert!(!harness.rendered(80, 24).contains("project"));
    assert!(harness.picker.resume_work(0).is_none());
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_read_only_inspect_and_confirmation_recheck_pending_and_freshness() {
    let computer = worker("box", "box");
    let saved = saved_workspace_fixture();
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![])],
        State {
            workspaces: vec![saved.clone()],
            ..Default::default()
        },
    );
    let Some(Command::Workspace {
        epoch,
        worker,
        action,
        ..
    }) = harness.picker.workspace_tick(Instant::now())
    else {
        panic!("Inspect existing recovery host");
    };
    assert!(matches!(action, Action::Inspect));
    harness.picker.update(Message::Workspace {
        epoch,
        worker,
        action,
        result: Ok(Reply {
            snapshot: Snapshot {
                records: vec![saved.record.clone()],
                live: vec![],
                recording: false,
                pending_restarts: vec![],
            },
            restored: None,
            recorder_path: None,
            detail: String::new(),
        }),
    });
    harness.press(&["w", "enter", "enter"]);
    let view = harness.rendered(80, 24);
    assert!(
        view.contains("Choose conversation") && view.contains("Enter choose conversation"),
        "{view}"
    );
    harness.picker.clock = Some(Instant::now() + Duration::from_secs(30));
    assert!(
        harness
            .picker
            .key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .is_none()
    );
    assert!(harness.rendered(80, 24).contains("expired"));
    assert!(!harness.picker.state.remember_workspaces);
    assert!(harness.picker.state.workspace_recorders.is_empty());
}

#[test]
fn continuity_pending_restart_never_replays_even_when_runtime_is_absent() {
    let mut harness = workspace_harness();
    let Some(Command::Workspace {
        epoch,
        worker,
        action,
        ..
    }) = harness.picker.workspace_tick(Instant::now())
    else {
        panic!("scan");
    };
    let saved = saved_workspace_fixture();
    harness.picker.update(Message::Workspace {
        epoch,
        worker,
        action,
        result: Ok(Reply {
            snapshot: Snapshot {
                records: vec![saved.record.clone()],
                live: vec![],
                recording: true,
                pending_restarts: vec![saved.record.id.clone()],
            },
            restored: None,
            recorder_path: None,
            detail: String::new(),
        }),
    });
    harness.press(&["w", "enter", "y"]);
    let view = harness.rendered(120, 40);
    assert!(
        view.contains("Uncertain restart") && view.contains("Press r to refresh"),
        "{view}"
    );
    assert!(harness.picker.workspace_ui.panel.is_none());
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_malformed_catalog_does_not_erase_pins_or_block_live_attach() {
    let dir = crate::test_support::TempDir::new();
    let path = dir
        .path()
        .join("continuity.json")
        .to_str()
        .unwrap()
        .to_owned();
    std::fs::write(&path, b"malformed").unwrap();
    let computer = worker("local", "Laptop");
    let live = session("$3", "project");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![live.clone()])],
    );
    harness.picker.continuity.path = Some(path.clone());
    harness.picker.observe_work(&computer, &[live]);
    harness.press(&["f", "enter"]);
    assert!(harness.picker.state.is_pinned("local", "project"));
    assert_eq!(harness.launched().len(), 1);
    assert_eq!(std::fs::read(&path).unwrap(), b"malformed");
    assert!(!harness.picker.continuity.error.is_empty());
}

#[test]
fn continuity_submitted_origin_is_saved_without_default_and_not_taken_from_mutable_form() {
    let computer = worker("local", "Laptop");
    let mut harness = Harness::new(vec![computer.clone()], vec![ready(&computer, vec![])]);
    harness.press(&["n", "project", "up"]);
    let Some(Command::Create { worker, .. }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("create");
    };
    harness.picker.creation = None;
    let live = session("$7", "project");
    harness.picker.update(Message::Created {
        worker,
        result: Ok((live.clone(), vec![live])),
    });
    let origin = harness.picker.continuity.catalog.work[0]
        .origin
        .as_ref()
        .unwrap();
    assert_eq!(origin.mode, "Shell");
    assert_eq!(origin.directory, "~");
    assert_eq!(origin.submitted, NOW);
    assert!(harness.picker.state.launcher.is_none());
}

#[test]
fn continuity_resume_refocuses_owned_terminal_after_discovery_loss_without_new_attach() {
    let _environment = crate::test_support::env_read();
    let mut harness = terminal_harness(&["/bin/cat"]);
    harness.picker.terminal_focused = false;
    harness.press(&["i", "k", "esc"]);
    let computer = harness.picker.entries[0].worker.clone();
    let started = harness.picker.active.as_ref().unwrap().started;
    refresh_failure(&mut harness, &computer);
    harness.picker.clock = Some(Instant::now() + Duration::from_secs(60));
    harness.press(&["w"]);
    let resume = harness.rendered(80, 24);
    assert!(resume.contains("Enter focus existing terminal"), "{resume}");
    assert!(resume.contains("Esc back"), "{resume}");
    harness.press(&["enter"]);
    assert!(harness.picker.terminal_focused);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_details_scroll_to_exact_omp_and_lineage_without_launching() {
    let computer = worker("box", "box");
    let mut saved = saved_workspace_fixture();
    saved.record.windows[0].panes[0].omp = Some(crate::workspaces::Omp {
        session_id: "conversation-123".into(),
        session_file: "/home/user/history/conversation.jsonl".into(),
        profile: "work".into(),
        cwd: "/home/user/project".into(),
    });
    saved.record.lineage = Some(Box::new(crate::workspaces::Lineage {
        previous: Identity {
            created: 2,
            ..saved.record.session.clone()
        },
        restored_at: NOW,
    }));
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![])],
        State {
            workspaces: vec![saved],
            ..Default::default()
        },
    );
    harness.press(&["w", "i"]);
    let first = harness.rendered(80, 24);
    assert!(
        first.contains("Immutable key") && first.contains("Task state"),
        "{first}"
    );
    harness
        .picker
        .key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    harness
        .picker
        .key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    let last = harness.rendered(80, 24);
    assert!(
        last.contains("conversation-123") && last.contains("Restored at Unix"),
        "{last}"
    );
    assert!(harness.launched().is_empty());
    assert!(harness.picker.creation_pending.is_none());
}

#[test]
fn continuity_unresolved_startup_scope_never_projects_or_probes_saved_remote_work() {
    let computer = remote("box", "Buildbox", "alice@box");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![session("$3", "project")])],
    );
    harness.press(&["i", "k", "esc"]);
    harness.picker.continuity.scope_initialized = false;
    harness.picker.continuity.scope_valid = false;
    harness.picker.entries.clear();
    harness.picker.open_resume();
    assert!(!harness.rendered(80, 24).contains("project"));
    assert!(harness.picker.workspace_tick(Instant::now()).is_none());
    assert!(harness.picker.resume_work(0).is_none());
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_confirmation_reloads_scope_after_config_edit() {
    let dir = crate::test_support::TempDir::new();
    let config = dir.path().join("cli.json").to_str().unwrap().to_owned();
    std::fs::write(&config, b"{\"hosts\":{},\"ignore\":[]}").unwrap();
    let mut harness = workspace_harness();
    harness.picker.continuity.options = Some(crate::options::Options {
        config_path: config.clone(),
        ..Default::default()
    });
    deliver_workspace_scan(&mut harness, false);
    harness.press(&["w", "enter", "enter"]);
    assert!(
        harness
            .rendered(80, 24)
            .contains("Enter choose conversation")
    );
    std::fs::write(&config, b"{\"hosts\":{},\"ignore\":[\"box\"]}").unwrap();
    assert!(
        harness
            .picker
            .key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .is_none()
    );
    assert!(harness.rendered(80, 24).contains("configuration changed"));
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_removed_routes_stay_cached_without_becoming_probe_targets() {
    let local = worker("local", "Laptop");
    let old = remote("dev", "Old computer", "alice@box");
    let renamed = remote("devbox", "Renamed computer", "alice@box");
    for (replacement, warning, ignored) in [
        (None, "", false),
        (None, "Tailscale service unavailable", false),
        (Some(renamed.clone()), "", false),
        (None, "", true),
    ] {
        let live = session("$3", "cached-project");
        let mut harness = Harness::new(vec![old.clone()], vec![ready(&old, vec![live.clone()])]);
        harness.press(&["f", "i", "k", "esc"]);
        let mut config = crate::workers::Config::default();
        if let Some(worker) = &replacement {
            config
                .hosts
                .insert(worker.key.clone(), worker.destination.clone().unwrap());
        }
        if ignored {
            config.ignore.push(old.key.clone());
        }
        let mut workers = vec![local.clone()];
        workers.extend(replacement);
        let mut report = discovery(workers.clone(), warning.into());
        report.scope = crate::workers::DiscoveryScope::new(&config, &Default::default()).unwrap();
        let Command::Discover { generation, .. } = harness.picker.rescan(false) else {
            unreachable!();
        };
        let Some(Command::Scan {
            workers: targets, ..
        }) = harness.picker.update(Message::Discovered {
            generation,
            result: Ok(report),
        })
        else {
            panic!("fresh discovery targets must still be scanned");
        };
        assert_eq!(targets, workers);
        assert!(!targets.iter().any(|worker| worker.key == old.key));
        harness.picker.update(Message::Inventory {
            generation,
            inventory: Some(ready(&old, vec![live.clone()])),
        });
        harness.picker.update(Message::Inventory {
            generation,
            inventory: None,
        });
        let view = harness.rendered(120, 40);
        if ignored {
            assert!(!view.contains("cached-project"), "{view}");
            assert!(!view.contains("Old computer"), "{view}");
        } else {
            assert!(!view.contains("Cached ·"), "{view}");
            assert!(!view.contains("Pinned sessions"), "{view}");
            assert!(view.contains("Session history (1)"), "{view}");
            assert!(harness.picker.state.is_pinned(&old.key, &live.name));
            harness.picker.selection = Selection::SessionHistory(old.key.clone());
            harness.picker.rebuild();
            harness.press(&["enter"]);
            let history = harness.rendered(120, 40);
            assert!(history.contains("Cached · cached-project"), "{history}");
            let remembered = harness
                .picker
                .entries
                .iter()
                .find(|entry| entry.worker.key == old.key)
                .unwrap();
            assert_eq!(remembered.status(), Status::ProbeFailed);
            assert!(remembered.sessions().is_empty());
            harness.picker.selection = Selection::Computer(old.key.clone());
            harness.picker.rebuild();
            let view = harness.rendered(120, 40);
            assert!(view.contains("has not accepted this route"), "{view}");
            assert!(!view.contains("try connecting interactively"), "{view}");
            assert!(!view.contains("enter connect"), "{view}");
            assert!(harness.picker.activate().is_none());
            assert!(harness.picker.input.is_none());
        }
        harness.press(&["w"]);
        assert!(
            harness
                .picker
                .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                .is_none()
        );
        assert!(harness.picker.workspace_tick(Instant::now()).is_none());
        assert!(harness.launched().is_empty());
        let next = harness
            .picker
            .update(Message::Checked(ready(&old, vec![live])));
        assert!(matches!(next, Some(Command::Discover { .. })));
        assert!(
            harness
                .picker
                .entries
                .iter()
                .all(|entry| entry.sessions().is_empty())
        );
    }
}

#[test]
fn continuity_explicit_scope_hides_unselected_cached_computers_without_probing_them() {
    let old = remote("old", "Old computer", "alice@old");
    let selected = remote("selected", "Selected computer", "alice@selected");
    let mut harness = Harness::new(
        vec![old.clone()],
        vec![ready(&old, vec![session("$3", "old-project")])],
    );
    harness.press(&["f", "i", "k", "esc"]);
    let config = crate::workers::Config {
        hosts: [(selected.key.clone(), selected.destination.clone().unwrap())].into(),
        ..Default::default()
    };
    let options = crate::options::Options {
        hosts: vec![selected.key.clone()],
        ..Default::default()
    };
    let mut report = discovery(vec![selected.clone()], String::new());
    report.scope = crate::workers::DiscoveryScope::new(&config, &options).unwrap();
    let Command::Discover { generation, .. } = harness.picker.rescan(false) else {
        unreachable!();
    };
    let Some(Command::Scan { workers, .. }) = harness.picker.update(Message::Discovered {
        generation,
        result: Ok(report),
    }) else {
        panic!("explicit worker must be scanned");
    };
    assert_eq!(workers, vec![selected]);
    assert!(!harness.rendered(120, 40).contains("old-project"));
    assert!(harness.picker.state.is_pinned("old", "old-project"));
    harness.press(&["w"]);
    assert!(!harness.rendered(120, 40).contains("old-project"));
}

#[test]
fn continuity_stale_running_resume_checks_then_attaches_exact_runtime() {
    let computer = remote("box", "Buildbox", "alice@box");
    let live = session("$3", "project");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![live.clone(), session("$9", "other")])],
    );
    harness.press(&["i", "k", "esc", "w"]);
    harness.picker.clock = Some(Instant::now() + Duration::from_secs(16));
    let stale = harness.rendered(80, 24);
    assert!(stale.contains("Enter check again"), "{stale}");
    assert!(!stale.contains("Enter attach"), "{stale}");
    let command = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(command, Some(Command::Discover { .. })));
    let view = harness.rendered(100, 30);
    assert!(view.contains("Checking this work"), "{view}");
    assert!(!view.contains("Cannot prove"), "{view}");
    assert!(harness.launched().is_empty());
    harness.drive(command);
    assert!(harness.launched().is_empty());
    assert!(harness.rendered(80, 24).contains("Enter attach"));
    harness.press(&["enter"]);
    let choices = harness.launched();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].worker, computer);
    assert_eq!(choices[0].session.as_ref(), Some(&live));
}

#[test]
fn continuity_discovery_removal_keeps_owned_terminal_refocusable() {
    let _environment = crate::test_support::env_read();
    let mut harness = terminal_harness(&["/bin/cat"]);
    harness.picker.terminal_focused = false;
    harness.press(&["i", "k", "esc"]);
    let started = harness.picker.active.as_ref().unwrap().started;
    let Command::Discover { generation, .. } = harness.picker.rescan(false) else {
        unreachable!();
    };
    assert!(
        harness
            .picker
            .update(Message::Discovered {
                generation,
                result: Ok(discovery(vec![], String::new())),
            })
            .is_none()
    );
    assert_eq!(harness.picker.entries[0].status(), Status::ProbeFailed);
    harness.picker.clock = Some(Instant::now() + Duration::from_secs(60));
    harness.press(&["w", "enter"]);
    assert!(harness.picker.terminal_focused);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_workspace_binding_rebuilds_cached_rows_and_preserves_exact_selection() {
    let computer = worker("box", "box");
    let restored = session("$8", "restored-work");
    let target = session("$9", "exact-target");
    for select_restored in [false, true] {
        let mut harness = Harness::new(
            vec![computer.clone()],
            vec![ready(&computer, vec![restored.clone(), target.clone()])],
        );
        let mut saved = saved_workspace_fixture();
        harness.picker.persist_state(StateChange::MergeWorkspaces {
            host: &saved.host,
            records: std::slice::from_ref(&saved.record),
        });
        harness.picker.seed_continuity();
        harness
            .picker
            .update(Message::Checked(ready(&computer, vec![])));
        harness.select_history("box");
        harness.press(&["enter"]);
        let selected = if select_restored { &restored } else { &target };
        harness.picker.selection = Selection::Cached(
            saved.host.clone(),
            WorkId::Runtime(Identity::from_session(selected)),
            WorkSection::Computer,
        );
        harness.picker.rebuild();
        let Some(Command::Workspace {
            epoch,
            worker,
            action,
            ..
        }) = harness.picker.workspace_tick(Instant::now())
        else {
            panic!("inspect saved workspace");
        };
        assert!(matches!(action, Action::Inspect));
        saved.record.lineage = Some(Box::new(crate::workspaces::Lineage {
            previous: saved.record.session.clone(),
            restored_at: NOW + 1,
        }));
        saved.record.session = Identity::from_session(&restored);
        saved.record.name.clone_from(&restored.name);
        saved.record.updated += 1;
        assert!(
            harness
                .picker
                .update(Message::Workspace {
                    epoch,
                    worker,
                    action,
                    result: Ok(Reply {
                        snapshot: Snapshot {
                            records: vec![saved.record.clone()],
                            live: vec![],
                            recording: false,
                            pending_restarts: vec![],
                        },
                        restored: None,
                        recorder_path: None,
                        detail: String::new(),
                    }),
                })
                .is_none()
        );
        let expected = Selection::Cached(
            saved.host.clone(),
            if select_restored {
                WorkId::Workspace(saved.record.id.clone())
            } else {
                WorkId::Runtime(Identity::from_session(&target))
            },
            WorkSection::Computer,
        );
        assert_eq!(harness.picker.selection, expected);
        assert_eq!(
            harness
                .picker
                .selection_of(harness.picker.current_row().unwrap()),
            expected
        );
        let view = harness.rendered(120, 40);
        assert!(
            view.contains("exact-target") && view.contains("restored-work"),
            "{view}"
        );
        harness.press(&["i"]);
        let details = harness.rendered(120, 40);
        assert!(
            details.contains(&format!("Work: {}", selected.name)),
            "{details}"
        );
        assert!(
            details.contains(&format!("Runtime: {}", selected.id)),
            "{details}"
        );
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn continuity_forget_local_observation_preserves_saved_state_and_owned_process() {
    let _environment = crate::test_support::env_read();
    let dir = crate::test_support::TempDir::new();
    let path = dir
        .path()
        .join("continuity.json")
        .to_str()
        .unwrap()
        .to_owned();
    let mut harness = terminal_harness(&["/bin/cat"]);
    harness.picker.terminal_focused = false;
    let computer = harness.picker.active.as_ref().unwrap().worker.clone();
    let live = harness
        .picker
        .active
        .as_ref()
        .unwrap()
        .session
        .clone()
        .unwrap();
    let started = harness.picker.active.as_ref().unwrap().started;
    harness.picker.continuity.path = Some(path.clone());
    harness
        .picker
        .observe_work(&computer, std::slice::from_ref(&live));
    let saved = saved_workspace_fixture();
    harness.picker.persist_state(StateChange::MergeWorkspaces {
        host: &saved.host,
        records: std::slice::from_ref(&saved.record),
    });
    harness.picker.seed_continuity();
    assert!(harness.picker.persist_group(GroupChange::SetEnabled(true)));
    harness.press(&["f", "m", "n", "Cleanup group", "enter", "esc"]);
    harness.picker.show_session(&computer.key, &live.id);
    harness.press(&["i", "k"]);
    let state = harness.picker.state.clone();
    assert!(state.is_pinned(&computer.key, &live.name));
    assert!(state.groups.group_for(&computer.key, &live.name).is_some());
    let before = crate::continuity::load(&path).unwrap();
    assert!(
        harness
            .rendered(120, 40)
            .contains("d Forget local observation")
    );
    harness.press(&["d", "enter"]);
    let view = harness.rendered(120, 40);
    assert!(view.contains("Forget local observation?"), "{view}");
    assert!(
        view.contains(
            "Pins, groups, remote records, conversation history and processes are unchanged"
        ),
        "{view}"
    );
    assert!(
        view.contains("Saved or live observations may return"),
        "{view}"
    );
    assert_eq!(crate::continuity::load(&path).unwrap(), before);
    harness.press(&["esc"]);
    assert!(harness.rendered(120, 40).contains("Details"));
    assert_eq!(crate::continuity::load(&path).unwrap(), before);
    harness.press(&["d"]);
    assert!(
        harness
            .picker
            .key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .is_none()
    );
    assert!(crate::continuity::load(&path).unwrap().work.is_empty());
    assert_eq!(harness.picker.state, state);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(harness.picker.entries[0].sessions().contains(&live));
    assert!(harness.picker.creation_pending.is_none());
    assert!(harness.picker.ending_pending.is_none());
    assert!(harness.launched().is_empty());
    harness
        .picker
        .observe_work(&computer, std::slice::from_ref(&live));
    let returned = crate::continuity::load(&path).unwrap();
    assert_eq!(returned.work.len(), 1);
    assert_eq!(returned.work[0].id, WorkId::Workspace(saved.record.id));
    assert_eq!(returned.work[0].intent, Intent::Open);
}

#[test]
fn continuity_forget_without_catalog_file_removes_only_captured_observation() {
    let computer = worker("local", "Laptop");
    let first = session("$1", "first");
    let second = session("$2", "second");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![first.clone(), second.clone()])],
    );
    harness.press(&["i", "d"]);
    harness.picker.show_session(&computer.key, &second.id);
    assert!(
        harness
            .picker
            .key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .is_none()
    );
    let work = &harness.picker.continuity.catalog.work;
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].runtime, Identity::from_session(&second));
    assert_eq!(harness.picker.entries[0].sessions(), &[first, second]);
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_diagnostics_shows_background_recovery_errors() {
    let mut harness = workspace_harness();
    let Some(Command::Workspace {
        epoch,
        worker,
        action,
        ..
    }) = harness.picker.workspace_tick(Instant::now())
    else {
        panic!("workspace capture");
    };
    harness.picker.update(Message::Workspace {
        epoch,
        worker,
        action,
        result: Err("Python 3 is unavailable; capture failed".into()),
    });
    harness.picker.open_diagnostics();
    let view = harness.rendered(120, 40);
    assert!(
        view.contains("Recovery: box: Python 3 is unavailable; capture failed"),
        "{view}"
    );
}

#[test]
fn continuity_removed_discovery_route_cannot_launch_an_already_open_sign_in_form() {
    let computer = remote("box", "Buildbox", "alice@box");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![failed(&computer, Status::AuthRequired, "Permission denied")],
    );
    harness.press(&["enter"]);
    assert!(harness.picker.input.is_some());
    let Command::Discover { generation, .. } = harness.picker.rescan(false) else {
        unreachable!();
    };
    assert!(
        harness
            .picker
            .update(Message::Discovered {
                generation,
                result: Ok(discovery(vec![], String::new())),
            })
            .is_none()
    );
    assert!(
        harness
            .picker
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_none()
    );
    assert!(harness.picker.notice.contains("remembered only"));
    assert!(harness.effects.borrow().mappings.is_empty());
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_explicit_username_change_authorizes_only_its_confirmed_route() {
    let computer = remote("box", "Buildbox", "wrong@box");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![failed(&computer, Status::AuthRequired, "Permission denied")],
    );
    harness.press(&["enter"]);
    harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    harness.press(&["alice", "enter"]);
    let signed_in = harness.launched()[0].worker.clone();
    assert_eq!(signed_in.destination.as_deref(), Some("alice@box"));
    let live = session("$4", "project");
    assert!(
        harness
            .picker
            .update(Message::Checked(ready(&signed_in, vec![live.clone()])))
            .is_none()
    );
    assert_eq!(
        harness.picker.selected_session(),
        Some((signed_in.clone(), live.clone()))
    );
    harness.press(&["i", "k", "esc", "w"]);
    let Some(Command::Launch(choice)) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("confirmed explicit route must remain resumable");
    };
    assert_eq!(choice.worker, signed_in);
    assert_eq!(choice.session, Some(live));
    assert!(matches!(
        harness.picker.update(Message::Checked(ready(
            &computer,
            vec![session("$8", "stale")]
        ))),
        Some(Command::Discover { .. })
    ));
    assert_eq!(
        harness.picker.entries[0].worker.destination.as_deref(),
        Some("alice@box")
    );
}

#[test]
fn continuity_cached_history_selection_attaches_exact_runtime() {
    let computer = worker("local", "Laptop");
    let target = session("$3", "project");
    let other = session("$9", "different-work");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![target.clone(), other.clone()])],
    );
    harness
        .picker
        .update(Message::Checked(ready(&computer, vec![])));
    harness.select_history("local");
    harness.press(&["enter"]);
    let selected = Selection::Cached(
        WorkspaceHost::from_worker(&computer),
        WorkId::Runtime(Identity::from_session(&target)),
        WorkSection::Computer,
    );
    harness.picker.selection = selected.clone();
    harness.picker.rebuild();
    assert_eq!(
        harness
            .picker
            .selection_of(harness.picker.current_row().unwrap()),
        selected
    );
    harness.picker.update(Message::Checked(ready(
        &computer,
        vec![other, target.clone()],
    )));
    assert_eq!(harness.picker.selection, selected);
    assert!(harness.picker.current_row().unwrap().kind == RowKind::Session);
    let Some(Command::Launch(choice)) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("fresh exact cached target must become attachable");
    };
    assert_eq!(choice.worker, computer);
    assert_eq!(choice.session, Some(target));
}

#[test]
fn continuity_owned_sign_in_refocuses_after_its_route_leaves_discovery() {
    let _environment = crate::test_support::env_read();
    let mut harness = sign_in_harness();
    let started = harness.picker.active.as_ref().unwrap().started;
    harness
        .picker
        .key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    let Command::Discover { generation, .. } = harness.picker.rescan(false) else {
        unreachable!();
    };
    assert!(
        harness
            .picker
            .update(Message::Discovered {
                generation,
                result: Ok(discovery(vec![], String::new())),
            })
            .is_none()
    );
    harness.press(&["enter"]);
    assert!(harness.picker.terminal_focused);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_pending_inspect_reports_completion_before_explicit_exact_attach() {
    let computer = worker("box", "box");
    let saved = saved_workspace_fixture();
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![])],
        State {
            workspaces: vec![saved.clone()],
            ..Default::default()
        },
    );
    harness.picker.save_continuity(Change::Intent {
        host: &saved.host,
        id: &WorkId::Workspace(saved.record.id.clone()),
        intent: Intent::Kept,
    });
    harness.press(&["w"]);
    let Some(Command::Workspace {
        epoch,
        worker,
        action,
        ..
    }) = harness.picker.workspace_tick(Instant::now())
    else {
        panic!("inspect saved workspace");
    };
    assert!(matches!(action, Action::Inspect));
    let pending = harness.rendered(80, 24);
    assert!(!pending.contains("Enter attach"), "{pending}");
    assert!(!pending.contains("Enter choose conversation"), "{pending}");
    assert!(!pending.contains("x stop"), "{pending}");
    assert!(!pending.contains("f forget"), "{pending}");
    assert!(pending.contains("Esc back"), "{pending}");
    harness.press(&["enter"]);
    let waiting = harness.rendered(120, 40);
    assert_eq!(
        waiting.matches("Workspace request in progress").count(),
        1,
        "{waiting}"
    );
    assert!(
        waiting.contains("Press Enter again after completion"),
        "{waiting}"
    );
    assert!(harness.launched().is_empty());
    assert!(
        harness
            .picker
            .update(Message::Workspace {
                epoch,
                worker,
                action,
                result: Ok(Reply {
                    snapshot: Snapshot {
                        records: vec![saved.record.clone()],
                        live: vec![saved.record.session.clone()],
                        recording: false,
                        pending_restarts: vec![],
                    },
                    restored: None,
                    recorder_path: None,
                    detail: String::new(),
                }),
            })
            .is_none()
    );
    let complete = harness.rendered(120, 40);
    assert_eq!(
        complete.matches("Check complete for box").count(),
        1,
        "{complete}"
    );
    assert!(!complete.contains("request in progress"), "{complete}");
    assert!(complete.contains("Enter attach"), "{complete}");
    assert!(harness.launched().is_empty());
    let Some(Command::OpenWorkspace {
        worker, identity, ..
    }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("explicit Enter must recheck the exact session");
    };
    assert_eq!(identity, saved.record.session);
    let live = session("$0", "work");
    let Some(Command::Launch(choice)) = harness.picker.update(Message::WorkspaceOpened {
        inventory: ready(&worker, vec![session("$9", "other"), live.clone()]),
        worker,
        identity,
    }) else {
        panic!("fresh exact runtime must attach");
    };
    assert_eq!(choice.worker, computer);
    assert_eq!(choice.session, Some(live));
}

#[test]
fn continuity_pending_resume_keeps_workspace_errors_visible() {
    let mut harness = workspace_harness();
    harness.press(&["w"]);
    let Some(Command::Workspace {
        epoch,
        worker,
        action,
        ..
    }) = harness.picker.workspace_tick(Instant::now())
    else {
        panic!("workspace check");
    };
    harness.press(&["enter"]);
    assert!(
        harness
            .picker
            .update(Message::Workspace {
                epoch,
                worker,
                action,
                result: Err("Connection closed before workspace check completed".into()),
            })
            .is_none()
    );
    let failed = harness.rendered(120, 40);
    assert_eq!(
        failed
            .matches("Connection closed before workspace check completed")
            .count(),
        1,
        "{failed}"
    );
    assert!(!failed.contains("request in progress"), "{failed}");
    assert!(!failed.contains("Check complete for"), "{failed}");
    harness.picker.clock = Some(Instant::now() + Duration::from_secs(6));
    assert!(matches!(
        harness.picker.workspace_tick(harness.picker.clock.unwrap()),
        Some(Command::Workspace { .. })
    ));
    harness.press(&["enter"]);
    let retrying = harness.rendered(120, 40);
    assert!(retrying.contains("request in progress"), "{retrying}");
    assert_eq!(
        retrying.matches("Connection closed").count(),
        1,
        "{retrying}"
    );
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_pending_restart_is_not_overridden_by_more_resume_actions() {
    let mut harness = workspace_harness();
    deliver_workspace_scan(&mut harness, false);
    harness.press(&["w", "l"]);
    let review = harness.rendered(110, 30);
    assert!(review.contains("Restore shell layout"), "{review}");
    assert!(review.contains("Shells only"), "{review}");
    assert!(review.contains("Enter restore shells"), "{review}");
    assert!(!review.contains("\\n"), "{review}");
    let Some(Command::Workspace {
        epoch,
        worker,
        action,
        ..
    }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("explicitly confirmed restart");
    };
    assert!(matches!(action, Action::Restart(_)));
    for code in [KeyCode::Enter, KeyCode::Char('f'), KeyCode::Char('x')] {
        assert!(
            harness
                .picker
                .key(KeyEvent::new(code, KeyModifiers::NONE))
                .is_none()
        );
    }
    let pending = harness.rendered(80, 24);
    assert!(pending.contains("request in progress"), "{pending}");
    assert!(!pending.contains("Enter choose conversation"), "{pending}");
    assert!(!pending.contains("x stop"), "{pending}");
    assert!(!pending.contains("f forget"), "{pending}");
    let mut record = saved_workspace_fixture().record;
    record.lineage = Some(Box::new(crate::workspaces::Lineage {
        previous: record.session.clone(),
        restored_at: NOW + 1,
    }));
    record.session = Identity::from_session(&session("$8", "work"));
    record.updated += 1;
    let restored = record.session.clone();
    let Some(Command::OpenWorkspace { identity, .. }) = harness.picker.update(Message::Workspace {
        epoch,
        worker,
        action,
        result: Ok(Reply {
            snapshot: Snapshot {
                records: vec![record],
                live: vec![restored.clone()],
                recording: true,
                pending_restarts: vec![],
            },
            restored: Some(restored.clone()),
            recorder_path: None,
            detail: "Restored explicitly requested workspace".into(),
        }),
    }) else {
        panic!("original restart must retain its exact attachment request");
    };
    assert_eq!(identity, restored);
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_live_selection_does_not_return_to_an_old_cached_server_lifetime() {
    let computer = worker("local", "Laptop");
    let old = session("$3", "project");
    let mut current = old.clone();
    current.server_pid += 1;
    let mut harness = Harness::new(vec![computer.clone()], vec![ready(&computer, vec![old])]);
    harness.picker.show_session("local", "$3");
    harness
        .picker
        .update(Message::Checked(ready(&computer, vec![current.clone()])));
    assert_eq!(
        Identity::from_session(&harness.picker.selected_session().unwrap().1),
        Identity::from_session(&current)
    );
    harness.press(&["enter"]);
    assert_eq!(harness.launched()[0].session, Some(current));
}

#[test]
fn session_history_collapses_by_default_and_keyboard_and_click_toggle_without_saving() {
    let computer = worker("box", "Laptop");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(
            &computer,
            vec![session("$1", "old-alpha"), session("$2", "old-beta")],
        )],
    );
    harness
        .picker
        .update(Message::Checked(ready(&computer, vec![])));
    harness.select_history("box");
    let catalog = harness.picker.continuity.catalog.clone();
    let state = harness.picker.state.clone();
    let collapsed = harness.rendered(160, 40);
    assert!(collapsed.contains("Session history (2)"), "{collapsed}");
    assert!(
        !collapsed.contains("old-alpha") && !collapsed.contains("old-beta"),
        "{collapsed}"
    );
    harness.press(&["enter"]);
    let expanded = harness.rendered(160, 40);
    assert!(
        expanded.contains("old-alpha") && expanded.contains("old-beta"),
        "{expanded}"
    );
    harness.press(&["enter"]);
    assert!(!harness.rendered(160, 40).contains("old-alpha"));
    for expanded in [true, false] {
        harness.buffer(160, 40);
        let area = harness.picker.list_area;
        let y = harness.picker.cursor.unwrap() - harness.picker.list_state.offset();
        let command = harness.picker.mouse(wheel(
            MouseEventKind::Down(event::MouseButton::Left),
            area.x,
            area.y + y as u16,
        ));
        harness.drive(command);
        let view = harness.rendered(160, 40);
        assert_eq!(view.contains("old-alpha"), expanded, "{view}");
        assert_eq!(view.contains("old-beta"), expanded, "{view}");
    }
    assert_eq!(harness.picker.continuity.catalog, catalog);
    assert_eq!(harness.picker.state, state);
    assert!(harness.effects.borrow().states.is_empty());
    assert!(harness.launched().is_empty());
    harness.press(&["enter"]);
    let mut reopened = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![])],
        state,
    );
    reopened.picker.continuity.catalog = catalog;
    reopened.picker.rebuild();
    reopened.select_history("box");
    let view = reopened.rendered(160, 40);
    assert!(
        view.contains("Session history (2)") && !view.contains("old-alpha"),
        "{view}"
    );
}

#[test]
fn session_history_filter_exposes_matches_temporarily_and_enter_opens_details() {
    let computer = worker("box", "Laptop");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(
            &computer,
            vec![
                session("$1", "needle-history"),
                session("$2", "other-history"),
            ],
        )],
    );
    harness
        .picker
        .update(Message::Checked(ready(&computer, vec![])));
    harness.select_history("box");
    harness.press(&["/", "needle-history"]);
    let view = harness.rendered(160, 40);
    assert!(
        view.contains("needle-history") && !view.contains("other-history"),
        "{view}"
    );
    assert!(!view.contains("Session history"), "{view}");
    harness.press(&["enter", "G"]);
    let view = harness.rendered(180, 40);
    assert!(view.contains("enter details"), "{view}");
    assert!(!view.contains("end session"), "{view}");
    harness.press(&["x"]);
    assert!(harness.picker.ending.is_none());
    harness.press(&["enter"]);
    let details = harness.rendered(180, 40);
    assert!(details.contains("Work: needle-history"), "{details}");
    assert!(details.contains("no saved recovery payload"), "{details}");
    assert!(
        details.contains("Cached observation; not confirmed live"),
        "{details}"
    );
    assert!(!details.contains("Cannot prove"), "{details}");
    harness.press(&["esc", "esc"]);
    let collapsed = harness.rendered(160, 40);
    assert!(collapsed.contains("Session history (2)"), "{collapsed}");
    assert!(!collapsed.contains("Cached ·"), "{collapsed}");
    assert!(harness.picker.current_row().is_none());
    let footer = collapsed.lines().last().unwrap();
    assert!(footer.contains("↑↓ select"), "{footer}");
    assert!(
        !footer.contains("enter") && !footer.contains("end session"),
        "{footer}"
    );
    assert!(
        !footer.contains("i details") && !footer.contains("space select"),
        "{footer}"
    );
    harness.press(&["enter"]);
    assert!(harness.picker.continuity.panel.is_none());
    assert!(harness.picker.creation.is_none());
    assert!(harness.launched().is_empty());
}

#[test]
fn session_history_keeps_computer_selection_across_status_moves_and_disappearance() {
    let left = worker("left", "Left");
    let right = worker("right", "Right");
    let original = session("$1", "same-name");
    let mut harness = Harness::new(
        vec![left.clone(), right.clone()],
        vec![
            ready(&left, vec![original.clone()]),
            ready(&right, vec![original.clone()]),
        ],
    );
    harness
        .picker
        .update(Message::Checked(ready(&left, vec![])));
    harness
        .picker
        .update(Message::Checked(ready(&right, vec![])));
    harness.select_history("left");
    harness.picker.update(Message::Checked(failed(
        &left,
        Status::Unreachable,
        "offline",
    )));
    harness.press(&["enter", "down", "enter"]);
    let details = harness.rendered(180, 40);
    assert!(details.contains("Computer: Left"), "{details}");
    assert!(details.contains("Work: same-name"), "{details}");
    harness.press(&["esc"]);
    harness.select_history("left");
    harness
        .picker
        .update(Message::Checked(ready(&left, vec![original.clone()])));
    assert!(harness.picker.current_row().is_none());
    harness.press(&["enter", "n"]);
    assert!(harness.picker.creation.is_none());
    assert!(harness.launched().is_empty());
    harness
        .picker
        .update(Message::Checked(ready(&left, vec![])));
    harness.press(&["enter"]);
    let collapsed = harness.rendered(180, 40);
    assert!(!collapsed.contains("Cached ·"), "{collapsed}");
    harness.press(&["enter", "down", "enter"]);
    assert!(harness.rendered(180, 40).contains("Computer: Left"));
}

#[test]
fn cached_history_selection_never_retargets_a_reused_runtime_or_another_computer() {
    let left = worker("left", "Left");
    let right = worker("right", "Right");
    let original = session("$1", "same-name");
    let mut replacement = original.clone();
    replacement.server_pid = 42;
    let mut harness = Harness::new(
        vec![left.clone(), right.clone()],
        vec![
            ready(&left, vec![original.clone()]),
            ready(&right, vec![original.clone()]),
        ],
    );
    harness
        .picker
        .update(Message::Checked(ready(&left, vec![])));
    harness.select_history("left");
    harness.press(&["enter", "down"]);
    harness
        .picker
        .update(Message::Checked(ready(&left, vec![replacement])));
    harness.press(&["enter"]);
    let details = harness.rendered(180, 40);
    assert!(details.contains("Computer: Left"), "{details}");
    assert!(details.contains("Runtime: $1 pid 1 "), "{details}");
    assert!(harness.launched().is_empty());
    harness.press(&["esc"]);
    let host = WorkspaceHost::from_worker(&left);
    harness.picker.save_continuity(Change::Forget {
        host: &host,
        id: &WorkId::Runtime(Identity::from_session(&original)),
    });
    assert!(harness.picker.current_row().is_none());
    harness.press(&["enter", "x"]);
    assert!(harness.picker.ending.is_none());
    assert!(harness.picker.creation.is_none());
    assert!(harness.launched().is_empty());
}

#[test]
fn cached_history_saved_payload_enters_recovery_review_without_restarting() {
    let mut harness = workspace_harness();
    deliver_workspace_scan(&mut harness, false);
    harness.select_history("box");
    harness.press(&["enter", "down"]);
    let browse = harness.rendered(180, 40);
    assert!(browse.contains("enter choose conversation"), "{browse}");
    assert!(!browse.contains("end session"), "{browse}");
    harness.press(&["enter", "enter"]);
    let review = harness.rendered(180, 40);
    assert!(
        review.contains("Choose conversation") && review.contains("Enter choose conversation"),
        "{review}"
    );
    assert!(harness.launched().is_empty());
    assert!(harness.picker.workspace_ui.progress().is_none());
    harness.press(&["esc"]);
    assert!(harness.launched().is_empty());
}

#[test]
fn cached_observation_enter_opens_details_while_resume_keeps_owned_terminal_refocus() {
    let _environment = crate::test_support::env_read();
    let mut harness = terminal_harness(&["/bin/cat"]);
    harness.picker.terminal_focused = false;
    let active = harness.picker.active.as_ref().unwrap();
    let computer = active.worker.clone();
    let live = active.session.clone().unwrap();
    let started = active.started;
    harness
        .picker
        .update(Message::Checked(ready(&computer, vec![])));
    harness.select_history(&computer.key);
    harness.press(&["enter", "down"]);
    let browse = harness.rendered(80, 24);
    assert!(browse.contains("enter details"), "{browse}");
    assert!(!browse.contains("end session"), "{browse}");
    harness.press(&["enter"]);
    let details = harness.rendered(120, 40);
    assert!(
        details.contains(&format!("Work: {}", live.name)),
        "{details}"
    );
    assert!(!harness.picker.terminal_focused);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    harness.press(&["k", "esc", "w", "enter"]);
    assert!(harness.picker.terminal_focused);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_empty_resume_has_no_selection_actions() {
    let computer = worker("local", "Laptop");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![session("$3", "project")])],
    );
    harness.press(&["w"]);
    let empty = harness.rendered(80, 24);
    for text in ["Esc back", "c include completed"] {
        assert!(empty.contains(text), "{empty}");
    }
    for text in ["Enter ", "i details", "x stop", "f forget"] {
        assert!(!empty.contains(text), "{empty}");
    }
    harness.press(&["enter", "x", "f"]);
    assert!(harness.launched().is_empty());
    assert!(harness.picker.workspace_ui.panel.is_none());
    assert!(harness.rendered(80, 24).contains("No work to resume"));
}

#[test]
fn continuity_observation_actions_follow_live_and_cached_availability() {
    let computer = worker("local", "Laptop");
    let live = session("$3", "project");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![live.clone()])],
    );
    harness.press(&["i", "k", "esc", "w"]);
    let running = harness.rendered(80, 24);
    assert!(running.contains("Enter attach"), "{running}");
    assert!(running.contains("Esc back"), "{running}");
    for text in [
        "x stop",
        "f forget",
        "choose conversation",
        "resume conversation(s)",
    ] {
        assert!(!running.contains(text), "{running}");
    }
    harness.press(&["x", "f", "enter"]);
    assert_eq!(harness.launched()[0].session, Some(live));
    refresh_failure(&mut harness, &computer);
    harness.press(&["w"]);
    let cached = harness.rendered(80, 24);
    assert!(cached.contains("Enter details"), "{cached}");
    assert!(cached.contains("r refresh"), "{cached}");
    for text in [
        "Enter attach",
        "x stop",
        "f forget",
        "choose conversation",
        "resume conversation(s)",
    ] {
        assert!(!cached.contains(text), "{cached}");
    }
    harness.press(&["enter"]);
    assert!(harness.rendered(80, 24).contains("Work: project"));
    harness.press(&["esc"]);
    assert!(harness.rendered(80, 24).contains("Resume work"));
    assert_eq!(harness.launched().len(), 1);
}

#[test]
fn continuity_saved_actions_match_proof_and_forget_confirmation() {
    let mut harness = workspace_harness();
    harness.press(&["w"]);
    let unknown = harness.rendered(80, 24);
    assert!(unknown.contains("Enter details"), "{unknown}");
    assert!(unknown.contains("f forget record"), "{unknown}");
    assert!(!unknown.contains("Enter choose conversation"), "{unknown}");
    assert!(!unknown.contains("x stop"), "{unknown}");
    harness.press(&["x", "enter"]);
    assert!(harness.rendered(100, 30).contains("Press r to refresh"));
    harness.press(&["esc"]);
    deliver_workspace_scan(&mut harness, false);
    let missing = harness.rendered(80, 24);
    assert!(missing.contains("Enter choose conversation"), "{missing}");
    assert!(missing.contains("Esc back"), "{missing}");
    assert!(!missing.contains("x stop"), "{missing}");
    harness.press(&["enter", "enter"]);
    assert!(
        harness
            .rendered(80, 24)
            .contains("Enter choose conversation")
    );
    harness.press(&["esc", "f"]);
    assert!(matches!(
        &harness.picker.workspace_ui.panel,
        Some(super::super::workspaces::Panel::Confirm {
            action: Action::Forget(_),
            ..
        })
    ));
    harness.press(&["esc"]);
    harness.picker.clock = Some(Instant::now() + Duration::from_secs(16));
    let expired = harness.rendered(80, 24);
    assert!(expired.contains("Enter details"), "{expired}");
    assert!(!expired.contains("Enter choose conversation"), "{expired}");
    harness.picker.entries.clear();
    let unavailable = harness.rendered(80, 24);
    assert!(unavailable.contains("f forget local copy"), "{unavailable}");
    assert!(!unavailable.contains("f forget record"), "{unavailable}");
    harness.press(&["f"]);
    assert!(
        harness
            .rendered(80, 24)
            .contains("Remove only the local copy")
    );
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_confirmed_running_saved_work_offers_stop_but_never_stops_on_enter() {
    let mut harness = workspace_harness();
    deliver_workspace_scan(&mut harness, true);
    harness.press(&["w"]);
    for width in [40, 60, 70, 80] {
        let running = harness.rendered(width, 24);
        let visible = running
            .replace('│', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for action in [
            "Enter attach",
            "x stop",
            "f forget record",
            "Esc back",
            "F2 recording",
        ] {
            assert!(visible.contains(action), "{running}");
        }
    }
    harness.press(&["x"]);
    assert!(matches!(
        &harness.picker.workspace_ui.panel,
        Some(super::super::workspaces::Panel::Confirm {
            action: Action::Stop(_),
            ..
        })
    ));
    harness.press(&["esc"]);
    assert!(matches!(
        harness
            .picker
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Some(Command::OpenWorkspace { .. })
    ));
    assert!(harness.launched().is_empty());
}

#[test]
fn cached_saved_work_without_recovery_proof_opens_details_and_returns_to_browse() {
    let mut harness = workspace_harness();
    harness.select_history("box");
    harness.press(&["enter", "down"]);
    let browse = harness.rendered(120, 40);
    assert!(browse.contains("enter details"), "{browse}");
    assert!(!browse.contains("enter choose conversation"), "{browse}");
    harness.press(&["enter"]);
    let details = harness.rendered(120, 40);
    assert!(details.contains("Work: work"), "{details}");
    assert!(details.contains("Press r to refresh"), "{details}");
    harness.press(&["esc"]);
    let browse = harness.rendered(120, 40);
    assert!(browse.contains("enter details"), "{browse}");
    assert!(!browse.contains("Resume work"), "{browse}");
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_orphaned_workspace_metadata_cannot_offer_record_operations() {
    let mut harness = workspace_harness();
    deliver_workspace_scan(&mut harness, true);
    harness.picker.state.workspaces.clear();
    harness.press(&["w"]);
    let resume = harness.rendered(80, 24);
    assert!(resume.contains("Enter details"), "{resume}");
    for text in [
        "Enter attach",
        "choose conversation",
        "resume conversation(s)",
        "x stop",
        "f forget",
    ] {
        assert!(!resume.contains(text), "{resume}");
    }
    harness.press(&["x", "f", "enter"]);
    let details = harness.rendered(120, 40);
    assert!(details.contains("no saved recovery payload"), "{details}");
    assert!(harness.picker.workspace_ui.panel.is_none());
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_attach_rechecks_config_without_reading_it_for_action_hints() {
    let dir = crate::test_support::TempDir::new();
    let config = dir.path().join("cli.json").to_str().unwrap().to_owned();
    std::fs::write(&config, b"{\"hosts\":{},\"ignore\":[]}").unwrap();
    let computer = worker("box", "box");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![session("$3", "project")])],
    );
    harness.picker.continuity.options = Some(crate::options::Options {
        config_path: config.clone(),
        ..Default::default()
    });
    harness.press(&["i", "k", "esc", "w"]);
    std::fs::write(&config, b"{\"hosts\":{},\"ignore\":[\"box\"]}").unwrap();
    let resume = harness.rendered(80, 24);
    assert!(resume.contains("Enter attach"), "{resume}");
    assert!(
        harness
            .picker
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_none()
    );
    assert!(harness.rendered(80, 24).contains("configuration changed"));
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_unrecorded_omp_uses_only_known_origin_profile_and_saved_active_directory() {
    for mode in ["OMP", "Resume OMP…"] {
        let computer = worker("box", "box");
        let mut saved = saved_workspace_fixture();
        saved.record.windows[0].panes[0].active = false;
        saved.record.windows[0].panes.push(crate::workspaces::Pane {
            id: "%3".into(),
            directory: "/projects/saved active".into(),
            active: true,
            omp: None,
        });
        let mut harness = Harness::with_state(
            vec![computer.clone()],
            vec![ready(&computer, vec![])],
            State {
                remember_workspaces: true,
                workspaces: vec![saved.clone()],
                ..Default::default()
            },
        );
        deliver_workspace_scan(&mut harness, false);
        harness.picker.save_continuity(Change::Origin {
            host: &saved.host,
            runtime: &saved.record.session,
            origin: &crate::continuity::Origin {
                mode: mode.into(),
                profile: "history".into(),
                directory: "/not/the/saved/directory".into(),
                submitted: NOW,
            },
        });
        harness.press(&["w"]);
        let rows = harness.rendered(110, 30);
        assert!(rows.contains("OMP conversation not recorded"), "{rows}");
        assert!(rows.contains("Enter choose conversation"), "{rows}");
        harness.press(&["enter"]);
        let profile = harness.rendered(110, 30);
        assert!(profile.contains("default): history"), "{profile}");
        assert!(profile.contains("/projects/saved active"), "{profile}");
        assert!(!profile.contains("/not/the/saved/directory"), "{profile}");
        harness.press(&["enter"]);
        assert!(harness.picker.workspace_ui.progress().is_none());
        let Some(Command::Workspace {
            worker,
            action:
                Action::ChooseOmp {
                    record,
                    pane_id,
                    profile,
                },
            ..
        }) = harness
            .picker
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        else {
            panic!("explicitly confirmed chooser");
        };
        assert_eq!(worker, computer);
        assert_eq!(record, saved.record);
        assert_eq!(pane_id, "%3");
        assert_eq!(profile, "history");
    }
}

#[test]
fn continuity_missing_identity_does_not_inherit_launcher_defaults_and_can_cancel() {
    for program in ["omp", "", "zsh"] {
        let mut harness = workspace_harness();
        deliver_workspace_scan(&mut harness, false);
        harness.picker.continuity.catalog.work[0].program = program.into();
        harness.picker.state.launcher = Some(crate::launcher::Launcher {
            mode: crate::launcher::LaunchMode::Omp,
            profile: "unrelated-default".into(),
            command: String::new(),
        });
        harness.press(&["w"]);
        let rows = harness.rendered(110, 30);
        assert!(
            rows.contains(if program == "omp" {
                "OMP conversation not recorded"
            } else {
                "Shell-only record; conversations not recorded"
            }),
            "{rows}"
        );
        harness.press(&["enter"]);
        assert!(matches!(
            &harness.picker.workspace_ui.panel,
            Some(super::super::workspaces::Panel::ChooseProfile { text, .. }) if text.is_empty()
        ));
        harness.press(&["esc"]);
        assert!(harness.picker.workspace_ui.panel.is_none());
        assert!(harness.picker.workspace_ui.progress().is_none());
        harness.press(&["enter", "history", "enter"]);
        assert!(matches!(
            &harness.picker.workspace_ui.panel,
            Some(super::super::workspaces::Panel::Confirm {
                action: Action::ChooseOmp { profile, .. }, ..
            }) if profile == "history"
        ));
        harness.press(&["esc"]);
        assert!(harness.picker.workspace_ui.panel.is_none());
        assert!(harness.picker.workspace_ui.progress().is_none());
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn continuity_chooser_rejects_invalid_profile_and_accepts_pasted_profile() {
    let mut harness = workspace_harness();
    deliver_workspace_scan(&mut harness, false);
    harness.press(&["w", "enter", "Bad", "enter"]);
    assert!(matches!(
        harness.picker.workspace_ui.panel,
        Some(super::super::workspaces::Panel::ChooseProfile { .. })
    ));
    assert!(harness.rendered(110, 30).contains("OMP profile must"));
    harness.press(&["backspace", "backspace", "backspace"]);
    harness.picker.workspace_paste("research");
    harness.press(&["enter"]);
    let Some(Command::Workspace {
        action: Action::ChooseOmp { profile, .. },
        ..
    }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
    else {
        panic!("valid edited profile should launch only after confirmation");
    };
    assert_eq!(profile, "research");
}

#[test]
fn continuity_chooser_confirmation_rechecks_stale_offline_changed_record_and_route() {
    for guard in 0..4 {
        let mut harness = workspace_harness();
        deliver_workspace_scan(&mut harness, false);
        harness.press(&["w", "enter", "enter"]);
        match guard {
            0 => harness.picker.clock = Some(Instant::now() + Duration::from_secs(30)),
            1 => harness.picker.entries.clear(),
            2 => harness.picker.state.workspaces[0].record.updated += 1,
            _ => harness.picker.entries[0].worker.destination = Some("other@box".into()),
        }
        assert!(
            harness
                .picker
                .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                .is_none()
        );
        assert!(harness.picker.workspace_ui.progress().is_none());
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn continuity_recovery_modal_preserves_lines_and_cancels_without_starting() {
    let mut harness = workspace_harness();
    deliver_workspace_scan(&mut harness, false);
    harness.press(&["w", "l"]);
    for (width, height) in [(220, 50), (80, 24), (40, 16)] {
        let view = harness.rendered(width, height);
        assert!(view.contains("Enter restore shells"), "{view}");
        assert!(view.contains("Esc cancel"), "{view}");
        assert!(!view.contains("\\n"), "{view}");
        let lines: Vec<_> = view.lines().collect();
        let top = lines
            .iter()
            .position(|line| line.contains("╭ Restore shell layout "))
            .unwrap();
        assert!(top > 0 && top < lines.len() - 1, "{view}");
        let left = lines[top].chars().position(|ch| ch == '╭').unwrap();
        assert!(left > 0, "{view}");
        harness
            .picker
            .key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        harness.rendered(width, height);
        harness
            .picker
            .key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    }
    harness.press(&["esc"]);
    assert!(harness.picker.workspace_ui.panel.is_none());
    assert!(harness.picker.workspace_ui.progress().is_none());
    assert!(harness.rendered(80, 24).contains("Resume work"));
    assert!(harness.launched().is_empty());
}

#[test]
fn continuity_recorded_conversations_keep_exact_restart_and_no_shell_layout_shortcut() {
    let computer = worker("box", "box");
    let mut saved = saved_workspace_fixture();
    saved.record.windows[0].panes[0].omp = Some(crate::workspaces::Omp {
        session_id: "specific-conversation".into(),
        session_file: "/history/specific.jsonl".into(),
        profile: "captured".into(),
        cwd: "/projects/exact".into(),
    });
    saved.record.windows[0].panes[0].active = false;
    saved.record.windows[0].panes.push(crate::workspaces::Pane {
        id: "%4".into(),
        directory: "/projects/unrecorded".into(),
        active: true,
        omp: None,
    });
    let mut harness = Harness::with_state(
        vec![computer.clone()],
        vec![ready(&computer, vec![])],
        State {
            remember_workspaces: true,
            workspaces: vec![saved.clone()],
            ..Default::default()
        },
    );
    deliver_workspace_scan(&mut harness, false);
    harness.press(&["w"]);
    let rows = harness.rendered(110, 30);
    assert!(rows.contains("Conversations recorded"), "{rows}");
    assert!(rows.contains("Enter resume conversation(s)"), "{rows}");
    assert!(!rows.contains("choose conversation"), "{rows}");
    assert!(!rows.contains("l restore shell layout"), "{rows}");
    harness.press(&["l"]);
    assert!(harness.picker.workspace_ui.panel.is_none());
    harness.press(&["enter"]);
    let review = harness.rendered(110, 30);
    assert!(review.contains("specific-conversation"), "{review}");
    assert!(review.contains("/history/specific.jsonl"), "{review}");
    assert!(review.contains("Profile: captured"), "{review}");
    assert!(harness.picker.workspace_ui.progress().is_none());
    let Some(Command::Workspace {
        action: Action::Restart(record),
        ..
    }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("exact recorded conversations must remain exact");
    };
    assert_eq!(record, saved.record);
}

#[test]
fn continuity_chooser_result_opens_only_returned_exact_runtime() {
    let mut harness = workspace_harness();
    deliver_workspace_scan(&mut harness, false);
    harness.press(&["w", "enter", "enter"]);
    let Some(Command::Workspace {
        epoch,
        worker,
        action,
        ..
    }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
    else {
        panic!("confirmed chooser");
    };
    assert!(matches!(action, Action::ChooseOmp { .. }));
    let mut record = saved_workspace_fixture().record;
    record.lineage = Some(Box::new(crate::workspaces::Lineage {
        previous: record.session.clone(),
        restored_at: NOW + 1,
    }));
    record.session = Identity::from_session(&session("$12", "work"));
    record.updated += 1;
    let restored = record.session.clone();
    let Some(Command::OpenWorkspace { identity, .. }) = harness.picker.update(Message::Workspace {
        epoch,
        worker,
        action,
        result: Ok(Reply {
            snapshot: Snapshot {
                records: vec![record],
                live: vec![restored.clone()],
                recording: true,
                pending_restarts: vec![],
            },
            restored: Some(restored.clone()),
            recorder_path: None,
            detail: "Opened OMP conversation chooser".into(),
        }),
    }) else {
        panic!("chooser must attach its returned exact runtime");
    };
    assert_eq!(identity, restored);
    assert!(harness.launched().is_empty());
}
