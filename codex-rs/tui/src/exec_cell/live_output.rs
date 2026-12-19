use super::command_output_line;
use super::output_line::CSI;
use super::output_line::OSC;
use super::output_line::apply_sgr;
use super::output_line::project_write;
use itertools::Either;
use ratatui::style::Style;
use std::borrow::Cow;
use std::collections::VecDeque;
use unicode_segmentation::GraphemeCursor;
use unicode_segmentation::UnicodeSegmentation;

const LIVE_COMMAND_OUTPUT_MAX_BYTES: usize = 1024 * 1024;
const LIVE_COMMAND_OUTPUT_MAX_LINES: usize = 50;
const LIVE_COMMAND_OUTPUT_MAX_LINE_BYTES: usize =
    LIVE_COMMAND_OUTPUT_MAX_BYTES / (2 * LIVE_COMMAND_OUTPUT_MAX_LINES + 2);
const LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES: usize = LIVE_COMMAND_OUTPUT_MAX_LINE_BYTES / 2;
const LIVE_COMMAND_OUTPUT_LINE_TAIL_BYTES: usize =
    LIVE_COMMAND_OUTPUT_MAX_LINE_BYTES - LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES;
const MAX_RENDERED_LINE_BYTES: usize =
    LIVE_COMMAND_OUTPUT_MAX_BYTES / (2 * LIVE_COMMAND_OUTPUT_MAX_LINES + 1);

/// A bounded, incremental preview of streamed command output.
///
/// All output is retained until the byte budget is exceeded. Once truncated, the first and last
/// 50 completed lines and any in-progress line are retained, and each line independently keeps a
/// prefix and suffix so commands that never emit a newline cannot grow the active cell without bound.
#[derive(Debug, Default)]
pub(super) struct LiveCommandOutput {
    full_output: String,
    truncated: bool,
    head: Vec<String>,
    tail: VecDeque<String>,
    current: PendingLine,
    completed_lines: usize,
    has_partial_line: bool,
}

impl LiveCommandOutput {
    /// Appends a delta, preserving `str::lines` semantics across arbitrary chunk boundaries.
    pub(super) fn push_str(&mut self, chunk: &str) {
        if !self.truncated {
            if self.full_output.len().saturating_add(chunk.len()) <= LIVE_COMMAND_OUTPUT_MAX_BYTES {
                self.full_output.push_str(chunk);
                self.completed_lines = self
                    .completed_lines
                    .saturating_add(chunk.bytes().filter(|byte| *byte == b'\n').count());
                if !chunk.is_empty() {
                    self.has_partial_line = !chunk.ends_with('\n');
                }
                return;
            }

            self.truncated = true;
            let full_output = std::mem::take(&mut self.full_output);
            self.completed_lines = 0;
            self.has_partial_line = false;
            self.push_truncated_str(&full_output);
        }

        self.push_truncated_str(chunk);
    }

    fn push_truncated_str(&mut self, chunk: &str) {
        if !chunk.is_empty() {
            self.has_partial_line = !chunk.ends_with('\n');
        }
        for line in self.current.push_lines(chunk) {
            self.completed_lines = self.completed_lines.saturating_add(1);
            if self.head.len() < LIVE_COMMAND_OUTPUT_MAX_LINES {
                self.head.push(line);
            } else {
                if self.tail.len() == LIVE_COMMAND_OUTPUT_MAX_LINES {
                    self.tail.pop_front();
                }
                self.tail.push_back(line);
            }
        }
    }

    pub(super) fn total_lines(&self) -> usize {
        self.completed_lines
            .saturating_add(usize::from(self.has_partial_line))
    }

    pub(super) fn retained_lines(&self) -> usize {
        if self.truncated {
            self.head
                .len()
                .saturating_add(self.tail.len())
                .saturating_add(usize::from(self.has_partial_line))
        } else {
            self.total_lines()
        }
    }

