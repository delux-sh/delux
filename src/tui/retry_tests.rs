use super::*;

fn scan_keys(command: &Command) -> Vec<&str> {
    let Command::Scan { workers, .. } = command else {
        panic!("expected inventory scan")
    };
    workers.iter().map(|worker| worker.key.as_str()).collect()
}

#[test]
fn transient_used_computers_retry_after_5_30_120_seconds_without_duplicate_requests() {
    for (status, detail) in [
        (
            Status::Unreachable,
            "kex_exchange_identification: read: Connection reset by peer",
        ),
        (Status::Unreachable, "Connection timed out"),
        (Status::ProbeFailed, "Probe timed out after 12s"),
    ] {
        let worker = remote("box", "Box", "me@box");
        let inventory = failed(&worker, status, detail);
        let mut harness = Harness::new(vec![worker.clone()], vec![inventory.clone()]);
        let mut now = Instant::now();
        harness.picker.clock = Some(now);
        // Reset the fixture's initial wall-clock deadline for deterministic ticks.
        harness.picker.probe_policy = super::super::retry::ProbePolicy::default();
        harness.picker.record_probe_result(&inventory);
        for delay in [5, 30, 120, 120] {
            assert!(
                harness
                    .picker
                    .probe_tick(now + Duration::from_secs(delay - 1))
                    .is_none()
            );
            now += Duration::from_secs(delay);
            harness.picker.clock = Some(now);
            let command = harness.picker.probe_tick(now).expect("due retry");
            assert_eq!(scan_keys(&command), ["box"]);
            assert!(
                harness
                    .picker
                    .probe_tick(now + Duration::from_secs(500))
                    .is_none()
            );
            harness.drive(Some(command));
        }
        harness.picker.record_probe_result(&ready(&worker, vec![]));
        assert!(
            harness
                .picker
                .probe_tick(now + Duration::from_secs(500))
                .is_none()
        );
        harness.picker.record_probe_result(&inventory);
        harness.picker.quit();
        assert!(
            harness
                .picker
                .probe_tick(now + Duration::from_secs(500))
                .is_none()
        );
    }
}

#[test]
fn nontransient_failures_wait_for_explicit_refresh_or_open() {
    for (status, detail) in [
        (
            Status::AuthRequired,
            "Permission denied; Connection timed out",
        ),
        (
            Status::HostTrust,
            "Host key verification failed; Connection reset",
        ),
        (Status::MissingTmux, "tmux missing"),
        (Status::MissingTools, "base64 missing"),
        (Status::ProbeFailed, "Invalid inventory"),
        (Status::Unreachable, "Connection refused"),
    ] {
        let worker = remote("box", "Box", "me@box");
        let mut harness = Harness::new(vec![worker.clone()], vec![failed(&worker, status, detail)]);
        assert!(
            harness
                .picker
                .probe_tick(Instant::now() + Duration::from_secs(600))
                .is_none()
        );
        harness.picker.selection = Selection::Computer(worker.key.clone());
        harness.picker.rebuild();
        let command = harness.picker.activate();
        if matches!(status, Status::AuthRequired | Status::HostTrust) {
            assert!(
                harness
                    .picker
                    .input
                    .as_ref()
                    .is_some_and(|input| input.connect)
            );
            assert!(command.is_none());
            harness.picker.input = None;
        } else {
            let command = command.expect("explicit open retries once");
            assert_eq!(scan_keys(&command), ["box"]);
            harness.drive(Some(command));
        }
        let command = harness.picker.refresh_computers();
        let Command::Discover { generation, .. } = command else {
            panic!()
        };
        let scan = harness
            .picker
            .update(Message::Discovered {
                generation,
                result: Ok(discovery(vec![worker], String::new())),
            })
            .expect("explicit refresh retries failed visible computer");
        assert_eq!(scan_keys(&scan), ["box"]);
    }
}

