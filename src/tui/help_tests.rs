use super::*;
use ratatui::crossterm::event::KeyEventKind;

fn key(harness: &mut Harness, code: KeyCode) {
    assert!(
        harness
            .picker
            .update(Message::Key(KeyEvent::new(code, KeyModifiers::NONE)))
            .is_none()
    );
}

fn terminal_output(harness: &mut Harness, expected: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(harness.picker.poll_terminal().is_none());
        let output = harness
            .picker
            .active
            .as_ref()
            .expect("child remains connected")
            .terminal
            .contents();
        if output.contains(expected) {
            return output;
        }
        assert!(
            Instant::now() < deadline,
            "child did not produce {expected:?}: {output}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn help_preserves_terminal_and_full_terminal_and_owns_all_input() {
    let _environment = crate::test_support::env_read();
    for expanded in [false, true] {
        let mut harness = terminal_harness(&[
            "/bin/sh",
            "-c",
            "stty -echo; printf '\\033[?1000h\\033[?1006hHELP_READY\\r\\n'; while IFS= read -r line; do printf '\\r\\nGOT<%s>\\r\\n' \"$line\"; done",
        ]);
        terminal_output(&mut harness, "HELP_READY");
        if expanded {
            key(&mut harness, KeyCode::F(6));
        }
        harness.buffer(120, 30);
        let started = harness.picker.active.as_ref().unwrap().started;
        let selection = harness.picker.selection.clone();
        let terminal_area = harness.picker.terminal_area;
        let list_area = harness.picker.list_area;
        let view_area = harness.picker.view_area;
        let setup_area = harness.picker.setup_area;
        harness.picker.update(Message::Paste("literal".into()));
        harness.press(&["?", "enter"]);
        assert!(harness.picker.help.is_none());
        key(&mut harness, KeyCode::F(1));
        let screen = harness.rendered(120, 30);
        assert!(screen.contains("Keyboard shortcuts"));
        assert!(screen.contains(if expanded {
            "Opened from: Full terminal"
        } else {
            "Opened from: Terminal"
        }));
        assert!(screen.contains("F6"));
        // Output sent before opening help must still be read while help owns input.
        terminal_output(&mut harness, "GOT<literal?>");
        for code in [
            KeyCode::Char('q'),
            KeyCode::F(6),
            KeyCode::Char('?'),
            KeyCode::Enter,
            KeyCode::BackTab,
        ] {
            key(&mut harness, code);
        }
        assert!(
            harness
                .picker
                .key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
                .is_none()
        );
        assert!(
            harness
                .picker
                .update(Message::Paste("BLOCKED\n".into()))
                .is_none()
        );
        for area in [
            terminal_area,
            list_area,
            view_area,
            setup_area,
            Rect::new(0, 29, 120, 1),
        ] {
            for kind in [
                MouseEventKind::ScrollDown,
                MouseEventKind::Down(event::MouseButton::Left),
            ] {
                assert!(
                    harness
                        .picker
                        .update(Message::Mouse(wheel(kind, area.x, area.y)))
                        .is_none()
                );
            }
        }
        for (width, height) in [(80, 24), (40, 12), (12, 3), (1, 1), (0, 0)] {
            harness.buffer(width, height);
            assert_eq!(harness.picker.terminal_area, terminal_area);
            assert_eq!(harness.picker.selection, selection);
            assert!(harness.picker.terminal_focused);
            assert_eq!(harness.picker.terminal_expanded, expanded);
        }
        assert!(!harness.picker.quit);
        assert!(harness.picker.help.is_some());
        key(&mut harness, KeyCode::Esc);
        harness.buffer(120, 30);
        harness.picker.update(Message::Paste("after?\n".into()));
        let output = terminal_output(&mut harness, "GOT<after?>");
        assert!(!output.contains("BLOCKED"), "{output}");
        assert!(!output.contains("GOT<q"), "{output}");
        assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
        assert_eq!(harness.picker.selection, selection);
        assert_eq!(harness.picker.terminal_area, terminal_area);
        assert_eq!(harness.picker.terminal_expanded, expanded);
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn help_preserves_creation_fields_and_focus_until_explicit_submission() {
    let mut harness = terminal_harness(&["/bin/cat"]);
    let started = harness.picker.active.as_ref().unwrap().started;
    key(&mut harness, KeyCode::BackTab);
    harness.press(&["n", "work?", "enter"]);
    harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    harness.picker.update(Message::Paste("/tmp/start".into()));
    let before = harness.rendered(120, 30);
    let selection = harness.picker.selection.clone();
    key(&mut harness, KeyCode::F(1));
    assert!(
        harness
            .rendered(120, 30)
            .contains("Opened from: New session")
    );
    harness.press(&["q", "?", "enter", "tab"]);
    key(&mut harness, KeyCode::F(6));
    harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    harness.picker.update(Message::Paste("BLOCKED\n".into()));
    harness
        .picker
        .update(Message::Mouse(wheel(MouseEventKind::ScrollDown, 0, 0)));
    key(&mut harness, KeyCode::Esc);
    assert_eq!(harness.rendered(120, 30), before);
    assert_eq!(harness.picker.selection, selection);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    harness.press(&["backspace", "?", "enter", "tab", "enter"]);
    let Some(Command::Create { request, .. }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("the unchanged form focus must allow explicit submission");
    };
    assert_eq!(request.name, "work?");
    assert_eq!(request.directory, "/tmp/star?");
}

#[test]
fn help_question_mark_is_normal_mode_only_and_text_fields_keep_it() {
    let computer = remote("box", "box", "box.example");
    let mut harness = Harness::new(
        vec![computer.clone()],
        vec![ready(&computer, vec![session("$0", "work")])],
    );
    for view in ["Browse", "Attention"] {
        harness.press(&["?"]);
        assert!(
            harness
                .rendered(100, 24)
                .contains(&format!("Opened from: {view}"))
        );
        key(&mut harness, KeyCode::F(1));
        assert!(harness.picker.help.is_none());
        harness.press(&["v"]);
    }
    harness.press(&["/", "?"]);
    assert_eq!(harness.picker.filter, "?");
    assert!(harness.picker.help.is_none());
    key(&mut harness, KeyCode::F(1));
    assert!(harness.rendered(100, 24).contains("Opened from: Filter"));
    key(&mut harness, KeyCode::Esc);
    assert!(harness.picker.filtering);
    assert_eq!(harness.picker.filter, "?");
    harness.press(&["esc", "a", "?"]);
    assert!(harness.picker.help.is_none());
    assert_eq!(harness.picker.add_input.as_deref(), Some("?"));
    key(&mut harness, KeyCode::F(1));
    harness.picker.update(Message::Paste("blocked".into()));
    key(&mut harness, KeyCode::Esc);
    assert_eq!(harness.picker.add_input.as_deref(), Some("?"));
    harness.press(&["esc", "u", "?"]);
    assert!(harness.picker.help.is_none());
    assert!(harness.picker.input.as_ref().unwrap().text.ends_with('?'));
    key(&mut harness, KeyCode::F(1));
    assert!(
        harness
            .rendered(100, 24)
            .contains("Opened from: SSH username")
    );
    key(&mut harness, KeyCode::Esc);
    harness.press(&["esc"]);
    assert!(harness.picker.persist_group(GroupChange::SetEnabled(true)));
    harness.press(&["m", "n", "?"]);
    assert!(harness.picker.help.is_none());
    assert!(harness.rendered(100, 24).contains('?'));
}

#[test]
fn help_opens_above_dialogs_without_accepting_or_cancelling_them() {
    let cases: &[(&[KeyCode], &str)] = &[
        (&[KeyCode::Char('w')], "Resume"),
        (&[KeyCode::Char('i')], "Work details"),
        (
            &[KeyCode::Char('i'), KeyCode::Char('d')],
            "Forget observation confirmation",
        ),
        (&[KeyCode::Char('d')], "Diagnostics"),
        (&[KeyCode::Char('x')], "End session confirmation"),
        (&[KeyCode::Char('R')], "Rename session"),
        (&[KeyCode::Char('m')], "Groups"),
        (&[KeyCode::Char('m'), KeyCode::Char('n')], "Group name"),
        (&[KeyCode::F(2)], "Settings"),
        (
            &[
                KeyCode::F(2),
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Enter,
            ],
            "Workspace recorder profile",
        ),
        (
            &[
                KeyCode::F(2),
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Down,
                KeyCode::Enter,
                KeyCode::Enter,
            ],
            "Workspace confirmation",
        ),
    ];
    for &(path, label) in cases {
        let computer = worker("box", "box");
        let mut harness = Harness::with_state(
            vec![computer.clone()],
            vec![ready(&computer, vec![session("$0", "work")])],
            State {
                remember_workspaces: true,
                ..State::default()
            },
        );
        if path.first() == Some(&KeyCode::Char('m')) {
            assert!(harness.picker.persist_group(GroupChange::SetEnabled(true)));
        }
        for &code in path {
            key(&mut harness, code);
        }
        let before = harness.rendered(120, 30);
        let saved = harness.effects.borrow().states.len();
        key(&mut harness, KeyCode::F(1));
        let help = harness.rendered(120, 30);
        assert!(help.contains(&format!("Opened from: {label}")), "{help}");
        harness.press(&["y", "enter", "q"]);
        harness.picker.update(Message::Paste("blocked".into()));
        harness.picker.update(Message::Mouse(wheel(
            MouseEventKind::Down(event::MouseButton::Left),
            1,
            1,
        )));
        key(&mut harness, KeyCode::Esc);
        assert_eq!(harness.rendered(120, 30), before, "{label}");
        assert_eq!(harness.effects.borrow().states.len(), saved);
        assert!(harness.launched().is_empty());
        assert!(!harness.picker.quit);
    }
}

#[test]
fn help_preserves_reporting_setup_and_its_pending_inspection() {
    let computer = worker("box", "box");
    let mut harness = Harness::new(vec![computer.clone()], vec![ready(&computer, vec![])]);
    harness.press(&["v"]);
    let Some(Command::ReportingSetup { cancel, .. }) = harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE))
    else {
        panic!("inspection must start");
    };
    let before = harness.rendered(100, 24);
    key(&mut harness, KeyCode::F(1));
    assert!(
        harness
            .rendered(100, 24)
            .contains("Opened from: Reporting setup")
    );
    for code in [
        KeyCode::Char('y'),
        KeyCode::Char('r'),
        KeyCode::Enter,
        KeyCode::BackTab,
    ] {
        key(&mut harness, code);
    }
    key(&mut harness, KeyCode::Esc);
    assert!(!cancel.is_cancelled());
    assert_eq!(harness.rendered(100, 24), before);
    harness.press(&["esc"]);
    assert!(cancel.is_cancelled());
}

#[test]
fn help_repeated_or_released_f1_does_not_flicker() {
    let mut harness = Harness::new(vec![], vec![]);
    key(&mut harness, KeyCode::F(1));
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        let mut event = KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE);
        event.kind = kind;
        assert!(harness.picker.update(Message::Key(event)).is_none());
        assert!(harness.rendered(80, 24).contains("Keyboard shortcuts"));
    }
    key(&mut harness, KeyCode::F(1));
    assert!(harness.picker.help.is_none());
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        let mut event = KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE);
        event.kind = kind;
        harness.picker.update(Message::Key(event));
        assert!(harness.picker.help.is_none());
    }
    assert!(!harness.rendered(80, 24).contains("Keyboard shortcuts"));
}

