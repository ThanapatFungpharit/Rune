//! The frame every view is drawn in: pane header bars, the divider between
//! panes, small labels ("pills") and the one frame all overlays share, so
//! the screens look alike and change together.
//!
//! Main panes have no box around them: a header bar (a row on `surface`)
//! names each one and marks the focused pane with an accent edge, a thin
//! divider separates them. Overlays float in a rounded accent box whose
//! title is a breadcrumb (`Settings › Plugins › x`: the last part bold) and
//! whose bottom edge carries the overlay's keys, with one column of padding
//! inside.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::{ellipsize, theme};

/// What a header bar starts with: an accent edge when its pane has the keys.
const EDGE: &str = "▎";

/// A pane's header bar on row `area.y`: `title` (bold; brighter while
/// `focused`), then `sub` in muted text, and `right` against the right edge.
/// The title is shortened before the right part is dropped.
pub fn header(f: &mut Frame, area: Rect, title: &str, sub: &str, right: Vec<Span<'static>>, focused: bool) {
    let t = theme::t();
    let row = Rect { height: 1, ..area };
    if row.width == 0 || area.height == 0 {
        return;
    }
    let bar = Style::new().bg(t.surface);
    let (edge, title_style) = if focused {
        (Style::new().fg(t.accent), Style::new().fg(t.text).bold())
    } else {
        (Style::new().fg(t.surface), Style::new().fg(t.muted).bold())
    };
    let width = row.width as usize;
    let mut right_w: usize = right.iter().map(Span::width).sum();
    // The title keeps at least a few columns; the right part goes first.
    let right = if right_w + 8 > width {
        right_w = 0;
        Vec::new()
    } else {
        right
    };
    let room = width.saturating_sub(right_w + EDGE.width() + 1);
    let title = ellipsize(title, room);
    let sub = ellipsize(sub, room.saturating_sub(title.width()));
    let used = EDGE.width() + title.width() + sub.width();
    let mut spans = vec![
        Span::styled(EDGE, edge),
        Span::styled(title, title_style),
        Span::styled(sub, Style::new().fg(t.muted)),
        Span::raw(" ".repeat(width.saturating_sub(used + right_w))),
    ];
    spans.extend(right);
    f.render_widget(Paragraph::new(Line::from(spans)).style(bar), row);
}

/// The thin line between the chat list and the conversation, in column `x`.
pub fn divider(f: &mut Frame, x: u16, area: Rect) {
    if !(area.x..area.right()).contains(&x) {
        return;
    }
    let style = Style::new().fg(theme::t().border);
    let lines: Vec<Line> = (0..area.height).map(|_| Line::styled("│", style)).collect();
    f.render_widget(Paragraph::new(lines), Rect::new(x, area.y, 1, area.height));
}

/// A horizontal rule across `area`'s first row, with `label` (muted) at its
/// left after a short lead, as in `── pinned ─────`.
pub fn rule(label: &str, width: usize) -> Line<'static> {
    let t = theme::t();
    if label.is_empty() {
        return Line::styled("─".repeat(width), Style::new().fg(t.border));
    }
    let label = ellipsize(label, width.saturating_sub(4));
    let rest = width.saturating_sub(label.width() + 4);
    Line::from(vec![
        Span::styled("── ", Style::new().fg(t.border)),
        Span::styled(label, Style::new().fg(t.muted)),
        Span::styled(format!(" {}", "─".repeat(rest)), Style::new().fg(t.border)),
    ])
}

/// A short label on a filled background: ` text `.
pub fn pill(text: &str, fg: Color, bg: Color) -> Span<'static> {
    Span::styled(format!(" {text} "), Style::new().fg(fg).bg(bg).bold())
}

/// The accent pill (unread counts, the "jump to unread" markers).
pub fn accent_pill(text: &str) -> Span<'static> {
    let t = theme::t();
    pill(text, t.on_accent, t.accent)
}

/// The warning pill (read receipts off, newer messages below).
pub fn warn_pill(text: &str) -> Span<'static> {
    pill(text, theme::t().on_warn, theme::t().warn_fill)
}

/// An overlay title as a breadcrumb: the parts before the last ` › ` muted,
/// the last one bold.
fn crumbs(title: &str) -> Line<'static> {
    let t = theme::t();
    let title = title.trim();
    let mut spans = vec![Span::raw(" ")];
    match title.rsplit_once(" › ") {
        Some((path, last)) => {
            spans.push(Span::styled(format!("{path} › "), Style::new().fg(t.muted)));
            spans.push(Span::styled(last.to_owned(), Style::new().fg(t.text).bold()));
        }
        None => spans.push(Span::styled(title.to_owned(), Style::new().fg(t.text).bold())),
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

/// Draw an overlay's frame in `r` (blanking what is under it, see
/// [`crate::picture::cover`]) and return the area inside it for its content.
/// `hint` is the overlay's keys, already fitted by the caller or not.
pub fn overlay(f: &mut Frame, r: Rect, title: &str, hint: &str) -> Rect {
    crate::picture::cover(f, r);
    let t = theme::t();
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(t.accent))
        .title(crumbs(title))
        .title_bottom(crate::frame_hint(hint, r));
    // Room to breathe when there is room at all.
    if r.width >= 24 {
        block = block.padding(Padding::horizontal(1));
    }
    let inner = block.inner(r);
    f.render_widget(block, r);
    inner
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn breadcrumb_bolds_the_last_part() {
        let l = crumbs(" ⚙ Settings › Plugins › Snippets ");
        assert_eq!(text(&l), " ⚙ Settings › Plugins › Snippets ");
        assert_eq!(l.spans[2].content, "Snippets");
        assert_eq!(text(&crumbs("Profile")), " Profile ");
    }

    #[test]
    fn rules_fill_the_width() {
        for w in 0..40 {
            assert!(rule("pinned · Work", w).width() <= w.max(4), "{w}");
        }
        assert_eq!(rule("pinned", 20).width(), 20);
        assert_eq!(rule("", 7).width(), 7);
    }

    #[test]
    fn headers_fit_any_width() {
        for w in 0..60 {
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w.max(1), 2)).unwrap();
            term.draw(|f| {
                header(
                    f,
                    Rect::new(0, 0, w, 2),
                    "A rather long chat name",
                    " · typing…",
                    vec![accent_pill("▲ 3 unread")],
                    true,
                )
            })
            .unwrap();
        }
    }
}