#[test]
fn unfamiliar_discovery_and_filtering_do_not_probe_or_mark_used() {
    let worker = remote("unknown", "Unfamiliar", "unknown");
    let mut harness = Harness::with_state(
        vec![worker.clone()],
        vec![ready(&worker, vec![session("$1", "work")])],
        State::default(),
    );
    assert_eq!(harness.picker.entries[0].status(), Status::NotChecked);
    assert!(!harness.picker.computer_used(&worker));
    harness.picker.filter = "Unfamiliar".into();
    harness.picker.rebuild();
    assert!(
        harness
            .picker
            .rows
            .iter()
            .any(|row| row.kind == RowKind::Computer)
    );
    assert!(
        harness
            .picker
            .probe_tick(Instant::now() + Duration::from_secs(600))
            .is_none()
    );
    harness.picker.selection = Selection::Computer(worker.key.clone());
    harness.picker.rebuild();
    let command = harness.picker.activate().expect("explicit open probes");
    assert_eq!(scan_keys(&command), ["unknown"]);
    harness.drive(Some(command));
    assert_eq!(harness.picker.entries[0].status(), Status::Ready);
    assert!(!harness.picker.computer_used(&worker));
    harness
        .picker
        .record_probe_result(&failed(&worker, Status::Unreachable, "Connection reset"));
    assert!(
        harness
            .picker
            .probe_tick(Instant::now() + Duration::from_secs(600))
            .is_none()
    );
}

#[test]
fn explicit_refresh_checks_only_visible_nonhidden_computers() {
    let used = remote("used", "Used", "used");
    let other = remote("other", "Other", "other");
    let hidden = remote("hidden", "Hidden", "hidden");
    let mut state = State::default();
    state
        .apply(StateChange::UseComputer(
            &crate::state::WorkspaceHost::from_worker(&used),
        ))
        .unwrap();
    state
        .apply(StateChange::HideComputer(
            &crate::state::WorkspaceHost::from_worker(&hidden),
        ))
        .unwrap();
    let mut harness = Harness::with_state(
        vec![used.clone(), other.clone(), hidden.clone()],
        vec![failed(&used, Status::Unreachable, "Connection reset")],
        state,
    );
    let command = harness.picker.refresh_computers();
    let Command::Discover { generation, .. } = command else {
        panic!()
    };
    let command = harness
        .picker
        .update(Message::Discovered {
            generation,
            result: Ok(discovery(vec![used, other.clone(), hidden], String::new())),
        })
        .unwrap();
    assert_eq!(scan_keys(&command), ["used"]);
    harness.drive(Some(command));
    harness.picker.filter = "Other".into();
    harness.picker.rebuild();
    let command = harness.picker.refresh_computers();
    let Command::Discover { generation, .. } = command else {
        panic!()
    };
    let command = harness
        .picker
        .update(Message::Discovered {
            generation,
            result: Ok(discovery(
                vec![remote("used", "Used", "used"), other],
                String::new(),
            )),
        })
        .unwrap();
    assert_eq!(scan_keys(&command), ["other"]);
}

#[test]
fn visible_refresh_does_not_probe_a_replaced_destination() {
    let worker = remote("box", "Box", "alice@box");
    let mut harness = Harness::new(vec![worker.clone()], vec![ready(&worker, vec![])]);
    let Command::Discover { generation, .. } = harness.picker.refresh_computers() else {
        panic!()
    };
    let replacement = remote("box", "Box", "bob@box");
    assert!(
        harness
            .picker
            .update(Message::Discovered {
                generation,
                result: Ok(discovery(vec![replacement.clone()], String::new())),
            })
            .is_none()
    );
    assert_eq!(harness.picker.entries[0].status(), Status::NotChecked);
    assert!(!harness.picker.computer_used(&replacement));
    assert!(harness.picker.pending.is_empty());
}

