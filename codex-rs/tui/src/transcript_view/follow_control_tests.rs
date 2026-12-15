//! Transcript reading position across selection, search, and live updates.

use super::*;
use crate::history_cell::PlainHistoryCell;
use crossterm::event::KeyCode;
use crossterm::event::KeyModifiers;
use crossterm::event::MouseButton;
use crossterm::event::MouseEvent;
use crossterm::event::MouseEventKind;
use pretty_assertions::assert_eq;

fn cell(text: &str) -> Arc<dyn HistoryCell> {
    Arc::new(PlainHistoryCell::new(
        text.lines().map(|line| line.to_owned().into()).collect(),
    ))
}

fn paint(view: &mut TranscriptView, cells: &[Arc<dyn HistoryCell>], width: u16) -> Buffer {
    let area = Rect::new(/*x*/ 0, /*y*/ 0, width, /*height*/ 3);
    let mut buf = Buffer::empty(area);
    view.render(area, &mut buf, cells);
    buf
}

fn mouse(
    view: &mut TranscriptView,
    cells: &[Arc<dyn HistoryCell>],
    kind: MouseEventKind,
    column: u16,
    row: u16,
) {
    view.handle_mouse(
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
        cells,
    );
}

#[test]
fn empty_click_restores_following_but_not_an_existing_pause() {
    for following in [true, false] {
        let mut cells = vec![cell("one\ntwo\nthree\nfour")];
        let mut view = TranscriptView::default();
        paint(&mut view, &cells, /*width*/ 40);
        if !following {
            view.scroll(&cells, /*rows*/ -1);
            paint(&mut view, &cells, /*width*/ 40);
        }
        mouse(
            &mut view,
            &cells,
            MouseEventKind::Down(MouseButton::Left),
            /*column*/ 0,
            /*row*/ 0,
        );
        cells.push(cell("arrived during click"));
        paint(&mut view, &cells, /*width*/ 40);
        mouse(
            &mut view,
            &cells,
            MouseEventKind::Up(MouseButton::Left),
            /*column*/ 0,
            /*row*/ 0,
        );
        assert_eq!(
            (view.is_following(), view.selected_text(&cells)),
            (following, None)
        );
    }
}

#[test]
fn no_op_scroll_keeps_following_and_real_scroll_pauses() {
    let cells = vec![cell("one\ntwo")];
    let mut view = TranscriptView::default();
    paint(&mut view, &cells, /*width*/ 40);
    view.scroll(&cells, /*rows*/ -3);
    assert!(view.is_following());
    // Scrolling toward an unloaded page is meaningful even when the loaded rows fit.
    view.history = TranscriptHistoryState::Partial;
    view.scroll(&cells, /*rows*/ -3);
    assert!(!view.is_following());
    assert!(view.needs_history(&cells));
    view.history = TranscriptHistoryState::Complete;
    view.jump_to_latest();
    let cells = vec![cell("one\ntwo\nthree\nfour")];
    paint(&mut view, &cells, /*width*/ 40);
    view.scroll(&cells, /*rows*/ -3);
    assert!(view.can_return_to_latest());
    view.scroll(&cells, /*rows*/ 3);
    assert!(view.is_following());
}

