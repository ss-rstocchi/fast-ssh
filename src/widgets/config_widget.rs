use crate::{
    app::{App, ConfigDisplayMode as ConfigMode},
    get_theme,
    ssh_config_store::SshGroupItem,
};
use std::io::Stdout;
use tui::{
    backend::CrosstermBackend,
    layout::Rect,
    style::{Modifier, Style},
    text::{Span, Spans},
    widgets::{Paragraph, Wrap},
    Frame,
};
use unicode_width::UnicodeWidthChar;

use super::block;

pub struct ConfigWidget {}

impl ConfigWidget {
    pub fn render(app: &mut App, area: Rect, frame: &mut Frame<CrosstermBackend<Stdout>>) {
        let block = block::new(" Configuration ");
        // Inside the block borders
        let inner_width = area.width.saturating_sub(2);
        let inner_height = area.height.saturating_sub(2);

        let (visible_lines, clamped_offset, sub_offset) = match app.config_display_mode {
            ConfigMode::Selected => {
                let lines = ConfigWidget::lines_for_selected_mode(app);
                let total_rows = ConfigWidget::wrapped_height(&lines, inner_width);
                let max_offset = total_rows.saturating_sub(inner_height);
                let offset = app.config_paragraph_offset.min(max_offset);
                (lines, offset, offset)
            }
            ConfigMode::Global => {
                let all_lines = ConfigWidget::global_lines(app);
                let (slice, offset, sub_offset) = ConfigWidget::visible_global_slice(
                    all_lines,
                    app.config_paragraph_offset,
                    inner_width,
                    inner_height,
                );
                let borrowed = slice
                    .iter()
                    .map(|spans| {
                        Spans::from(
                            spans
                                .0
                                .iter()
                                .map(|span| Span::styled(span.content.as_ref(), span.style))
                                .collect::<Vec<_>>(),
                        )
                    })
                    .collect();
                (borrowed, offset, sub_offset)
            }
        };

        let paragraph = Paragraph::new(visible_lines)
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((sub_offset, 0));
        frame.render_widget(paragraph, area);

        app.config_paragraph_offset = clamped_offset;
    }