#[test]
fn failed_discovery_does_not_replay_an_explicit_probe_request() {
    let worker = remote("other", "Other", "other");
    let mut harness = Harness::with_state(vec![worker.clone()], vec![], State::default());
    let Command::Discover { generation, .. } = harness.picker.refresh_restored_computer(&worker)
    else {
        panic!()
    };
    harness.picker.update(Message::Discovered {
        generation,
        result: Err("discovery unavailable".into()),
    });
    let Command::Discover { generation, .. } = harness.picker.rescan(false) else {
        panic!()
    };
    assert!(
        harness
            .picker
            .update(Message::Discovered {
                generation,
                result: Ok(discovery(vec![worker.clone()], String::new())),
            })
            .is_none()
    );
    assert_eq!(harness.picker.entries[0].status(), Status::ProbeFailed);
    harness.press(&["/", "other", "enter"]);
    assert_eq!(
        scan_keys(
            &harness
                .picker
                .activate()
                .expect("explicit open still probes")
        ),
        ["other"]
    );
}

#[test]
fn failed_refresh_does_not_constrain_a_later_initial_probe() {
    let mut harness = Harness::with_state(vec![], vec![], State::default());
    let Command::Discover { generation, .. } = harness.picker.refresh_computers() else {
        panic!()
    };
    harness.picker.update(Message::Discovered {
        generation,
        result: Err("discovery unavailable".into()),
    });
    let Command::Discover { generation, .. } = harness.picker.rescan(false) else {
        panic!()
    };
    let worker = remote("configured", "Configured", "configured");
    let config = crate::workers::Config {
        hosts: [(worker.key.clone(), "configured".into())].into(),
        ..Default::default()
    };
    let mut report = discovery(vec![worker], String::new());
    report.scope =
        crate::workers::DiscoveryScope::new(&config, &crate::options::Options::default()).unwrap();
    let command = harness
        .picker
        .update(Message::Discovered {
            generation,
            result: Ok(report),
        })
        .expect("configured computer still receives its initial probe");
    assert_eq!(scan_keys(&command), ["configured"]);
}

#[test]
fn hiding_cancels_inflight_checks_and_discards_late_results_without_losing_other_requests() {
    let a = remote("a", "A", "a");
    let b = remote("b", "B", "b");
    let mut harness = Harness::new(
        vec![a.clone(), b.clone()],
        vec![ready(&a, vec![]), ready(&b, vec![])],
    );
    let command = harness
        .picker
        .retry_computers(vec![a.clone(), b.clone()])
        .unwrap();
    let Command::Scan {
        generation, cancel, ..
    } = command
    else {
        panic!()
    };
    harness.picker.persist_state(StateChange::HideComputer(
        &crate::state::WorkspaceHost::from_worker(&a),
    ));
    harness.picker.forget_computer_requests(&a);
    harness.picker.rebuild();
    assert!(cancel.is_cancelled());
    harness.picker.update(Message::Inventory {
        generation,
        inventory: Some(ready(&a, vec![session("$1", "late")])),
    });
    assert!(
        !harness
            .picker
            .entries
            .iter()
            .any(|entry| entry.worker.key == a.key)
    );
    assert!(!harness.picker.can_probe(&a));
    let command = harness.picker.probe_tick(Instant::now()).unwrap();
    assert_eq!(scan_keys(&command), ["b"]);
    harness.drive(Some(command));
    assert!(
        harness
            .picker
            .probe_tick(Instant::now() + Duration::from_secs(600))
            .is_none()
    );
}

