//! Keep wrapped row counts for the current terminal width. Only the
//! logical lines intersecting the viewport reach Ratatui on a scroll.
use super::*;

struct Entry {
    kind: &'static str,
    body: String,
    selected: bool,
    lines: Vec<Line<'static>>,
    // Exclusive offsets within this message, including the separator.
    ends: Vec<usize>,
    start: usize,
}

#[derive(Default)]
pub(super) struct LayoutCache {
    width: u16,
    entries: Vec<Entry>,
    overflow: Option<usize>,
}

impl LayoutCache {
    pub(super) fn remove_prefix(&mut self, count: usize) {
        self.entries.drain(..count.min(self.entries.len()));
    }

    pub(super) fn scroll_up(&self, scroll: usize, rows: usize) -> usize {
        scroll.saturating_add(rows).min(self.overflow.unwrap_or(usize::MAX))
    }

    /// Keep the first visible message and row across draws. Prefix eviction
    /// leaves the surviving entries' old starts intact until measure runs.
    pub(super) fn reflow(
        &mut self,
        log: &[(&'static str, String)],
        width: u16,
        selected: Option<usize>,
        height: usize,
        scroll: &mut usize,
    ) -> usize {
        let anchor = self.overflow.filter(|_| *scroll > 0).map(|previous| {
            let top = previous.saturating_sub(*scroll);
            let index = self.entries.partition_point(|entry| entry.start <= top).saturating_sub(1);
            let row = self.entries.get(index).map_or(0, |entry| top.saturating_sub(entry.start));
            (index, row)
        });
        let overflow = self.measure(log, width, selected).saturating_sub(height);
        self.overflow = Some(overflow);
        if let Some((index, row)) = anchor {
            let top = self.entries.get(index).map_or(0, |entry| {
                let rows = entry.ends.last().copied().unwrap_or_default();
                entry.start + row.min(rows.saturating_sub(1))
            });
            *scroll = overflow.saturating_sub(top);
        } else {
            *scroll = (*scroll).min(overflow);
        }
        overflow
    }

    fn measure(&mut self, log: &[(&'static str, String)], width: u16, selected: Option<usize>) -> usize {
        if width != self.width {
            self.entries.clear();
            self.width = width;
        }
        self.entries.truncate(log.len());
        let mut total = 0;
        for (index, &(kind, ref body)) in log.iter().enumerate() {
            let highlighted = selected == Some(index);
            if let Some(entry) = self.entries.get_mut(index)
                && entry.kind == kind
                && entry.selected == highlighted
                && entry.body == *body
            {
                entry.start = total;
                total += entry.ends.last().copied().unwrap_or_default();
                continue;
            }
            let lines = format_entry(kind, body, highlighted, width);
            let start = total;
            let ends = line_ends(&lines, width);
            total += ends.last().copied().unwrap_or_default();
            let entry = Entry { kind, body: body.clone(), selected: highlighted, lines, ends, start };
            if index == self.entries.len() {
                self.entries.push(entry);
            } else {
                self.entries[index] = entry;
            }
        }
        total
    }

    // History and tool panels already supply styled lines. Keep one
    // entry so they share the chat's row index and viewport rendering.
    pub(super) fn panel(&mut self, lines: Vec<Line<'static>>, width: u16) -> usize {
        if width != self.width || self.entries.first().is_none_or(|entry| entry.lines != lines) {
            self.width = width;
            let ends = line_ends(&lines, width);
            self.entries =
                vec![Entry { kind: "panel", body: String::new(), selected: false, lines, ends, start: 0 }];
        }
        self.entries[0].ends.last().copied().unwrap_or_default()
    }

    pub(super) fn start(&self, index: usize) -> Option<usize> {
        self.entries.get(index).map(|entry| entry.start)
    }

    pub(super) fn viewport(&self, top: usize, height: usize) -> (Vec<Line<'static>>, u16) {
        let first = self.entries.partition_point(|entry| entry.start <= top).saturating_sub(1);
        let mut lines = Vec::new();
        let mut skip = 0;
        for entry in &self.entries[first..] {
            if entry.start >= top + height {
                break;
            }
            let before = top.saturating_sub(entry.start);
            let from = entry.ends.partition_point(|&end| end <= before);
            if lines.is_empty() {
                let prior = if from == 0 { 0 } else { entry.ends[from - 1] };
                skip = u16::try_from(before - prior).unwrap_or(u16::MAX);
            }
            for i in from..entry.lines.len() {
                lines.push(entry.lines[i].clone());
                if entry.start + entry.ends[i] >= top + height {
                    break;
                }
            }
        }
        (lines, skip)
    }
}

fn line_ends(lines: &[Line<'_>], width: u16) -> Vec<usize> {
    let mut total = 0;
    lines
        .iter()
        .map(|line| {
            // Printable ASCII and UTF-8 glyphs occupy at most their byte length.
            // Avoid constructing a word wrapper for lines guaranteed to fit.
            let bytes: usize = line.spans.iter().map(|span| span.content.len()).sum();
            total += if width > 0 && bytes <= usize::from(width) {
                1
            } else {
                Paragraph::new(line.clone()).wrap(Wrap { trim: false }).line_count(width)
            };
            total
        })
        .collect()
}

fn format_entry(kind: &str, body: &str, selected: bool, width: u16) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut style = match kind {
        "you" => Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        "tool" => Style::default().fg(Color::Magenta),
        "agent" => Style::default().fg(Color::LightBlue),
        "think" => Style::default().fg(THINKING).add_modifier(Modifier::ITALIC),
        "stat" => Style::default().fg(Color::DarkGray),
        "err" => Style::default().fg(Color::Red),
        _ => Style::default(),
    };
    if selected {
        style = style.bg(Color::Rgb(40, 44, 52)).add_modifier(Modifier::BOLD);
    }
    // A bar down the left of what somebody said, and of what went
    // wrong. Colour alone told these apart, which is a difference a
    // person has to remember rather than see — and on a screen of
    // wrapped paragraphs the eye needs an edge to find where a message
    // starts. The model's own words get none: they are the voice this
    // pane is for, and a marker on everything marks nothing.
    let gutter = match kind {
        "you" => Some(("▌ ", Style::default().fg(Color::Cyan))),
        "err" => Some(("▌ ", Style::default().fg(Color::Red))),
        "think" => Some(("┆ ", Style::default().fg(THINKING))),
        _ => None,
    };
    // The model's own words are the only ones with Markdown in them:
    // a tool line or a note is written here and says what it says.
    match gutter {
        // Wrapped here rather than by the paragraph, so the bar is on
        // every row of the block and not only its first: a marker that
        // stops after one line marks a line, and what is being marked
        // is a message. These are the kinds with no Markdown in them,
        // which is what makes wrapping them here safe.
        Some((bar, bar_style)) => {
            let room = width.saturating_sub(bar.chars().count() as u16) as usize;
            for line in wrapped(body, room.max(8)) {
                lines.push(Line::from(vec![Span::styled(bar, bar_style), Span::styled(line, style)]));
            }
        }
        None => match kind {
            "text" => lines.extend(answer(body, style)),
            _ => lines.extend(body.split('\n').map(|line| Line::from(Span::styled(line.to_string(), style)))),
        },
    }
    lines.push(Line::from(""));

    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::buffer::Buffer;
    use ratatui::widgets::Widget;

    #[test]
    fn panel_matches_full_render_after_scrolling_resize_and_replacement() {
        let mut scroll = PanelScroll::default();
        for (width, label) in [(12, "first"), (12, "second"), (24, "second")] {
            let outer = Rect::new(0, 0, width + 2, 5);
            let area = Rect::new(0, 0, width, 3);
            let lines = vec![
                Line::from(label),
                Line::from("строка words ".repeat(5)),
                Line::from(""),
                Line::from(Span::styled("end", Style::default().fg(Color::Red))),
            ];
            let full = Paragraph::new(lines.clone()).wrap(Wrap { trim: false });
            for top in 0..=full.line_count(width) {
                scroll.row = top;
                let visible = scroll.panel(lines.clone(), outer);
                let mut expected = Buffer::empty(area);
                let mut actual = Buffer::empty(area);
                let offset = top.min(full.line_count(width).saturating_sub(3));
                full.clone().scroll((offset as u16, 0)).render(area, &mut expected);
                visible.render(area, &mut actual);
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn reflow_preserves_top_item_across_eviction_resize_and_tail_pin() {
        let mut c = LayoutCache::default();
        let mut scroll = 0;
        let mut log: Vec<_> = (0..10).map(|i| ("stat", format!("word{i}"))).collect();
        assert_eq!(c.reflow(&log, 32, None, 4, &mut scroll), 16);
        scroll = 6;
        let overflow = c.reflow(&log, 32, None, 4, &mut scroll);
        assert_eq!(overflow - scroll, 10);
        c.remove_prefix(2);
        log.drain(..2);
        log.push(("stat", "word10".to_string()));
        let overflow = c.reflow(&log, 32, None, 3, &mut scroll);
        assert_eq!(overflow - scroll, 6);
        assert_eq!(c.viewport(overflow - scroll, 3).0[0].to_string(), "word5");

        log[0].1 = "long line ".repeat(20);
        let overflow = c.reflow(&log, 15, None, 5, &mut scroll);
        assert_eq!(c.viewport(overflow - scroll, 5).0[0].to_string(), "word5");
        scroll = 0;
        log.push(("stat", "latest".into()));
        c.reflow(&log, 32, None, 3, &mut scroll);
        assert_eq!(scroll, 0);
    }

    #[test]
    fn viewport_matches_full_paragraph_after_resize_stream_selection_and_eviction() {
        let mut layout = LayoutCache::default();
        let mut log = vec![
            ("you", "Read 文件 🙂\n\nand explain the result".to_string()),
            ("think", "Compare words and переносы строк".to_string()),
            ("tool", "read_file  first\n  result".to_string()),
            ("text", "# Title\n- **bold** and inline \x60code\x60\n\nlong".to_string()),
        ];
        for (width, selected) in [(31, None), (31, Some(2)), (9, None), (9, Some(2)), (17, None)] {
            if selected.is_some() {
                log[3].1.push_str(" streamed response with more words");
            }
            if width == 17 {
                layout.remove_prefix(1);
                log.remove(0);
            }
            let total = layout.measure(&log, width, selected);
            let all = log
                .iter()
                .enumerate()
                .flat_map(|(i, (kind, body))| format_entry(kind, body, selected == Some(i), width))
                .collect::<Vec<_>>();
            let full = Paragraph::new(all).wrap(Wrap { trim: false });
            assert_eq!(total, full.line_count(width));
            let area = Rect::new(0, 0, width, 4);
            for top in 0..total {
                let (lines, skip) = layout.viewport(top, 4);
                let mut expected = Buffer::empty(area);
                full.clone().scroll((top as u16, 0)).render(area, &mut expected);
                let mut actual = Buffer::empty(area);
                Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((skip, 0)).render(area, &mut actual);
                assert_eq!(actual, expected, "width {width}, top {top}");
            }
        }
    }

    #[test]
    fn scrollback_can_reach_beyond_the_paragraph_offset_limit() {
        let log = vec![("stat", "x\n".repeat(65536)), ("text", "latest".to_string())];
        let mut layout = LayoutCache::default();
        let total = layout.measure(&log, 32, None);
        let (lines, skip) = layout.viewport(total - 2, 2);
        assert_eq!(skip, 0);
        assert_eq!(lines[0].to_string(), "latest");
        assert_eq!(lines.len(), 2);
    }
}
