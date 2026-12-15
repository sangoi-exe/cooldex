//! Exercise terminal list spacing and source-backed completion without list-specific holdback.

use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn list_spacing_streams_without_holdback_and_reflows_on_completion_or_interruption() {
    let source = "1. One\n2. This item has enough words to wrap\n3. Three\n4. Four";
    let mut stages = Vec::new();
    for interrupted in [false, true] {
        let (mut chat, mut rx, _ops) = make_chatwidget_manual(/*model_override*/ None).await;
        let width = 26;
        chat.note_rendered_width(width);
        drain_insert_history(&mut rx);
        let mut live = Vec::new();
        for chunk in source.split_inclusive('\n') {
            chat.on_agent_message_delta(chunk.into());
            let controller = chat.stream_controller.as_mut().unwrap();
            let (cell, tail) = (
                controller.on_commit_tick_batch(usize::MAX).0,
                controller.current_tail_lines(),
            );
            live.extend(
                drain_insert_history_with(&mut rx, |cell| cell.display_lines(width))
                    .into_iter()
                    .flatten(),
            );
            if let Some(cell) = cell {
                live.extend(cell.display_lines(width));
            }
            if chunk.ends_with('\n') {
                assert!(tail.is_empty(), "completed list rows must not be held back");
            }
        }
        if interrupted {
            chat.flush_answer_stream_with_separator();
        } else {
            chat.finalize_completed_assistant_message(Some(source));
        }
        let mut completed = None;
        while let Ok(event) = rx.try_recv() {
            match event {
                AppEvent::InsertHistoryCell(cell) => live.extend(cell.display_lines(width)),
                AppEvent::ConsolidateAgentMessage {
                    source: final_source,
                    cwd,
                    deferred_history_cell,
                    ..
                } => {
                    if let Some(cell) = deferred_history_cell {
                        live.extend(cell.display_lines(width));
                    }
                    assert_eq!(final_source.trim_end(), source);
                    completed = Some(Box::new(history_cell::AgentMarkdownCell::new(
                        final_source,
                        &cwd,
                    )) as Box<dyn HistoryCell>);
                }
                _ => {}
            }
        }
        let completed = completed.expect("termination must retain source for reflow");
        let text = |lines: Vec<Line<'static>>| {
            lines
                .iter()
                .map(|line| line.to_string().trim_end().to_owned())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let narrow = completed.display_hyperlink_lines(width);
        let wide = completed.display_hyperlink_lines(/*width*/ 100);
        assert_eq!(
            completed.display_hyperlink_lines(width),
            narrow,
            "the render cache must distinguish widths"
        );
        let live = text(live);
        assert!(live.contains("wrap\n\n"));
        let stage = format!(
            "Streaming:\n{live}\nCompleted:\n{}\nWide:\n{}",
            text(crate::terminal_hyperlinks::visible_lines(narrow)),
            text(crate::terminal_hyperlinks::visible_lines(wide))
        );
        stages.push(stage);
    }
    assert_eq!(stages[0], stages[1]);
    insta::assert_snapshot!(stages[0]);
}