#[test]
fn hiding_during_discovery_preserves_new_computers_and_unrelated_probes() {
    let hidden = remote("hidden", "Hidden", "hidden");
    let kept = remote("kept", "Kept", "kept");
    let added = remote("added", "Added", "added");
    let mut harness = Harness::new(
        vec![hidden.clone(), kept.clone()],
        vec![ready(&hidden, vec![]), ready(&kept, vec![])],
    );
    let interrupted = harness
        .picker
        .retry_computers(vec![hidden.clone()])
        .unwrap();
    let Command::Scan { cancel, .. } = interrupted else {
        panic!()
    };
    let Command::Discover {
        generation,
        cancel: discovery_cancel,
    } = harness.picker.rescan(false)
    else {
        panic!()
    };
    assert!(cancel.is_cancelled());
    harness.picker.select_added = added.destination.clone();
    harness.picker.selection = Selection::Computer(hidden.key.clone());
    harness.picker.rebuild();
    harness.press(&["h"]);
    assert!(!discovery_cancel.is_cancelled());
    let command = harness
        .picker
        .update(Message::Discovered {
            generation,
            result: Ok(discovery(
                vec![hidden.clone(), kept.clone(), added.clone()],
                String::new(),
            )),
        })
        .expect("discovery survives hiding");
    assert_eq!(scan_keys(&command), ["kept", "added"]);
    assert_eq!(harness.picker.selection, Selection::Computer(added.key));
    assert!(!harness.picker.can_probe(&hidden));
    assert!(harness.picker.computer_used(&kept));
}

#[test]
fn hiding_an_unrelated_computer_does_not_cancel_inventory() {
    let hidden = remote("hidden", "Hidden", "hidden");
    let kept = remote("kept", "Kept", "kept");
    let mut harness = Harness::new(
        vec![hidden.clone(), kept.clone()],
        vec![ready(&hidden, vec![]), ready(&kept, vec![])],
    );
    let command = harness.picker.retry_computers(vec![kept]).unwrap();
    let Command::Scan {
        cancel, generation, ..
    } = &command
    else {
        panic!()
    };
    harness.picker.selection = Selection::Computer(hidden.key);
    harness.picker.rebuild();
    harness.press(&["h"]);
    assert!(!cancel.is_cancelled());
    assert_eq!(harness.picker.generation, *generation);
    harness.drive(Some(command));
    assert!(!harness.picker.scanning);
    assert_eq!(harness.picker.entries[0].status(), Status::Ready);
}

#[test]
fn cancelled_transient_retry_survives_automatic_rediscovery() {
    let worker = remote("box", "Box", "box");
    let mut harness = Harness::new(
        vec![worker.clone()],
        vec![failed(&worker, Status::Unreachable, "Connection reset")],
    );
    let now = Instant::now() + Duration::from_secs(600);
    let Command::Scan { cancel, .. } = harness.picker.probe_tick(now).unwrap() else {
        panic!()
    };
    let Command::Discover { generation, .. } = harness.picker.rescan(false) else {
        panic!()
    };
    assert!(cancel.is_cancelled());
    assert!(
        harness
            .picker
            .update(Message::Discovered {
                generation,
                result: Ok(discovery(vec![worker], String::new())),
            })
            .is_none()
    );
    let command = harness
        .picker
        .probe_tick(now)
        .expect("interrupted retry resumes");
    assert_eq!(scan_keys(&command), ["box"]);
    harness.picker.update(Message::Inventory {
        generation,
        inventory: None,
    });
    assert_eq!(harness.picker.entries[0].status(), Status::ProbeFailed);
    assert!(
        harness
            .picker
            .probe_tick(now + Duration::from_secs(600))
            .is_none()
    );
}