    /// Returns reverse-capable preview lines, abbreviating long lines even below the byte budget.
    pub(super) fn lines(&self) -> impl DoubleEndedIterator<Item = Cow<'_, str>> {
        if self.truncated {
            Either::Left(
                self.head
                    .iter()
                    .chain(self.tail.iter())
                    .map(|line| Cow::Borrowed(line.as_str()))
                    .chain(
                        self.has_partial_line
                            .then(|| Cow::Owned(self.current.clone().render())),
                    ),
            )
        } else {
            Either::Right(self.full_output.lines().map(|line| {
                let line = command_output_line(line);
                if line.len() <= LIVE_COMMAND_OUTPUT_MAX_LINE_BYTES {
                    line
                } else {
                    let mut truncated = PendingLine::default();
                    truncated.push_str(&line);
                    Cow::Owned(truncated.render())
                }
            }))
        }
    }

    /// Returns full visible transcript lines until truncated, then inserts the omitted-line marker.
    pub(super) fn transcript_lines(&self) -> impl Iterator<Item = Cow<'_, str>> {
        let omitted = self.total_lines().saturating_sub(self.retained_lines());
        if self.truncated {
            Either::Left(
                self.head
                    .iter()
                    .map(|line| Cow::Borrowed(line.as_str()))
                    .chain((omitted > 0).then(|| {
                        let noun = if omitted == 1 { "line" } else { "lines" };
                        Cow::Owned(format!("… +{omitted} {noun}"))
                    }))
                    .chain(self.tail.iter().map(|line| Cow::Borrowed(line.as_str())))
                    .chain(
                        self.has_partial_line
                            .then(|| Cow::Owned(self.current.clone().render())),
                    ),
            )
        } else {
            Either::Right(self.full_output.lines().map(command_output_line))
        }
    }
}

/// Bounded state for an unfinished row. Keep the write after the last CR
/// together across deltas, including any partial escape or grapheme.
#[derive(Clone, Debug, Default)]
pub(crate) struct PendingLine {
    previous: LiveCommandOutputLine,
    write: LiveCommandOutputLine,
    pending: String,
    cursor: Option<Sgr>,
    redrawn: bool,
    oversized_control: bool,
}

impl PendingLine {
    /// Yield completed rows lazily and keep the unfinished row for the next delta.
    pub(crate) fn push_lines(&mut self, chunk: &str) -> impl DoubleEndedIterator<Item = String> {
        let mut parts = chunk.split('\n');
        let partial = parts.next_back().unwrap_or_default();
        let first = parts.next().map(|part| (std::mem::take(self), part));
        self.push_str(partial);
        first
            .into_iter()
            .chain(parts.map(|part| (Self::default(), part)))
            .map(|(mut row, part)| {
                row.push_str(part);
                row.render()
            })
    }

    fn push_str(&mut self, mut text: &str) {
        // Merge-safety anchor: only complete plain writes after a CR share one cursor style.
        // Project their source together so we crop the older styled suffix just once.
        while !text.is_empty() {
            if self.cursor.is_some()
                && let Some((batch, rest)) = plain_redraw_batch(text)
            {
                self.buffer(&command_output_line(batch));
                text = rest;
            } else if let Some((write, rest)) = text.split_once('\r') {
                self.buffer(write);
                text = rest;
            } else {
                self.buffer(text);
                break;
            }
            self.finish_write();
        }
    }

    // Coalesce small deltas and keep incomplete controls until their terminator arrives.
    fn buffer(&mut self, mut text: &str) {
        if !text.is_empty()
            && let Some(cursor) = self.cursor.take()
        {
            self.write.restore(&cursor);
            self.redrawn = true;
        }
        while !text.is_empty() {
            let room = LIVE_COMMAND_OUTPUT_MAX_LINE_BYTES - self.pending.len();
            let n = text.floor_char_boundary(room.min(text.len()));
            self.pending.push_str(&text[..n]);
            text = &text[n..];
            if !text.is_empty() {
                self.flush(false);
            }
        }
    }

    fn flush(&mut self, finish: bool) {
        let mut raw = self.pending.as_str();
        while let Some(start) = raw.find('\x1b') {
            self.write.append(&raw[..start]);
            raw = &raw[start..];
            if raw.len() == 1 && !finish {
                break;
            }
            let osc = raw.starts_with("\x1b]");
            if !osc && !raw.starts_with("\x1b[") {
                raw = &raw[1..];
                continue;
            }
            let pattern = if osc { &*OSC } else { &*CSI };
            let Some(control) = pattern.find(raw).filter(|m| m.start() == 0) else {
                raw = &raw[1..];
                continue;
            };
            let code = control.as_str();
            let complete = if osc {
                code.ends_with('\x07') || code.ends_with("\x1b\\")
            } else {
                code.len() > 2 && matches!(code.as_bytes().last(), Some(b'@'..=b'~'))
            };
            if !complete && !finish {
                let start = self.pending.len() - raw.len();
                if code.len() >= LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES {
                    // Resume an oversized control from its introducer, not its payload.
                    let trailing_escape = usize::from(osc && code.ends_with('\x1b'));
                    let discarded = code.len() - 2 - trailing_escape;
                    self.write.skip(discarded, 0);
                    self.oversized_control = true;
                    self.pending.drain(start + 2..start + 2 + discarded);
                }
                self.pending.drain(..start);
                return;
            }
            match code {
                _ if std::mem::take(&mut self.oversized_control) => self.write.skip(code.len(), 0),
                "\x1b[K" | "\x1b[0K" => self.previous = LiveCommandOutputLine::default(),
                "\x1b[2K" => {
                    self.previous = LiveCommandOutputLine::default();
                    self.write.clear_at_cursor();
                }
                _ if osc || !complete => {
                    if code.len() > LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES {
                        self.write.skip(code.len(), 0);
                    }
                }
                _ => self.write.append(code),
            }
            raw = &raw[code.len()..];
        }
        // Merge-safety anchor: an erase can leave room in the head even when the raw buffer is full. Let the next chunk complete the last glyph before sealing the head.
        // Longer runs already end in the tail, where the next chunk can extend the glyph.
        let keep = if !finish && raw.len() <= LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES {
            raw.graphemes(true).next_back().map_or(0, str::len)
        } else {
            0
        };
        self.write.append(&raw[..raw.len() - keep]);
        self.pending.drain(..self.pending.len() - keep);
    }

