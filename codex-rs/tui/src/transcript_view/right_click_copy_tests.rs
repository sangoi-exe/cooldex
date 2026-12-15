//! Right-click copying uses existing delivery semantics without moving the reading position.

use super::*;
use crate::clipboard_copy::CopyStatus;
use crate::transcript_view::tests::cell;
use crate::transcript_view::tests::render;
use pretty_assertions::assert_eq;

#[test]
fn right_click_retains_selection_until_confirmed_and_preserves_reading_position() {
    let cells = vec![cell("selected text\nsecond line\nthird line\nlatest line")];
    let mut view = TranscriptView::default();
    render(&mut view, &cells, /*width*/ 40, /*height*/ 3);
    view.scroll(&cells, /*rows*/ -1);
    render(&mut view, &cells, /*width*/ 40, /*height*/ 3);
    view.begin_selection(&cells, /*column*/ 0, /*row*/ 0, /*clicks*/ 3);
    view.end_drag();
    let position = view.position;
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: 4,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    for result in [
        Err("clipboard unavailable".to_owned()),
        Ok(CopyStatus::Unconfirmed),
        Ok(CopyStatus::Confirmed),
    ] {
        let Some(ViewAction::Copy(selected)) = view.handle_mouse(click, &cells) else {
            panic!("right-click must request a copy without following new output");
        };
        assert_eq!(selected, "selected text\n");
        let copied = view.copy_selected_text_with(
            &cells,
            &selected,
            /*clear_selection*/ true,
            |copied, _format| {
                assert_eq!(copied, selected);
                result.clone()
            },
        );
        assert_eq!(copied, result);
        assert_eq!(
            (view.selected_text(&cells), view.position),
            (
                (result != Ok(CopyStatus::Confirmed)).then_some(selected.clone()),
                position,
            )
        );
    }
    assert!(view.handle_mouse(click, &cells).is_none());
}

#[test]
fn right_click_requires_a_nonempty_selection_and_a_press_inside_the_transcript() {
    let cells = vec![cell("selected text")];
    let mut view = TranscriptView::default();
    render(&mut view, &cells, /*width*/ 40, /*height*/ 3);
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: 4,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    assert!(view.handle_mouse(click, &cells).is_none());
    view.begin_selection(&cells, /*column*/ 0, /*row*/ 0, /*clicks*/ 1);
    assert!(view.handle_mouse(click, &cells).is_none());
    view.begin_selection(&cells, /*column*/ 0, /*row*/ 0, /*clicks*/ 3);
    // Outside presses must stay ignored even while an active drag owns mouse events.
    for event in [
        MouseEvent {
            column: 40,
            ..click
        },
        MouseEvent { row: 3, ..click },
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Right),
            ..click
        },
    ] {
        assert!(view.handle_mouse(event, &cells).is_none());
        assert_eq!(view.selected_text(&cells).as_deref(), Some("selected text"));
    }
}