#[test]
fn help_scroll_reaches_later_sections_in_narrow_and_tiny_windows() {
    let mut harness = Harness::new(vec![], vec![]);
    let background = harness.rendered(120, 40);
    key(&mut harness, KeyCode::F(1));
    let modal = harness.rendered(120, 40);
    assert_eq!(modal.lines().next(), background.lines().next());
    assert!(modal.contains("╭ Browse"));
    let heading = modal
        .lines()
        .position(|line| line.contains("Keyboard shortcuts"))
        .unwrap();
    assert!(heading > 1 && heading < 39);
    assert!(modal.lines().nth(heading).unwrap().contains('│'));
    for (width, height) in [(80, 24), (40, 12), (20, 5)] {
        harness.buffer(width, height);
        key(&mut harness, KeyCode::Home);
        let first = harness.rendered(width, height);
        assert!(first.contains("Esc/F1 close"));
        assert!(first.contains("Terminal and focus"));
        key(&mut harness, KeyCode::PageDown);
        assert_ne!(harness.rendered(width, height), first);
        key(&mut harness, KeyCode::Home);
        harness
            .picker
            .update(Message::Mouse(wheel(MouseEventKind::ScrollDown, 0, 0)));
        assert_ne!(harness.rendered(width, height), first);
        key(&mut harness, KeyCode::Home);
        assert_eq!(harness.rendered(width, height), first);
        key(&mut harness, KeyCode::End);
        let last = harness.rendered(width, height);
        assert!(last.contains("separately."), "{last}");
        key(&mut harness, KeyCode::Down);
        assert_eq!(harness.rendered(width, height), last);
        key(&mut harness, KeyCode::Up);
        assert_ne!(harness.rendered(width, height), last);
    }
    for (width, height) in [(12, 2), (9, 1), (3, 1), (1, 1), (0, 0)] {
        let screen = harness.rendered(width, height);
        if width >= 9 {
            assert!(screen.contains("Esc close") || screen.contains("Esc/F1 close"));
        }
    }
    key(&mut harness, KeyCode::Esc);
    assert!(harness.picker.help.is_none());
}