#[test]
fn interrupted_unfamiliar_check_becomes_openable_after_targeted_restore() {
    let unknown = remote("unknown", "Unknown", "unknown");
    let restored = remote("restored", "Restored", "restored");
    let mut harness = Harness::with_state(
        vec![unknown.clone(), restored.clone()],
        vec![],
        State::default(),
    );
    let Command::Scan { cancel, .. } = harness.picker.activate().unwrap() else {
        panic!()
    };
    let Command::Discover { generation, .. } = harness.picker.refresh_restored_computer(&restored)
    else {
        panic!()
    };
    assert!(cancel.is_cancelled());
    let command = harness
        .picker
        .update(Message::Discovered {
            generation,
            result: Ok(discovery(vec![unknown.clone(), restored], String::new())),
        })
        .unwrap();
    assert_eq!(scan_keys(&command), ["restored"]);
    assert_eq!(
        harness
            .picker
            .entries
            .iter()
            .find(|entry| entry.worker == unknown)
            .unwrap()
            .status(),
        Status::NotChecked
    );
    harness.drive(Some(command));
    harness.picker.selection = Selection::Computer(unknown.key);
    harness.picker.rebuild();
    let command = harness
        .picker
        .activate()
        .expect("interrupted check remains openable");
    assert_eq!(scan_keys(&command), ["unknown"]);
}

#[test]
fn restore_checks_one_target_and_respects_current_config_exclusions() {
    let restored = remote("restored", "Restored", "restored");
    let unrelated = remote("unrelated", "Unrelated", "unrelated");
    let mut state = State::default();
    state
        .apply(StateChange::UseComputer(
            &crate::state::WorkspaceHost::from_worker(&unrelated),
        ))
        .unwrap();
    let mut harness = Harness::with_state(
        vec![restored.clone(), unrelated.clone()],
        vec![ready(&unrelated, vec![])],
        state,
    );
    let command = harness.picker.refresh_restored_computer(&restored);
    let Command::Discover { generation, .. } = command else {
        panic!()
    };
    let command = harness
        .picker
        .update(Message::Discovered {
            generation,
            result: Ok(discovery(
                vec![restored.clone(), unrelated.clone()],
                String::new(),
            )),
        })
        .unwrap();
    assert_eq!(scan_keys(&command), ["restored"]);
    harness.drive(Some(command));
    let command = harness.picker.refresh_restored_computer(&restored);
    let Command::Discover { generation, .. } = command else {
        panic!()
    };
    let config = crate::workers::Config {
        ignore: vec![restored.key.clone()],
        ..Default::default()
    };
    let mut report = discovery(vec![restored, unrelated], String::new());
    report.scope =
        crate::workers::DiscoveryScope::new(&config, &crate::options::Options::default()).unwrap();
    assert!(
        harness
            .picker
            .update(Message::Discovered {
                generation,
                result: Ok(report)
            })
            .is_none()
    );
    assert!(harness.picker.pending.is_empty());
}

#[test]
fn configured_computer_is_used_but_changed_route_does_not_inherit_retry() {
    let worker = remote("box", "Box", "box");
    let mut harness = Harness::with_state(vec![], vec![], State::default());
    let command = harness.picker.rescan(false);
    let Command::Discover { generation, .. } = command else {
        panic!()
    };
    let config = crate::workers::Config {
        hosts: [("box".into(), "box".into())].into(),
        ..Default::default()
    };
    let mut report = discovery(vec![worker.clone()], String::new());
    report.scope =
        crate::workers::DiscoveryScope::new(&config, &crate::options::Options::default()).unwrap();
    let command = harness
        .picker
        .update(Message::Discovered {
            generation,
            result: Ok(report),
        })
        .unwrap();
    assert_eq!(scan_keys(&command), ["box"]);
    assert!(harness.picker.computer_used(&worker));
    harness.drive(Some(command));
    harness
        .picker
        .record_probe_result(&failed(&worker, Status::Unreachable, "Connection reset"));
    let changed = remote("box", "Box", "different@box");
    assert!(!harness.picker.computer_used(&changed));
    let Command::Discover { generation, .. } = harness.picker.rescan(false) else {
        panic!()
    };
    assert!(
        harness
            .picker
            .update(Message::Discovered {
                generation,
                result: Ok(discovery(vec![changed.clone()], String::new())),
            })
            .is_none()
    );
    assert!(
        harness
            .picker
            .probe_tick(Instant::now() + Duration::from_secs(600))
            .is_none()
    );
}