#[test]
fn copying_selection_at_bottom_keeps_the_tail_visible() {
    let cells = vec![cell("one\ntwo\nthree\nfour\nneedle")];
    let mut view = TranscriptView::default();
    let before = paint(&mut view, &cells, /*width*/ 40);
    assert!(view.tail_visible);

    view.begin_selection(&cells, /*column*/ 0, /*row*/ 2, /*clicks*/ 2);
    view.end_drag();
    let selected = view.selected_text(&cells).expect("selected word");
    view.copy_selected_text_with(
        &cells,
        &selected,
        /*clear_selection*/ true,
        |text, _format| {
            assert_eq!(text, "needle");
            Ok(crate::clipboard_copy::CopyStatus::Confirmed)
        },
    )
    .expect("successful copy");

    let after = paint(&mut view, &cells, /*width*/ 40);
    assert!(view.selected_text(&cells).is_none());
    assert!(!view.is_following());
    assert!(view.tail_visible);
    assert_eq!(after, before);
    insta::assert_snapshot!(crate::transcript_view::tests::text(&after), @"
    three
    four
    needle
    ");
}

#[test]
fn closing_find_at_bottom_keeps_the_tail_visible() {
    let cells = vec![cell("one\ntwo\nthree\nfour\nneedle")];
    let mut view = TranscriptView::default();
    paint(&mut view, &cells, /*width*/ 40);
    view.begin_selection(&cells, /*column*/ 0, /*row*/ 2, /*clicks*/ 2);
    view.end_drag();
    view.begin_search();
    view.paste_search("needle");
    assert!(!view.advance_search(&cells));
    let before = paint(&mut view, &cells, /*width*/ 40);

    view.handle_key(KeyCode::Enter.into(), &cells);
    let after = paint(&mut view, &cells, /*width*/ 40);
    assert!(!view.is_search_editing());
    assert!(!view.is_following());
    assert!(view.tail_visible);
    assert_eq!(after, before);
}

#[test]
fn enlarging_paused_view_reveals_the_tail_without_following() {
    let cells = vec![cell("one\ntwo\nthree\nfour\nfive")];
    let mut view = TranscriptView::default();
    paint(&mut view, &cells, /*width*/ 40);
    view.scroll(&cells, /*rows*/ -2);
    paint(&mut view, &cells, /*width*/ 40);
    assert!(!view.tail_visible);

    let area = Rect::new(
        /*x*/ 0, /*y*/ 0, /*width*/ 40, /*height*/ 5,
    );
    let mut buffer = Buffer::empty(area);
    view.render(area, &mut buffer, &cells);
    assert!(!view.is_following());
    assert!(view.tail_visible);
    insta::assert_snapshot!(crate::transcript_view::tests::text(&buffer), @"
    one
    two
    three
    four
    five
    ");
}

#[test]
fn copying_live_selection_retains_the_displayed_revision() {
    let mut view = TranscriptView::default();
    let cells = Vec::new();
    view.sync_live_tail(/*width*/ 40, /*key*/ None, |_| {
        Some(vec![HyperlinkLine::from("original live text")])
    });
    paint(&mut view, &cells, /*width*/ 40);
    view.begin_selection(&cells, /*column*/ 0, /*row*/ 0, /*clicks*/ 3);
    let selected = view.selected_text(&cells).unwrap();
    view.sync_live_tail(/*width*/ 40, /*key*/ None, |_| {
        Some(vec![HyperlinkLine::from("changed live text")])
    });
    view.copy_selected_text_with(
        &cells,
        &selected,
        /*clear_selection*/ true,
        |_, _format| Ok(crate::clipboard_copy::CopyStatus::Confirmed),
    )
    .unwrap();
    let buffer = paint(&mut view, &cells, /*width*/ 40);
    assert!(!view.is_following());
    assert!(!view.tail_visible);
    assert!(format!("{buffer:?}").contains("original live text"));
    view.jump_to_latest();
    let buffer = paint(&mut view, &cells, /*width*/ 40);
    assert!(format!("{buffer:?}").contains("changed live text"));
    assert!(view.tail_visible);
}

#[test]
fn height_changes_backfill_after_empty_click_but_preserve_deliberate_pause() {
    let rows = (0..60)
        .map(|row| format!("row {row:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let cells = vec![cell(&rows)];
    for pause in ["none", "scroll", "selection"] {
        let mut view = TranscriptView::default();
        let short = Rect::new(
            /*x*/ 0, /*y*/ 0, /*width*/ 120, /*height*/ 24,
        );
        view.render(short, &mut Buffer::empty(short), &cells);
        if pause == "scroll" {
            view.scroll(&cells, /*rows*/ -6);
            view.render(short, &mut Buffer::empty(short), &cells);
        }
        if pause == "selection" {
            view.begin_selection(&cells, /*column*/ 0, /*row*/ 0, /*clicks*/ 3);
        } else {
            mouse(
                &mut view,
                &cells,
                MouseEventKind::Down(MouseButton::Left),
                /*column*/ 0,
                /*row*/ 0,
            );
            mouse(
                &mut view,
                &cells,
                MouseEventKind::Up(MouseButton::Left),
                /*column*/ 0,
                /*row*/ 0,
            );
        }
        let before = (view.visible[0].key, view.visible[0].row);
        let selected = view.selected_text(&cells);
        for height in [50, 24, 50] {
            let area = Rect::new(/*x*/ 0, /*y*/ 0, /*width*/ 120, height);
            view.render(area, &mut Buffer::empty(area), &cells);
            assert_eq!(view.is_following(), pause == "none");
            assert_eq!(view.selected_text(&cells), selected);
            if pause == "none" {
                assert_eq!(view.visible.len(), usize::from(height));
                assert_eq!(view.visible.last().unwrap().row, 59);
            } else {
                assert_eq!((view.visible[0].key, view.visible[0].row), before);
            }
        }
    }
}