#[test]
fn help_footer_keeps_sign_in_cancel_and_terminal_return_ahead_of_help() {
    let mut harness = sign_in_harness();
    let footer = harness.picker.footer_line(60).to_string();
    assert!(footer.contains("ctrl-c cancel sign-in"), "{footer}");
    let started = harness.picker.active.as_ref().unwrap().started;
    key(&mut harness, KeyCode::F(1));
    assert!(harness.rendered(80, 24).contains("Opened from: Sign in"));
    harness
        .picker
        .key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    key(&mut harness, KeyCode::Esc);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(harness.picker.terminal_focused);
    drop(harness);

    let mut harness = terminal_harness(&["/bin/cat"]);
    key(&mut harness, KeyCode::F(6));
    let footer = harness.picker.footer_line(40).to_string();
    assert!(footer.contains("f6 restore sidebar"), "{footer}");
    assert!(footer.contains("f1 help"), "{footer}");
    key(&mut harness, KeyCode::BackTab);
    assert!(
        harness
            .picker
            .footer_line(60)
            .to_string()
            .contains("f1 help")
    );
}

#[test]
fn default_off_help_omits_group_actions_but_keeps_terminal_and_settings_shortcuts() {
    for enabled in [false, true] {
        let mut harness = Harness::new(vec![], vec![]);
        if enabled {
            assert!(harness.picker.persist_group(GroupChange::SetEnabled(true)));
        }
        key(&mut harness, KeyCode::F(1));
        let mut text = String::new();
        for _ in 0..40 {
            text.push_str(&harness.rendered(120, 30));
            key(&mut harness, KeyCode::PageDown);
        }
        assert_eq!(text.contains("Groups and choosing a computer"), enabled);
        assert_eq!(text.contains("assign marked sessions"), enabled);
        assert_eq!(text.contains("mark/unmark"), enabled);
        assert!(
            text.contains("F6") && text.contains("F4") && text.contains("F2"),
            "{text}"
        );
    }
}