    /// Slices `all_lines` to only the entries that overlap `[offset, offset + inner_height)`,
    /// returning `(slice, clamped_offset, sub_offset)` so Global mode never clones or
    /// wraps thousands of off-screen lines per frame.
    fn visible_global_slice<'a>(
        all_lines: &'a [Spans<'static>],
        requested_offset: u16,
        inner_width: u16,
        inner_height: u16,
    ) -> (&'a [Spans<'static>], u16, u16) {
        let width = usize::from(inner_width.max(1));
        let total_rows: usize = all_lines
            .iter()
            .map(|line| ConfigWidget::wrapped_line_height(line, width))
            .sum();
        let max_offset = total_rows
            .saturating_sub(usize::from(inner_height))
            .min(usize::from(u16::MAX)) as u16;
        let offset = requested_offset.min(max_offset);

        if inner_height == 0 || all_lines.is_empty() {
            return (&[], offset, 0);
        }

        let target_start = usize::from(offset);
        let target_end = target_start + usize::from(inner_height);

        let mut row = 0usize;
        let mut start_idx = all_lines.len();
        let mut start_row = 0usize;
        let mut end_idx = all_lines.len();

        for (idx, line) in all_lines.iter().enumerate() {
            let h = ConfigWidget::wrapped_line_height(line, width);
            if start_idx == all_lines.len() && row + h > target_start {
                start_idx = idx;
                start_row = row;
            }
            row += h;
            if row >= target_end {
                end_idx = idx + 1;
                break;
            }
        }

        if start_idx >= end_idx {
            return (&[], offset, 0);
        }

        let sub_offset = (target_start - start_row).min(usize::from(u16::MAX)) as u16;
        (&all_lines[start_idx..end_idx], offset, sub_offset)
    }

    /// Rendered height of `lines` word-wrapped to `width`.
    fn wrapped_height(lines: &[Spans], width: u16) -> u16 {
        let width = usize::from(width.max(1));
        let rows: usize = lines
            .iter()
            .map(|line| ConfigWidget::wrapped_line_height(line, width))
            .sum();
        rows.min(usize::from(u16::MAX)) as u16
    }

    /// Number of terminal rows `line` occupies when word-wrapped (`trim: false`)
    /// to `width` columns.
    fn wrapped_line_height(line: &Spans, width: usize) -> usize {
        if line.width() <= width {
            return 1;
        }

        let mut rows = 1usize;
        let mut cur_width = 0usize;
        let mut width_at_last_word_end = 0usize;
        let mut has_word_break = false;
        let mut prev_ws = false;

        for span in &line.0 {
            for ch in span.content.chars() {
                if ch == '\n' {
                    rows += 1;
                    cur_width = 0;
                    width_at_last_word_end = 0;
                    has_word_break = false;
                    prev_ws = false;
                    continue;
                }

                let ch_width = ch.width().unwrap_or(0);
                if ch_width > width {
                    continue;
                }

                let is_ws = ch.is_whitespace() && ch != '\u{00a0}';
                if is_ws && !prev_ws {
                    width_at_last_word_end = cur_width;
                    has_word_break = true;
                }

                cur_width += ch_width;
                if cur_width > width {
                    rows += 1;
                    if has_word_break && width_at_last_word_end > 0 {
                        // Carry the overflowing word onto the next row, dropping
                        // the separating whitespace.
                        cur_width = if is_ws {
                            0
                        } else {
                            cur_width.saturating_sub(width_at_last_word_end + 1)
                        };
                    } else {
                        cur_width = ch_width;
                    }
                    width_at_last_word_end = 0;
                    has_word_break = false;
                }
                prev_ws = is_ws;
            }
        }

        rows
    }

    fn global_lines(app: &App) -> &[Spans<'static>] {
        // The global view is static for the whole session, so build it once
        // instead of re-formatting every host on every frame.
        app.global_config_spans.get_or_init(|| {
            app.get_all_items_except_recents()
                .into_iter()
                .flat_map(ConfigWidget::ssh_group_item_to_owned_spans)
                .collect()
        })
    }

    fn lines_for_selected_mode(app: &App) -> Vec<Spans<'_>> {
        match app.get_selected_item() {
            Some(item) => ConfigWidget::ssh_group_item_to_spans(item),
            None => vec![Spans::from(Span::styled(
                "No item selected.",
                Style::default()
                    .fg(get_theme().text_secondary())
                    .add_modifier(Modifier::BOLD),
            ))],
        }
    }

    fn ssh_group_item_to_owned_spans(config: &SshGroupItem) -> Vec<Spans<'static>> {
        ConfigWidget::ssh_group_item_to_spans(config)
            .into_iter()
            .map(|spans| {
                Spans::from(
                    spans
                        .0
                        .into_iter()
                        .map(|span| Span::styled(span.content.into_owned(), span.style))
                        .collect::<Vec<_>>(),
                )
            })
            .collect()
    }

    fn ssh_group_item_to_spans(config: &SshGroupItem) -> Vec<Spans<'_>> {
        let theme = get_theme();
        let mut spans = Vec::new();

        if let Some(group) = config.group() {
            spans.push(Spans::from(vec![
                Span::styled("Host ", Style::default().fg(theme.text_primary())),
                Span::styled(&config.name, Style::default().fg(theme.text_secondary())),
            ]));
            spans.push(Spans::from(vec![
                Span::styled("  Group ", Style::default().fg(theme.text_primary())),
                Span::styled(
                    group.replace('_', " "),
                    Style::default().fg(theme.text_secondary()),
                ),
            ]));
        } else {
            spans.push(Spans::from(vec![
                Span::styled("Host ", Style::default().fg(theme.text_primary())),
                Span::styled(
                    &config.full_name,
                    Style::default().fg(theme.text_secondary()),
                ),
            ]));
        }

        config.host_config.iter().for_each(|(key, value)| {
            spans.push(Spans::from(vec![
                Span::styled("  ", Style::default().fg(theme.text_primary())),
                Span::styled(key, Style::default().fg(theme.text_primary())),
                Span::styled(" ", Style::default().fg(theme.text_secondary())),
                Span::styled(value, Style::default().fg(theme.text_secondary())),
            ]));
        });

        if let Some(comment) = &config.comment {
            spans.push(Spans::from(vec![Span::styled(
                "  Notes",
                Style::default().fg(theme.text_primary()),
            )]));

            for line in comment.lines() {
                spans.push(Spans::from(vec![
                    Span::styled("    ", Style::default().fg(theme.text_primary())),
                    Span::styled(line, Style::default().fg(theme.text_secondary())),
                ]));
            }
        }

        spans.push(Spans::from(""));

        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wrapped_line_height_handles_multi_word_wrapping() {
        // Ten 11-char words separated by spaces in a 20-col pane: each word
        // must sit on its own row (11 + 1 + 11 = 23 > 20).
        let line = Spans::from(["aaaaaaaaaaa"; 10].join(" "));
        assert_eq!(ConfigWidget::wrapped_line_height(&line, 20), 10);

        // Short line fits in 1 row
        assert_eq!(
            ConfigWidget::wrapped_line_height(&Spans::from("short"), 20),
            1
        );
        // Empty separator line takes 1 row (no double newline)
        assert_eq!(ConfigWidget::wrapped_line_height(&Spans::from(""), 20), 1);
    }

    #[test]
    fn test_visible_global_slice_windows_lines_and_clamps_offset() {
        let lines: Vec<Spans<'static>> = (0..10)
            .map(|i| Spans::from(format!("line {i}")))
            .collect();

        let (slice, offset, sub) = ConfigWidget::visible_global_slice(&lines, 3, 20, 4);
        assert_eq!(offset, 3);
        assert_eq!(sub, 0);
        assert_eq!(slice.len(), 4);

        // Request past the end clamps to total - inner_height = 6
        let (slice, offset, sub) = ConfigWidget::visible_global_slice(&lines, 99, 20, 4);
        assert_eq!(offset, 6);
        assert_eq!(sub, 0);
        assert_eq!(slice.len(), 4);
    }
}