    fn finish_write(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        self.flush(true);
        self.write.trim_tail();
        // The next write inherits the cursor, not styling at the end of an older suffix.
        self.cursor = Some(self.write.end_style.clone());
        self.previous.overwrite(std::mem::take(&mut self.write));
    }

    pub(crate) fn render(mut self) -> String {
        self.finish_write();
        self.previous.render(self.redrawn)
    }
}

fn plain_redraw_batch(text: &str) -> Option<(&str, &str)> {
    let mut end = 0;
    for (index, byte) in text
        .bytes()
        .take(LIVE_COMMAND_OUTPUT_MAX_LINE_BYTES)
        .enumerate()
    {
        match byte {
            b'\r' => end = index + 1,
            b' '..=b'~' => {}
            _ => break,
        }
    }
    (end > 0).then(|| text.split_at(end))
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Sgr(Vec<(String, Style)>);

impl Sgr {
    fn advance(&mut self, text: &str) {
        if text.contains('\x1b') {
            for control in CSI.find_iter(text) {
                apply_sgr(&mut self.0, control.as_str());
            }
        }
    }

    fn prefix(&self) -> String {
        self.0.iter().rev().map(|(code, _)| code.as_str()).collect()
    }
}

#[derive(Clone, Debug, Default)]
struct LiveCommandOutputLine {
    head: String,
    tail: String,
    gap_columns: usize,
    omitted_bytes: usize,
    unknown_bytes: bool,
    tail_style: Sgr,
    end_style: Sgr,
    variable_width: bool,
}

impl LiveCommandOutputLine {
    fn columns(&self) -> usize {
        project_write(&self.head, usize::MAX).0
            + self.gap_columns
            + project_write(&self.tail, usize::MAX).0
    }

    fn restore(&mut self, style: &Sgr) {
        if &self.end_style != style {
            if !self.end_style.0.is_empty() {
                self.append("\x1b[0m");
            }
            self.append(&style.prefix());
        }
    }

    fn clear_at_cursor(&mut self) {
        let columns = self.columns();
        let style = std::mem::take(&mut self.end_style);
        *self = Self::default();
        self.restore(&style);
        let retained = columns.min(LIVE_COMMAND_OUTPUT_MAX_LINE_BYTES);
        self.append(&" ".repeat(retained));
        self.omitted_bytes = columns - retained;
        self.gap_columns = self.omitted_bytes;
    }

    fn overwrite(&mut self, mut write: Self) {
        if self.head.is_empty() && self.tail.is_empty() && self.omitted_bytes == 0 {
            *self = write;
            return;
        }
        if write.head.is_empty() && write.tail.is_empty() && write.omitted_bytes == 0 {
            return;
        }
        if !self.variable_width && !write.variable_width {
            // Byte offsets equal columns, even across an omitted middle.
            let end = write.head.len() + write.omitted_bytes + write.tail.len();
            let tail_start = self.head.len() + self.omitted_bytes;
            if end >= tail_start + self.tail.len() {
                *self = write;
            } else {
                self.head.replace_range(..write.head.len(), &write.head);
                let overlap = end.saturating_sub(tail_start);
                self.tail
                    .replace_range(..overlap, &write.tail[write.tail.len() - overlap..]);
            }
            return;
        }

        // Merge-safety anchor: crop each retained window in the original row's coordinates.
        // The marker and its resets are presentation, not cells a later write can cover.
        let covered = write.columns();
        let head_end = write.append_suffix(&self.head, covered, Sgr::default());
        let tail_start = head_end + self.gap_columns;
        if covered < tail_start && self.gap_columns > 0 {
            let remaining = tail_start - covered.max(head_end);
            write.skip(self.omitted_bytes, remaining);
            write.unknown_bytes |= self.unknown_bytes || covered > head_end;
        }
        write.append_suffix(
            &self.tail,
            covered.saturating_sub(tail_start),
            self.tail_style.clone(),
        );
        write.trim_tail();
        *self = write;
    }

    fn append_suffix(&mut self, text: &str, covered: usize, mut style: Sgr) -> usize {
        let (columns, offset, suffix, _) = project_write(text, covered);
        if columns > covered {
            style.advance(&text[..offset]);
            self.restore(&style);
            self.append(&suffix);
        }
        columns
    }

    fn skip(&mut self, bytes: usize, columns: usize) {
        self.omitted_bytes += self.tail.len() + bytes;
        self.gap_columns += project_write(&self.tail, usize::MAX).0 + columns;
        self.tail.clear();
        self.tail_style = self.end_style.clone();
        self.variable_width = true;
    }

    fn append(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.variable_width |= !text.is_ascii() || text.contains(['\x1b', '\t']);
        let mut rest = text;
        if self.tail.is_empty() && self.omitted_bytes == 0 {
            let room = LIVE_COMMAND_OUTPUT_LINE_HEAD_BYTES - self.head.len();
            let cut = safe_cut(text, room.min(text.len()), false);
            self.head.push_str(&text[..cut]);
            self.end_style.advance(&text[..cut]);
            rest = &text[cut..];
            if rest.is_empty() {
                return;
            }
            self.tail_style = self.end_style.clone();
        }
        self.tail.push_str(rest);
        self.end_style.advance(rest);
        // Amortize moving the tail over an entire window of incoming text.
        if self.tail.len() >= 2 * LIVE_COMMAND_OUTPUT_LINE_TAIL_BYTES {
            self.trim_tail();
        }
    }

    fn trim_tail(&mut self) {
        if self.tail.len() > LIVE_COMMAND_OUTPUT_LINE_TAIL_BYTES {
            let cut = safe_cut(
                &self.tail,
                self.tail.len() - LIVE_COMMAND_OUTPUT_LINE_TAIL_BYTES,
                true,
            );
            let removed = &self.tail[..cut];
            self.omitted_bytes += cut;
            self.gap_columns += project_write(removed, usize::MAX).0;
            self.tail_style.advance(removed);
            self.tail.drain(..cut);
        }
    }

    fn marker(&self, redrawn: bool) -> String {
        if self.unknown_bytes {
            format!("... {} columns omitted ...", self.gap_columns)
        } else if self.gap_columns > 0 || !redrawn {
            format!("... {} bytes omitted ...", self.omitted_bytes)
        } else {
            String::new()
        }
    }

    fn render(mut self, redrawn: bool) -> String {
        if self.omitted_bytes > 0 {
            // Charge the marker and style restoration to the same 101-row budget.
            // Prefer the live tail if restoring a verbose style needs extra space.
            let mut marker = self.marker(redrawn);
            let mut prefix = self.tail_style.prefix();
            let room = MAX_RENDERED_LINE_BYTES - self.tail.len() - "\x1b[0m".len();
            while self.head.len() + marker.len() + prefix.len() > room {
                if self.head.is_empty() {
                    let cut = safe_cut(&prefix, prefix.len() + marker.len() - room, true);
                    prefix.drain(..cut);
                    break;
                }
                let cut = safe_cut(
                    &self.head,
                    room.saturating_sub(marker.len() + prefix.len()),
                    false,
                );
                self.omitted_bytes += self.head.len() - cut;
                self.gap_columns += project_write(&self.head[cut..], usize::MAX).0;
                self.head.truncate(cut);
                marker = self.marker(redrawn);
            }
            self.head.push_str("\x1b[0m");
            self.head.push_str(&marker);
            self.head.push_str(&prefix);
        }
        self.head.push_str(&self.tail);
        self.head
    }
}

fn safe_cut(text: &str, offset: usize, forward: bool) -> usize {
    let cut = if forward {
        text.ceil_char_boundary(offset)
    } else {
        text.floor_char_boundary(offset)
    };
    if cut == 0 || cut == text.len() {
        return cut;
    }
    if let Some(start) = text[..cut].rfind('\x1b')
        && let Some(control) = CSI.find_at(text, start)
        && control.start() == start
        && control.end() > cut
    {
        return if forward { control.end() } else { start };
    }
    // Measuring the halves of a joined emoji independently can count its columns twice.
    let mut cursor = GraphemeCursor::new(cut, text.len(), /*is_extended*/ true);
    if cursor.is_boundary(text, 0).expect("complete text window") {
        return cut;
    }
    if forward {
        cursor.next_boundary(text, 0)
    } else {
        cursor.prev_boundary(text, 0)
    }
    .expect("complete text window")
    .expect("a cut inside a grapheme has a boundary on either side")
}

#[cfg(test)]
#[path = "live_output_tests.rs"]
mod tests;
