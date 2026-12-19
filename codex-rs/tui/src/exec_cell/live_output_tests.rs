use super::LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES;
use super::LIVE_COMMAND_OUTPUT_LINE_TAIL_BYTES;
use super::LIVE_COMMAND_OUTPUT_MAX_BYTES;
use super::LiveCommandOutput;
use codex_ansi_escape::ansi_escape_line;
use pretty_assertions::assert_eq;

#[test]
fn keeps_all_short_lines_and_chunk_boundaries_within_the_live_byte_budget() {
    let mut output = LiveCommandOutput::default();
    for line in 1..=500 {
        output.push_str(&format!("line {line}\n"));
    }
    for chunk in ["hell", "o\r", "\n\nwor", "ld"] {
        output.push_str(chunk);
    }

    let expected: Vec<_> = (1..=500)
        .map(|line| format!("line {line}"))
        .chain(["hello".to_string(), String::new(), "world".to_string()])
        .collect();

    assert_eq!(output.total_lines(), expected.len());
    assert_eq!(output.retained_lines(), expected.len());
    assert_eq!(
        output.transcript_lines().collect::<Vec<_>>(),
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
}

#[test]
fn switches_to_bounded_storage_after_the_byte_budget_and_preserves_split_crlf() {
    let mut output = LiveCommandOutput::default();
    let line = "x".repeat(LIVE_COMMAND_OUTPUT_MAX_BYTES);
    output.push_str(&line);
    assert_eq!(output.transcript_lines().next().expect("full line"), line);

    output.push_str("y");
    let line = output.transcript_lines().next().expect("bounded line");
    assert!(line.contains("bytes omitted"));
    assert!(line.ends_with("xy"));

    for carriage_returns in ["\r", "\r\r"] {
        let body = "x".repeat(LIVE_COMMAND_OUTPUT_MAX_BYTES - carriage_returns.len());
        let mut contiguous = LiveCommandOutput::default();
        contiguous.push_str(&format!("{body}{carriage_returns}\n"));

        let mut split = LiveCommandOutput::default();
        split.push_str(&body);
        split.push_str(carriage_returns);
        assert!(
            split
                .transcript_lines()
                .next()
                .expect("partial line")
                .ends_with('x')
        );
        split.push_str("\n");

        assert_eq!(split.total_lines(), 1);
        assert_eq!(split.retained_lines(), 1);
        assert_eq!(
            split.lines().collect::<Vec<_>>(),
            contiguous.lines().collect::<Vec<_>>()
        );
    }
}

#[test]
fn truncated_ansi_sequence_does_not_hide_the_retained_tail() {
    let mut output = LiveCommandOutput::default();
    let prefix = "x".repeat(LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES - 2);
    let osc = format!("{prefix}\x1b]0;{}\x07visible-tail", "hidden".repeat(4_000));
    output.push_str(&osc);

    let line = output.lines().next().expect("partial line");
    let rendered = ansi_escape_line(line.as_ref())
        .spans
        .into_iter()
        .map(|span| span.content.into_owned())
        .collect::<String>();

    assert!(rendered.contains("bytes omitted"), "{rendered}");
    assert!(rendered.ends_with("visible-tail"), "{rendered}");
    assert_eq!(
        output.transcript_lines().next().expect("transcript line"),
        osc
    );
}

#[test]
fn bounds_long_no_newline_output_and_preserves_utf8_head_and_tail() {
    let mut output = LiveCommandOutput::default();
    let chunk = "🦀".repeat(1024);
    for _ in 0..600 {
        output.push_str(&chunk);
    }

    let line = output.lines().next().expect("partial line");
    let retained_bytes = LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES + LIVE_COMMAND_OUTPUT_LINE_TAIL_BYTES
        - LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES % "🦀".len()
        - LIVE_COMMAND_OUTPUT_LINE_TAIL_BYTES % "🦀".len();

    assert_eq!(output.total_lines(), 1);
    assert_eq!(output.retained_lines(), 1);
    assert!(line.starts_with("🦀🦀🦀"));
    assert!(line.ends_with("🦀🦀🦀"));
    assert!(line.contains(&format!(
        "... {} bytes omitted ...",
        600 * chunk.len() - retained_bytes
    )));
    assert!(line.len() < LIVE_COMMAND_OUTPUT_MAX_BYTES);
}

#[test]
fn retained_output_stays_within_the_live_byte_budget() {
    let mut output = LiveCommandOutput::default();
    let body = "output ".repeat(4_000);
    for line in 1..=180 {
        output.push_str(&format!("head-{line} {body} tail-{line}\n"));
    }
    output.push_str(&format!("partial-head {body} partial-tail"));

    let lines: Vec<_> = output.lines().collect();
    assert_eq!(output.total_lines(), 181);
    assert_eq!(output.retained_lines(), 101);
    assert!(lines.first().expect("head line").starts_with("head-1 "));
    assert!(lines[50].starts_with("head-131 "));
    assert!(lines.last().expect("tail line").ends_with(" partial-tail"));
    assert_eq!(
        output.transcript_lines().nth(50).expect("omission line"),
        "… +80 lines"
    );
    assert!(lines.iter().map(|line| line.len()).sum::<usize>() <= LIVE_COMMAND_OUTPUT_MAX_BYTES);
}

#[test]
fn progress_redraws_agree_across_chunks_and_the_live_byte_limit() {
    for prefix in [String::new(), "x".repeat(LIVE_COMMAND_OUTPUT_MAX_BYTES)] {
        let mut output = LiveCommandOutput::default();
        output.push_str(&prefix);
        output.push_str("\n");
        for (chunk, expected) in [
            ("abcdef\r", "abcdef"),
            ("XY", "XYcdef"),
            ("\x1b[", "XYcdef"),
            ("K", "XY"),
            ("\r界\u{301}ok\r!", "! ok"),
            ("\r\x1b[0K100%", "100%"),
            ("\rDownloading 100%\r\x1b[2KDone", "Done"),
            ("\rXY\x1b[2K!", "  !"),
            ("\r\x1b[K\r\x1b[K\r\x1b[K", ""),
            ("\x1b[31m10%\r", "\x1b[31m10%"),
            ("100%\x1b[0m", "\x1b[31m100%\x1b[0m"),
            ("\r\x1b[31mabcdef\rXY\rZ", "\x1b[31mZYcdef"),
            ("\r\x1b[32m!", "\x1b[32m!\x1b[31mYcdef"),
            ("\r\x1b[1;44;31m.\x1b[39m\rFinished", "\x1b[1;44mFinished"),
        ] {
            output.push_str(chunk);
            let row = output.lines().next_back().expect("progress row");
            let actual = ansi_escape_line(&row);
            let expected = ansi_escape_line(expected);
            let base = ratatui::style::Style::reset();
            assert_eq!(
                actual.styled_graphemes(base).collect::<Vec<_>>(),
                expected.styled_graphemes(base).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn overwritten_colors_do_not_consume_the_preview_budget() {
    let raw = "\x1b[31m.\x1b[39m\r".repeat(1100) + "Done!";
    let mut live = LiveCommandOutput::default();
    live.push_str(&raw);
    let mut pending = super::PendingLine::default();
    pending.push_str(&raw);
    let ps = crate::exec_cell::plain_output_text(pending.render());
    let completed = crate::exec_cell::CommandOutput::new(/*exit_code*/ 0, raw);

    assert_eq!(ps, "Done!");
    for row in [live.lines().next(), completed.lines().next()] {
        let line = ansi_escape_line(&row.expect("progress row"));
        let base = ratatui::style::Style::reset();
        assert_eq!(line.to_string(), "Done!");
        assert!(line.styled_graphemes(base).all(|g| g.style == base));
    }
}

#[test]
fn styled_redraw_preserves_the_suffix_and_color_across_the_preview_gap() {
    assert_styled_redraw(LiveCommandOutput::default());
}

#[test]
fn styled_redraw_preserves_the_suffix_and_color_after_the_live_byte_limit() {
    let mut output = LiveCommandOutput::default();
    output.push_str(&"-".repeat(LIVE_COMMAND_OUTPUT_MAX_BYTES));
    output.push_str("\n");
    assert_styled_redraw(output);
}

fn assert_styled_redraw(mut output: LiveCommandOutput) {
    let base = ratatui::style::Style::reset();
    let green = ansi_escape_line("\x1b[32my")
        .styled_graphemes(base)
        .next()
        .expect("green sample")
        .style;
    output.push_str(&"x".repeat(15_000));
    output.push_str("\r\x1b[");
    output.push_str("32m");
    output.push_str(&"y".repeat(12_000));
    output.push_str("\x1b[0m");

    for ending in ["", "\n"] {
        output.push_str(ending);
        let row = output.lines().next_back().expect("progress row");
        let line = ansi_escape_line(&row);
        let text = line.to_string();
        let (head, tail) = text.split_once("bytes omitted").expect("preview gap");
        let head_end = head.find('.').expect("start of gap");
        let tail_start = text.len() - tail.len() + tail.find('y').expect("green tail");
        let suffix_start = text.trim_end_matches('x').len();
        assert_eq!(text.len() - suffix_start, 3_000);
        assert!(head_end > 0 && tail_start < suffix_start);
        let cells = line.styled_graphemes(base).collect::<Vec<_>>();
        for cell in cells[..head_end]
            .iter()
            .chain(&cells[tail_start..suffix_start])
        {
            assert_eq!(cell.symbol, "y");
            assert_eq!(cell.style, green);
        }
        assert!(cells[suffix_start..].iter().all(|cell| cell.style == base));
    }
}

#[test]
fn bounded_redraw_counts_a_joined_emoji_once_at_window_edges() {
    let emoji = "👩‍💻";
    let text_cells = 11_998;
    let tail_start = text_cells + emoji.len() - LIVE_COMMAND_OUTPUT_LINE_TAIL_BYTES;
    for edge in [LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES, tail_start] {
        let mut row = super::PendingLine::default();
        row.push_str(&"x".repeat(15_000));
        row.push_str("\r");
        let before = edge - '👩'.len_utf8();
        row.push_str(&"y".repeat(before));
        row.push_str(emoji);
        row.push_str(&"y".repeat(text_cells - before));
        let visible = crate::exec_cell::plain_output_text(row.render());
        assert_eq!(visible.len() - visible.trim_end_matches('x').len(), 3_000);
    }
}

#[test]
fn bounded_redraw_keeps_a_joined_emoji_across_an_erase_and_raw_flush() {
    // The erase leaves 5,136 blank cells. The first buffer ends after 👩, but the entire joined emoji occupies only two cells.
    let row = format!(
        "{}\x1b[2K👩‍💻{}\r{}",
        "é".repeat(5_136),
        "y".repeat(6_862),
        "x".repeat(11_000)
    );
    let mut pending = super::PendingLine::default();
    pending.push_str(&row);
    let mut live = LiveCommandOutput::default();
    live.push_str(&"-".repeat(LIVE_COMMAND_OUTPUT_MAX_BYTES));
    live.push_str("\n");
    live.push_str(&row);
    let preview = live.lines().next_back().expect("progress row").into_owned();
    let suffixes = [pending.render(), preview].map(|line| {
        let text = crate::exec_cell::plain_output_text(line);
        text.len() - text.trim_end_matches('y').len()
    });
    assert_eq!(suffixes, [1_000, 1_000]);
}

#[test]
fn short_redraws_preserve_the_styled_suffix() {
    let initial = format!("\x1b[31m{}\x1b[0m\r", "y".repeat(5_000));
    let updates = "X\r".repeat(4_096);
    let source = format!("{initial}{updates}");
    let started = std::time::Instant::now();
    let intact = super::command_output_line(&source);
    let intact_time = started.elapsed();
    let mut row = super::PendingLine::default();
    row.push_str(&initial);
    let started = std::time::Instant::now();
    row.push_str(&updates);
    let bounded_time = started.elapsed();
    eprintln!("intact={intact_time:?} bounded={bounded_time:?}");

    let expected = format!("X\x1b[31m{}", "y".repeat(4_999));
    let base = ratatui::style::Style::reset();
    for actual in [intact.as_ref(), &row.render()] {
        assert!(
            ansi_escape_line(actual)
                .styled_graphemes(base)
                .eq(ansi_escape_line(&expected).styled_graphemes(base))
        );
    }
}

#[test]
fn plain_redraws_keep_partial_writes_separate_and_inherit_the_cursor_style() {
    let mut row = super::PendingLine::default();
    row.push_str("\x1b[31myyyyyyyy\x1b[32m\r1234");
    row.push_str("56\rABCD\rXYZ\rQ");
    row.push_str("!\r");

    let expected = ansi_escape_line("\x1b[32mQ!ZD56\x1b[31myy");
    let actual = ansi_escape_line(&row.render());
    let base = ratatui::style::Style::reset();
    assert_eq!(
        actual.styled_graphemes(base).collect::<Vec<_>>(),
        expected.styled_graphemes(base).collect::<Vec<_>>()
    );
}

#[test]
fn long_redraw_overwrites_columns_before_abbreviating_the_row() {
    let mut output = LiveCommandOutput::default();
    output.push_str(&"x".repeat(LIVE_COMMAND_OUTPUT_MAX_BYTES));
    output.push_str("\n");
    output.push_str(&"x".repeat(15_000));
    output.push_str(&format!("\r{}\rabc\rXY\r\n", "y".repeat(12_000)));

    let mut expected = LiveCommandOutput::default();
    expected.push_str("XYc");
    expected.push_str(&"y".repeat(11_997));
    expected.push_str(&"x".repeat(3_000));
    assert_eq!(output.lines().next_back(), expected.lines().next_back());
}
