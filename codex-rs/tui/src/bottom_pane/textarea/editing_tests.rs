use super::*;
use crossterm::event::MouseButton;
use crossterm::event::MouseEvent;
use crossterm::event::MouseEventKind;
use pretty_assertions::assert_eq;
use tokio_util::sync::CancellationToken;

#[test]
fn pending_image_tracks_disjoint_edits_and_cancels_overlaps() {
    let mut text = TextArea::new();
    text.insert_str("abcd");
    text.set_cursor(2);
    let cancel = CancellationToken::new();
    text.reserve_image_paste(cancel.clone());
    text.insert_str("later");
    let target = text.pending_image_target().unwrap();
    text.insert_image_at(target, "[image]");
    assert_eq!(text.text(), "ab[image]latercd");
    assert_eq!(text.cursor(), "ab[image]later".len());

    let mut text = TextArea::new();
    text.insert_str("abcd");
    text.set_cursor(2);
    let cancel = CancellationToken::new();
    text.reserve_image_paste(cancel.clone());
    text.replace_range(1..3, "x");
    assert!(cancel.is_cancelled());
    assert_eq!(text.pending_image_target(), None);

    let cancel = CancellationToken::new();
    text.reserve_image_paste(cancel.clone());
    text.set_text_clearing_elements("another draft");
    assert!(cancel.is_cancelled());
}

#[test]
fn replacing_reserved_element_cancels_but_renaming_preserves_it() {
    for rename in [true, false] {
        let mut text = TextArea::new();
        let id = text.insert_element("[old]");
        let area = Rect::new(0, 0, 20, 2);
        let mut state = TextAreaState::default();
        StatefulWidgetRef::render_ref(&&text, area, &mut Buffer::empty(area), &mut state);
        for (kind, column) in [
            (MouseEventKind::Down(MouseButton::Left), 0),
            (MouseEventKind::Drag(MouseButton::Left), 5),
        ] {
            assert!(text.handle_mouse(
                MouseEvent {
                    kind,
                    column,
                    row: 0,
                    modifiers: KeyModifiers::NONE,
                },
                state,
            ));
        }
        let cancel = CancellationToken::new();
        text.reserve_image_paste(cancel.clone());
        if rename {
            assert!(text.rename_element_payload("[old]", "[new label]"));
            assert!(!cancel.is_cancelled());
            let target = text.pending_image_target().unwrap();
            text.insert_image_at(target, "[image]");
            assert_eq!(text.text(), "[image]");
        } else {
            assert!(text.replace_element_payload_by_id(id, "[new label]"));
            assert!(cancel.is_cancelled());
            assert_eq!(text.pending_image_target(), None);
        }
    }
}

#[test]
fn image_delivery_keeps_later_mouse_selection_and_its_atomic_text() {
    for (anchor, cursor) in [(1, 4), (4, 1)] {
        let mut textarea = TextArea::new();
        textarea.insert_str("abcdef");
        textarea.set_cursor(cursor);
        textarea.reserve_image_paste(CancellationToken::new());
        let area = Rect::new(0, 0, 20, 2);
        let mut state = TextAreaState::default();
        StatefulWidgetRef::render_ref(&&textarea, area, &mut Buffer::empty(area), &mut state);
        for (kind, column) in [
            (MouseEventKind::Down(MouseButton::Left), anchor as u16),
            (MouseEventKind::Drag(MouseButton::Left), cursor as u16),
        ] {
            assert!(textarea.handle_mouse(
                MouseEvent {
                    kind,
                    column,
                    row: 0,
                    modifiers: KeyModifiers::NONE
                },
                state
            ));
        }
        textarea.insert_image_at(textarea.pending_image_target().unwrap(), "[i]");
        assert!(textarea.rename_element_payload("[i]", "[img]"));
        let target = textarea.edit_target();
        textarea.insert_str_at_target(target, "界");
        let expected = if anchor == 1 {
            "a界[img]ef"
        } else {
            "a[img]界ef"
        };
        assert_eq!(textarea.text(), expected);
    }
}

#[test]
fn image_replaces_original_selection_after_disjoint_edit() {
    let mut text = TextArea::new();
    text.insert_str("abcdef");
    let area = Rect::new(0, 0, 20, 2);
    let mut state = TextAreaState::default();
    StatefulWidgetRef::render_ref(&&text, area, &mut Buffer::empty(area), &mut state);
    for (kind, column) in [
        (MouseEventKind::Down(MouseButton::Left), 1),
        (MouseEventKind::Drag(MouseButton::Left), 4),
    ] {
        assert!(text.handle_mouse(
            MouseEvent {
                kind,
                column,
                row: 0,
                modifiers: KeyModifiers::NONE
            },
            state
        ));
    }
    text.reserve_image_paste(CancellationToken::new());
    text.set_cursor(0);
    text.insert_str("Z");
    text.insert_image_at(text.pending_image_target().unwrap(), "[image]");
    assert_eq!(text.text(), "Za[image]ef");
    assert_eq!(text.cursor(), 1);
}

#[test]
fn target_replaces_forward_and_backward_selections() {
    for (anchor, cursor) in [(1, 4), (4, 1)] {
        let mut textarea = TextArea::new();
        textarea.insert_str("abcdef");
        let area = Rect::new(
            /*x*/ 0, /*y*/ 0, /*width*/ 20, /*height*/ 2,
        );
        let mut state = TextAreaState::default();
        StatefulWidgetRef::render_ref(&&textarea, area, &mut Buffer::empty(area), &mut state);
        for (kind, column) in [
            (MouseEventKind::Down(MouseButton::Left), anchor),
            (MouseEventKind::Drag(MouseButton::Left), cursor),
        ] {
            assert!(textarea.handle_mouse(
                MouseEvent {
                    kind,
                    column,
                    row: 0,
                    modifiers: KeyModifiers::NONE
                },
                state,
            ));
        }
        let target = textarea.edit_target();
        assert_eq!(&textarea.text()[..target.start()], "a");
        textarea.insert_str_at_target(target, "界");
        assert_eq!((textarea.text(), textarea.cursor()), ("a界ef", "a界".len()));
        assert_eq!(textarea.mouse_selection_range(), None);
    }
}

#[test]
fn target_element_insertion_preserves_adjacent_elements() {
    let mut textarea = TextArea::new();
    textarea.insert_str("before ");
    textarea.insert_element("[old]");
    textarea.insert_str(" after");
    textarea.set_cursor("before ".len());
    let target = textarea.edit_target();
    textarea.insert_element_at_target(target, "[new]");
    assert_eq!(
        (
            textarea.text(),
            textarea.cursor(),
            textarea.element_payloads()
        ),
        (
            "before [new][old] after",
            "before [new]".len(),
            vec!["[new]".to_string(), "[old]".to_string()]
        ),
    );
}

#[test]
fn target_text_preserves_vim_replace_and_backspace_recovery() {
    let mut textarea = TextArea::new();
    textarea.insert_str("abc");
    textarea.set_cursor(/*pos*/ 0);
    textarea.set_vim_enabled(/*enabled*/ true);
    textarea.input(KeyCode::Char('R').into());
    let target = textarea.edit_target();
    textarea.insert_str_at_target(target, "界");
    assert_eq!((textarea.text(), textarea.cursor()), ("界bc", "界".len()));
    textarea.input(KeyCode::Backspace.into());
    assert_eq!((textarea.text(), textarea.cursor()), ("abc", 0));
}
