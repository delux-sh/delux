use super::*;
use ratatui::crossterm::event::KeyEventKind;

fn toggle(harness: &mut Harness) {
    assert!(
        harness
            .picker
            .key(KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE))
            .is_none()
    );
}

#[test]
fn full_width_round_trip_preserves_the_connected_terminal() {
    let mut harness = terminal_harness(&["/bin/cat"]);
    let started = harness.picker.active.as_ref().unwrap().started;
    let selection = harness.picker.selection.clone();
    let normal_area = harness.picker.terminal_area;
    assert!(harness.rendered(120, 30).contains("f6 full terminal"));

    for _ in 0..3 {
        toggle(&mut harness);
        let screen = harness.rendered(120, 30);
        assert_eq!(harness.picker.terminal_area, Rect::new(0, 0, 120, 29));
        assert_eq!(harness.picker.list_area, Rect::default());
        assert!(
            !screen.contains('│') && !screen.contains("Browse"),
            "{screen}"
        );
        assert!(screen.contains("f6 restore sidebar"), "{screen}");
        assert!(!harness.picker.preview_visible);
        assert!(harness.picker.terminal_focused);

        toggle(&mut harness);
        let screen = harness.rendered(120, 30);
        assert_eq!(harness.picker.terminal_area, normal_area);
        assert!(screen.contains("Browse"), "{screen}");
        assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
        assert_eq!(harness.picker.selection, selection);
        assert!(harness.launched().is_empty());
    }
}

#[test]
fn expanded_resize_keeps_output_and_mouse_coordinates_full_width() {
    let mut harness = terminal_harness(&["/bin/cat"]);
    harness.picker.notice = "Input not sent: try again".into();
    harness.picker.cursor = None;
    toggle(&mut harness);
    assert!(
        harness
            .rendered(120, 30)
            .contains("Input not sent: try again")
    );

    for (width, height) in [(120, 30), (80, 24), (40, 12), (10, 3), (2, 2), (1, 1)] {
        let screen = harness.rendered(width, height);
        if width >= 40 {
            assert!(screen.contains("f6 restore sidebar"), "{screen}");
        }
        let area = harness.picker.terminal_area;
        assert_eq!(
            area,
            Rect::new(0, 0, width, height.saturating_sub(2).max(1))
        );
        assert!(harness.picker.terminal_visible);
        assert_eq!(harness.picker.list_area, Rect::default());
        for (column, row) in [(0, 0), (area.width - 1, area.height - 1)] {
            let event = wheel(MouseEventKind::ScrollUp, column, row);
            assert_eq!(harness.picker.terminal_mouse_event(event), Some(event));
        }
        assert!(
            harness
                .picker
                .terminal_mouse_event(wheel(MouseEventKind::ScrollDown, 0, area.bottom()))
                .is_none()
        );
    }
    harness.buffer(0, 0);
    assert!(!harness.picker.terminal_visible);
    harness.buffer(120, 30);
    assert_eq!(harness.picker.terminal_area, Rect::new(0, 0, 120, 28));
}

#[test]
fn shift_tab_restores_browse_and_does_not_reexpand_on_focus() {
    let mut harness = terminal_harness(&["/bin/cat"]);
    let started = harness.picker.active.as_ref().unwrap().started;
    let normal_area = harness.picker.terminal_area;
    toggle(&mut harness);
    harness.buffer(120, 30);
    harness
        .picker
        .key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert!(!harness.picker.terminal_expanded);
    assert!(!harness.picker.terminal_focused);
    assert!(harness.rendered(120, 30).contains("Browse"));
    harness.press(&["tab"]);
    harness.buffer(120, 30);
    assert!(harness.picker.terminal_focused);
    assert_eq!(harness.picker.terminal_area, normal_area);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(harness.launched().is_empty());
}

#[test]
fn toggle_does_not_attach_or_expand_a_hidden_different_session() {
    let mut empty = Harness::new(Vec::new(), Vec::new());
    toggle(&mut empty);
    assert!(!empty.picker.terminal_expanded);
    assert!(empty.picker.active.is_none());
    assert!(empty.launched().is_empty());
    assert!(
        empty
            .rendered(120, 30)
            .contains("Focus a connected terminal")
    );

    let mut harness = terminal_harness(&["/bin/cat"]);
    let started = harness.picker.active.as_ref().unwrap().started;
    harness
        .picker
        .key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    harness.press(&["/", "other"]);
    toggle(&mut harness);
    assert!(!harness.picker.terminal_expanded);
    assert!(harness.picker.filtering);
    harness.press(&["enter"]);
    harness.buffer(120, 30);
    assert_eq!(harness.picker.selected_session().unwrap().1.name, "other");
    toggle(&mut harness);
    assert!(!harness.picker.terminal_expanded);
    assert!(!harness.picker.terminal_focused);
    assert_eq!(harness.picker.active.as_ref().unwrap().started, started);
    assert!(harness.launched().is_empty());
}

#[test]
fn repeats_do_not_toggle_and_detach_restores_the_sidebar() {
    let mut harness = terminal_harness(&["/bin/cat"]);
    toggle(&mut harness);
    let mut key = KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE);
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        key.kind = kind;
        assert!(harness.picker.key(key).is_none());
        assert!(harness.picker.terminal_expanded);
    }
    assert!(matches!(
        harness.picker.finish_terminal(Ok(0)),
        Some(Command::Discover { .. })
    ));
    assert!(!harness.picker.terminal_expanded);
    assert!(harness.picker.active.is_none());
    assert!(harness.rendered(120, 30).contains("Browse"));
}
