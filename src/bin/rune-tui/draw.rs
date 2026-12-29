//! Drawing the main views: the chat list, the conversation, the message
//! line, the media viewer and the status line, layered under any open
//! overlay (`draw_layers`).

use std::borrow::Cow;

use crate::*;

pub fn hhmm(ms: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_millis_opt(ms).single() {
        Some(t) if t.date_naive() == chrono::Local::now().date_naive() => t.format("%H:%M").to_string(),
        Some(t) => t.format("%d/%m %H:%M").to_string(),
        None => String::new(),
    }
}

/// The time of day for a message (its day is on the separator above it).
pub fn clock(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map_or(String::new(), |t| t.format("%H:%M").to_string())
}

/// The local calendar day of a time, for day separators and grouping.
pub fn day_of(ms: i64) -> Option<chrono::NaiveDate> {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_millis_opt(ms)
        .single()
        .map(|t| t.date_naive())
}

/// A day separator's text: Today, Yesterday, a weekday this week, else a date.
pub fn day_label(ms: i64) -> String {
    let Some(day) = day_of(ms) else {
        return String::new();
    };
    let today = chrono::Local::now().date_naive();
    match (today - day).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => day.format("%A").to_string(),
        _ if chrono::Datelike::year(&day) == chrono::Datelike::year(&today) => {
            day.format("%a %-d %b").to_string()
        }
        _ => day.format("%-d %b %Y").to_string(),
    }
}

/// Messages from one sender less than this apart are drawn as one block.
pub const GROUP_GAP_MS: i64 = 5 * 60 * 1000;

/// Rows per chat-list entry: name, preview, spacer.
pub const CHAT_ROW_H: u16 = 3;

/// Column (inside the list) where entry text starts: accent bar + 4-wide avatar.
const CHAT_TEXT_X: u16 = 5;

/// Compact timestamp for the chat list: time today, "Yesterday", weekday this week, else a date.
pub fn chat_time(ms: i64) -> String {
    use chrono::TimeZone;
    if ms <= 0 {
        return String::new();
    }
    let Some(t) = chrono::Local.timestamp_millis_opt(ms).single() else {
        return String::new();
    };
    let days = (chrono::Local::now().date_naive() - t.date_naive()).num_days();
    match days {
        ..=0 => t.format("%H:%M").to_string(),
        1 => "Yesterday".into(),
        2..=6 => t.format("%a").to_string(),
        _ => t.format("%d/%m/%y").to_string(),
    }
}

/// The accent bar at the left of a chat-list row.
fn row_bar(selected: bool, focused: bool) -> Span<'static> {
    match (selected, focused) {
        (true, true) => Span::styled("▌", Style::new().fg(theme::t().accent)),
        (true, false) => Span::styled("▌", Style::new().fg(theme::t().muted)),
        _ => Span::raw(" "),
    }
}

/// A chat-list row's avatar tile (top and bottom line): blank when the
/// picture is loaded (it is drawn over it), else a coloured monogram.
fn row_tile(mid: &str, name: &str, picture: bool) -> (Span<'static>, Span<'static>) {
    if picture {
        return (Span::raw("    "), Span::raw("    "));
    }
    let tile = Style::new().fg(Color::White).bg(monogram_color(mid)).bold();
    let initial: String = name
        .chars()
        .find(|ch| ch.width().unwrap_or(0) > 0)
        .map(|ch| ch.to_uppercase().collect())
        .unwrap_or_else(|| "?".into());
    let iw = initial.width().min(4);
    let left = (4 - iw) / 2;
    let top = format!("{}{initial}{}", " ".repeat(left), " ".repeat(4 - iw - left));
    (Span::styled(top, tile), Span::styled("    ", tile))
}

/// `text` as spans in `base`, with what the query words match highlighted.
pub fn highlighted(text: &str, words: &[String], base: Style) -> Vec<Span<'static>> {
    let mut marks: Vec<std::ops::Range<usize>> = words
        .iter()
        // The text went through `ellipsize`, so the words must be spelled the same way.
        .flat_map(|w| find_word(text, &cell_safe(w)))
        .map(|(r, _)| r)
        .collect();
    marks.sort_by_key(|r| r.start);
    let mark = base.fg(theme::t().warn).underlined();
    let mut spans = Vec::new();
    let mut at = 0;
    for r in marks {
        let start = r.start.max(at);
        if start >= r.end {
            continue;
        }
        if start > at {
            spans.push(Span::styled(text[at..start].to_owned(), base));
        }
        spans.push(Span::styled(text[start..r.end].to_owned(), mark));
        at = r.end;
    }
    if at < text.len() || spans.is_empty() {
        spans.push(Span::styled(text[at..].to_owned(), base));
    }
    spans
}

/// Stable background colour for a chat's monogram tile.
fn monogram_color(mid: &str) -> Color {
    let tiles = &theme::t().tiles;
    let h = mid
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
    tiles[h as usize % tiles.len()]
}

/// The emoji drawn for a reaction: Unicode where there is one, ✨ for other LINE emoji.
pub fn reaction_glyph(kind: &ReactionKind) -> &'static str {
    kind.emoji().unwrap_or(match kind {
        ReactionKind::Predefined(_) => "•",
        ReactionKind::Paid { .. } => "✨",
    })
}

/// The character a key types, if it types one (no Ctrl/Alt chords).
/// A status saying something went wrong (shown in red).
/// The status line's two parts within `width` columns: the status message (padded,
/// `None` when there is none) and the key hint. The hint's first entry (how to get
/// help) keeps its room, so a long message is shortened before it; the other
/// entries take what is left, whole or not at all (`keymap::fit_hint`).
fn status_line(status: &str, hint: &str, width: usize) -> (Option<String>, String) {
    if status.is_empty() {
        return (None, keymap::fit_hint(hint, width));
    }
    let help_w = hint.split(keymap::HINT_SEP).next().unwrap_or("").width();
    // The message's padding and the gap after it take 3 columns.
    let message_room = width
        .saturating_sub(help_w + 3)
        .max(width.min(12).saturating_sub(3));
    let message = format!(" {} ", ellipsize(status, message_room));
    let left = width.saturating_sub(message.width() + 1);
    (Some(message), keymap::fit_hint(hint, left))
}

/// A frame's bottom title for `hint`, fitted between the corners of `frame`.
pub fn frame_hint(hint: &str, frame: Rect) -> Span<'static> {
    let fitted = keymap::fit_hint(hint.trim(), frame.width.saturating_sub(4) as usize);
    if fitted.is_empty() {
        return Span::raw("");
    }
    Span::styled(format!(" {fitted} "), theme::muted())
}

pub fn status_is_error(status: &str) -> bool {
    let s = status.to_lowercase();
    [
        "could not",
        "couldn't",
        "cannot",
        "can't",
        "failed",
        "not sent",
        "not confirmed",
        "error",
        "no such",
    ]
    .iter()
    .any(|w| s.contains(w))
}

pub fn sender_color(mid: &str) -> Color {
    let senders = &theme::t().senders;
    let h = mid
        .bytes()
        .fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    senders[(h as usize) % senders.len()]
}

/// A bubble whose rows are counted but not laid out yet (see `draw_conversation`).
struct LaterBubble<'a> {
    row: usize,
    height: usize,
    text: Cow<'a, str>,
    max_w: usize,
    mine: bool,
    look: Look,
}

impl App {
    pub fn draw(&mut self, f: &mut Frame) {
        // Pictures not drawn lately make room once over their budgets.
        self.thumbs.new_frame();
        self.sticker_pics.new_frame();
        self.file_previews.new_frame();
        // Pictures under an open overlay must know what covers them before
        // they are drawn (only graphics care: text cells stack by themselves).
        let layered = self.picker.is_some() && self.overlay_open();
        picture::compose(f, layered, |f| self.draw_layers(f));
        split_spacing_marks(f.buffer_mut());
    }

    fn overlay_open(&self) -> bool {
        self.modal.is_some() || !self.profile.is_empty() || self.viewer.is_some()
    }

    /// Everything on screen, bottom layer first. Runs twice per frame while
    /// an overlay is open (see [`picture::compose`]).
    fn draw_layers(&mut self, f: &mut Frame) {
        picture::layer(Layer::Base);
        if layout::too_small(f.area()) {
            self.hit = HitAreas::default();
            let msg = format!("Window too small — at least {}×{}", layout::MIN_W, layout::MIN_H);
            f.render_widget(
                Paragraph::new(msg)
                    .style(theme::muted())
                    .wrap(ratatui::widgets::Wrap { trim: true }),
                f.area(),
            );
            return;
        }
        let [main, status] = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(f.area());
        // Side by side when there is room, else the pane that has the keys.
        let chat_first = self.open.is_some() && self.focus != Focus::Chats;
        let panes = layout::panes(main, chat_first);
        match panes.list {
            // Beside a conversation the list's last column is the divider.
            Some(left) if panes.chat.is_some() && left.width > 1 => {
                chrome::divider(f, left.right() - 1, left);
                self.draw_chats(
                    f,
                    Rect {
                        width: left.width - 1,
                        ..left
                    },
                );
            }
            Some(left) => self.draw_chats(f, left),
            None => self.hit.clear_list(),
        }
        match panes.chat {
            Some(right) => {
                let rows = self.input.rows(composer_text_w(right.width)).len();
                let max_rows = (right.height / 3).clamp(1, INPUT_MAX_ROWS);
                // The field's rows and the rule (or reply line) above them.
                let input_h = (rows as u16).clamp(1, max_rows) + 1;
                let [conv, input] =
                    Layout::vertical([Constraint::Min(3), Constraint::Length(input_h)]).areas(right);
                self.draw_conversation(f, conv);
                self.draw_input(f, input);
            }
            None => self.hit.clear_chat(),
        }
        // Overlays show their own keys on their frame; the status line then
        // only says how to get help, so nothing is listed twice.
        let overlay = self.overlay_open();
        let help = keymap::help_key(self.key_context());
        let hint = match (!overlay).then(|| self.hint()) {
            // While a modifier is held, only what it reaches.
            Some(keys) if !keymap::held().is_empty() => keys,
            Some(keys) if !keys.is_empty() => format!("{help}{}{keys}", keymap::HINT_SEP),
            _ => help.to_owned(),
        };
        // Lasting states sit on the right; the message and the keys take the rest.
        let badges = self.status_badges();
        let badges_w: usize = badges.iter().map(Span::width).sum();
        let room = (status.width as usize).saturating_sub(badges_w + usize::from(badges_w > 0));
        let badges = if room < 12 { Vec::new() } else { badges };
        let room = if badges.is_empty() {
            status.width as usize
        } else {
            room
        };
        let (message, hint) = status_line(&self.status, &hint, room);
        let mut spans = Vec::with_capacity(4);
        if let Some(message) = message {
            // Failures stand out from progress and confirmations.
            let t = theme::t();
            let (fg, bg) = if status_is_error(&self.status) {
                (t.on_danger, t.danger)
            } else {
                (t.on_accent, t.accent)
            };
            spans.push(Span::styled(message, Style::new().fg(fg).bg(bg)));
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(hint, theme::muted()));
        let used: usize = spans.iter().map(Span::width).sum();
        if !badges.is_empty() {
            spans.push(Span::raw(
                " ".repeat((status.width as usize).saturating_sub(used + badges_w)),
            ));
            spans.extend(badges);
        }
        f.render_widget(Paragraph::new(Line::from(spans)), status);
        self.hit.viewer = None;
        self.hit.profile = None;
        if self.viewer.is_some() {
            picture::layer(Layer::Viewer);
            self.draw_viewer(f, main);
        }
        if !self.profile.is_empty() {
            picture::layer(Layer::Profile);
            self.draw_profile(f, main);
        }
        if self.modal.is_some() {
            picture::layer(Layer::Modal);
            self.draw_modal(f, main);
        } else {
            self.hit.modal = None;
        }
    }

    fn draw_viewer(&mut self, f: &mut Frame, area: Rect) {
        let Some(id) = self.viewer.clone() else { return };
        let area = layout::sheet(area, u16::MAX);
        self.hit.viewer = Some(area);
        // Links behind the viewer are covered now.
        self.hit.links.clear();
        let qr = self.qr.get(&id).cloned().unwrap_or_default();
        let msg = self.open_messages().iter().find(|m| m.id == id).cloned();
        let title = match &msg {
            Some(m) => {
                let text = m.text.replace(['\r', '\n'], " ");
                format!(" {} · {} · {} ", self.name(&m.from), hhmm(m.time), text.trim())
            }
            None => " media ".into(),
        };
        let hint = keymap::hint(keymap::Ctx::Viewer, |cmd| self.available(cmd));
        let title = ellipsize(title.trim(), area.width.saturating_sub(4) as usize);
        let inner = chrome::overlay(f, area, &title, &hint);
        match self.full.get_mut(&id) {
            Some(Load::Ready(media)) => {
                let mut info = format!("{} · {:.1} KB", media.file_name, media.data.len() as f64 / 1024.0);
                if let Some(n) = &media.note {
                    info = format!("{info} · {n}");
                }
                let qr_h = qr.len().min(3) as u16;
                let [head, codes, body] = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Length(qr_h),
                    Constraint::Min(1),
                ])
                .areas(inner);
                f.render_widget(Paragraph::new(info).style(theme::muted()), head);
                for (i, code) in qr.iter().take(3).enumerate() {
                    let y = codes.y + i as u16;
                    let label = "▣ QR  ";
                    let line = if links::is_web_link(code) {
                        let x = codes.x + label.width() as u16;
                        let w = (code.width() as u16).min(codes.width.saturating_sub(label.width() as u16));
                        self.hit
                            .links
                            .push((Rect::new(x, y, w, 1), code.trim().to_owned()));
                        Line::from(vec![
                            Span::styled(label, Style::new().fg(theme::t().accent).bold()),
                            Span::styled(code.clone(), Style::new().fg(theme::t().link).underlined()),
                        ])
                    } else {
                        Line::from(vec![
                            Span::styled(label, Style::new().fg(theme::t().accent).bold()),
                            Span::raw(code.replace('\n', " ")),
                        ])
                    };
                    f.render_widget(Paragraph::new(line), Rect::new(codes.x, y, codes.width, 1));
                }
                match media.picture.as_mut() {
                    Some(pic) => {
                        let size = pic.size_for(body.as_size());
                        let [h] = Layout::horizontal([Constraint::Length(size.width)])
                            .flex(Flex::Center)
                            .areas(body);
                        let [r] = Layout::vertical([Constraint::Length(size.height)])
                            .flex(Flex::Center)
                            .areas(h);
                        pic.render(f, r, size, 0, self.cell_mode, VIEW_FILTER);
                    }
                    None => {
                        let text = "No preview for this kind of media.\n\nPress s to save it to ~/Downloads/rune, or o to open it with your system's app.";
                        f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), body);
                    }
                }
            }
            Some(Load::Failed(e)) => {
                f.render_widget(
                    Paragraph::new(format!("Could not download: {e}")).wrap(Wrap { trim: false }),
                    inner,
                );
            }
            _ => f.render_widget(Paragraph::new("downloading…").style(theme::muted()), inner),
        }
    }

    /// Lasting states on the right of the status line: read receipts off
    /// (so reading never marks anything by surprise).
    fn status_badges(&self) -> Vec<Span<'static>> {
        let mut badges = Vec::new();
        if !self.read_receipts() {
            badges.push(chrome::warn_pill("◌ receipts off"));
        }
        badges
    }

    /// A search result for a friend who has no chat listed: Enter starts one.
    fn friend_item(
        &self,
        mid: &str,
        words: &[String],
        is_sel: bool,
        focused: bool,
        text_w: usize,
        avatars: &HashSet<String>,
    ) -> ListItem<'static> {
        let name = self.name(mid);
        let bar = row_bar(is_sel, focused);
        let (tile_top, tile_bottom) = row_tile(mid, &name, avatars.contains(mid));
        let mut head = vec![bar.clone(), tile_top, Span::raw(" ")];
        head.extend(highlighted(&ellipsize(&name, text_w), words, Style::new().bold()));
        let note = ellipsize("friend · no messages yet", text_w);
        let body = vec![
            bar,
            tile_bottom,
            Span::raw(" "),
            Span::styled(note, theme::muted()),
        ];
        let (mut head, mut body) = (Line::from(head), Line::from(body));
        if is_sel {
            let sel_bg = Style::new().bg(theme::t().surface_hi);
            head = head.style(sel_bg);
            body = body.style(sel_bg);
        }
        ListItem::new(vec![head, body, Line::default()])
    }

    fn draw_chats(&mut self, f: &mut Frame, area: Rect) {
        let t = theme::t();
        let focused = self.focus == Focus::Chats;
        // Header bar, the search field while searching, the list, and a
        // footer while more chats can be loaded or unread ones are below.
        let mut body = Rect {
            y: area.y + 1,
            height: area.height.saturating_sub(1),
            ..area
        };
        if self.searching && body.height > 0 {
            let field = Rect { height: 1, ..body };
            body.y += 1;
            body.height -= 1;
            let prompt = Style::new().fg(if focused { t.accent } else { t.muted }).bold();
            let room = field.width.saturating_sub(COMPOSER_PROMPT_W + 1) as usize;
            let (shown, cursor) = self.chat_query.view(room);
            let text = if shown.is_empty() {
                Span::styled(ellipsize("Search chats and friends", room), theme::muted())
            } else {
                Span::raw(shown.to_owned())
            };
            f.render_widget(
                Paragraph::new(Line::from(vec![Span::styled(" › ", prompt), text]))
                    .style(Style::new().bg(t.surface)),
                field,
            );
            if focused && self.modal.is_none() && self.profile.is_empty() && self.viewer.is_none() {
                f.set_cursor_position(Position::new(field.x + COMPOSER_PROMPT_W + cursor, field.y));
            }
        }
        let list_area = body;
        let list_rows = self.list_rows();
        let words = self.search_words();
        let (more, loading) = if words.is_empty() {
            ("↓ at the end: more chats", "loading more chats…")
        } else {
            ("↓ at the end: search older chats", "searching older chats…")
        };
        let bottom = match self.more_chats {
            _ if list_rows.is_empty() => None,
            MoreChats::Ready(_) => Some(more),
            MoreChats::Loading(_) => Some(loading),
            MoreChats::Done => None,
        };
        // Whether unread chats are below, as the last frame left the list.
        let below_before = {
            let view = self.chat_view();
            self.unread_rows().iter().any(|&k| k >= view.end)
        };
        let footer = (bottom.is_some() || below_before) && list_area.height >= 4;
        let footer_row = footer.then(|| Rect {
            y: list_area.bottom() - 1,
            height: 1,
            ..list_area
        });
        let list_area = Rect {
            height: list_area.height - u16::from(footer),
            ..list_area
        };
        let inner_w = list_area.width as usize;
        // Text starts after the accent bar, the avatar tile and a gap, and
        // keeps a column free on the right.
        let text_w = inner_w.saturating_sub(CHAT_TEXT_X as usize + 2);
        let rows_h = CHAT_ROW_H as usize;
        // Avatars of the chats that can be on screen (fetched on first sight).
        let rows = list_area.height as usize / rows_h + 1;
        let first = self.list.offset().min(self.list.selected().unwrap_or(0));
        let near: Vec<String> = list_rows
            .iter()
            .skip(first.saturating_sub(rows))
            .take(rows * 3)
            .map(|r| self.row_mid(r).to_owned())
            .collect();
        let near_from = first.saturating_sub(rows);
        let mut avatars = HashSet::new();
        for (k, mid) in near.into_iter().enumerate() {
            let away = rows_away(near_from + k, first, rows) * CHAT_ROW_H as u32;
            if self.avatar_ready(&mid) {
                avatars.insert(mid);
            } else {
                self.media.nearer(&MediaKey::Avatar(mid), away);
            }
        }
        let focused = self.focus == Focus::Chats;
        let selected = self.list.selected();
        let sel_bg = Style::new().bg(theme::t().surface_hi);
        // Search results are ranked, not in pin order: no pinned divider (📌 stays).
        // A row position (hidden chats have no row).
        let pinned_row = |r: &ListRow| match r {
            ListRow::Chat(i) => !self.chats[*i].invited && self.is_pinned(&self.chats[*i].mid),
            ListRow::Friend(_) => false,
        };
        let pinned_end = if words.is_empty()
            && list_rows
                .iter()
                .any(|r| matches!(r, ListRow::Chat(i) if !self.chats[*i].invited) && !pinned_row(r))
        {
            list_rows.iter().rposition(pinned_row)
        } else {
            None
        };
        let friends_start = list_rows.iter().position(|r| matches!(r, ListRow::Friend(_)));
        // Where the list may scroll to: it stays, follows the selection or, having
        // shrunk, ends at its last row. Rows beyond are only as high as the others.
        let last = list_rows.len().saturating_sub(1);
        let anchors = [self.list.offset(), selected.unwrap_or(0), last];
        let may_show = |i: usize| anchors.iter().any(|a| a.abs_diff(i) <= rows);
        let mut items: Vec<ListItem> = list_rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                if !may_show(i) {
                    // Unnamed chats are looked up all the same.
                    if let ListRow::Chat(chat_i) = row
                        && self.known_name(&self.chats[*chat_i].mid).is_none()
                    {
                        self.name(&self.chats[*chat_i].mid);
                    }
                    return ListItem::new(vec![Line::default(); rows_h]);
                }
                let chat_i = match row {
                    ListRow::Chat(chat_i) => *chat_i,
                    ListRow::Friend(mid) => {
                        return self.friend_item(mid, &words, selected == Some(i), focused, text_w, &avatars);
                    }
                };
                let c = &self.chats[chat_i];
                let name = self.name(&c.mid);
                let is_sel = selected == Some(i);
                let bar = row_bar(is_sel, focused);
                let (tile_top, tile_bottom) = row_tile(&c.mid, &name, avatars.contains(&c.mid));

                // Line 1: name ··· time
                let time = chat_time(c.last_time);
                let bell = if c.muted { " 🔕" } else { "" };
                let pin_mark = if self.is_pinned(&c.mid) && !c.invited {
                    "📌 "
                } else {
                    ""
                };
                let name_w = text_w.saturating_sub(time.width() + 1 + bell.width() + pin_mark.width());
                let shown_name = ellipsize(&name, name_w);
                let gap = text_w
                    .saturating_sub(pin_mark.width() + shown_name.width() + bell.width() + time.width());
                let unread = c.unread > 0;
                let name_style = if unread {
                    Style::new().bold().fg(theme::t().text)
                } else {
                    Style::new().bold()
                };
                let time_style = if unread {
                    Style::new().fg(theme::t().accent)
                } else {
                    theme::muted()
                };
                let mut head = vec![
                    bar.clone(),
                    tile_top,
                    Span::raw(" "),
                    Span::styled(pin_mark, name_style),
                ];
                head.extend(highlighted(&shown_name, &words, name_style));
                head.extend([
                    Span::styled(bell, name_style),
                    Span::raw(" ".repeat(gap)),
                    Span::styled(time, time_style),
                ]);
                let head = Line::from(head);

                // Line 2: preview ··· unread badge
                let badge = if unread {
                    let n = if c.unread > 99 {
                        "99+".to_owned()
                    } else {
                        c.unread.to_string()
                    };
                    format!(" {n} ")
                } else {
                    String::new()
                };
                // A search result found by its members' names says whose.
                let mut members: Vec<&str> = Vec::new();
                if !words.is_empty() && name_rank(&name, &words).is_none() {
                    for m in words.iter().flat_map(|w| self.members_matching(c, w)) {
                        if !members.contains(&m) {
                            members.push(m);
                        }
                    }
                }
                let draft = self.drafts.get(&c.mid).map(|d| d.input.as_str());
                let unsent = self.unsent_preview(&c.mid);
                let not_sent = unsent.is_some();
                let flat: String = match draft {
                    _ if !members.is_empty() => format!("👥 {}", members.join(", ")),
                    _ if not_sent => unsent.unwrap_or_default(),
                    Some(d) => format!("✎ {d}"),
                    None => c.preview.clone(),
                }
                .chars()
                .map(|ch| if ch == '\n' { ' ' } else { ch })
                .collect();
                let preview_w = text_w.saturating_sub(if unread { badge.width() + 1 } else { 0 });
                let preview = ellipsize(flat.trim(), preview_w);
                let gap = text_w.saturating_sub(preview.width() + badge.width());
                let preview_style = if c.invited {
                    Style::new().fg(theme::t().warn)
                } else if !members.is_empty() {
                    theme::muted()
                } else if not_sent {
                    Style::new().fg(theme::t().warn)
                } else if draft.is_some() {
                    Style::new().fg(theme::t().draft).italic()
                } else if unread {
                    Style::new()
                } else {
                    theme::muted()
                };
                let mut body = vec![bar, tile_bottom, Span::raw(" ")];
                if members.is_empty() {
                    body.push(Span::styled(preview, preview_style));
                } else {
                    body.extend(highlighted(&preview, &words, preview_style));
                }
                body.push(Span::raw(" ".repeat(gap)));
                if unread {
                    body.push(Span::styled(
                        badge,
                        Style::new().fg(theme::t().on_accent).bg(theme::t().accent).bold(),
                    ));
                }
                let (mut head, mut body) = (head, Line::from(body));
                if is_sel {
                    head = head.style(sel_bg);
                    body = body.style(sel_bg);
                }
                // The pinned section ends in a dim divider; other entries
                // keep the usual blank spacer row.
                let spacer = if pinned_end == Some(i) {
                    let label = match &self.pin_list {
                        Some(list) => format!("pinned · {list}"),
                        None => "pinned".into(),
                    };
                    chrome::rule(&label, inner_w.saturating_sub(1))
                } else if friends_start == Some(i + 1) {
                    chrome::rule("friends", inner_w.saturating_sub(1))
                } else {
                    Line::default()
                };
                ListItem::new(vec![head, body, spacer])
            })
            .collect();
        if items.is_empty() && !words.is_empty() {
            let more = match self.more_chats {
                MoreChats::Ready(_) => "↓ to search older chats",
                MoreChats::Loading(_) => "searching older chats…",
                MoreChats::Done => "all chats searched",
            };
            let query = ellipsize(self.chat_query.as_str().trim(), inner_w.saturating_sub(22));
            items.push(ListItem::new(vec![
                Line::styled(format!(" no chat or friend matches “{query}”"), theme::muted()),
                Line::styled(format!(" {more}"), theme::muted()),
            ]));
        }
        self.hit.chats = list_area;
        f.render_stateful_widget(List::new(items), list_area, &mut self.list);
        // Unread chats out of view, from where the list scrolled to: a pill
        // on the header (above) and on the footer (below), each leading to
        // the nearest such chat when clicked.
        let view = self.chat_view();
        let unread = self.unread_rows();
        let above = unread.iter().filter(|&&k| k < view.start).count();
        let below = unread.iter().filter(|&&k| k >= view.end).count();
        let pill_text = |arrow: &str, n: usize, room: u16| {
            if room >= 34 {
                format!("{arrow} {n} unread")
            } else {
                format!("{arrow} {n}")
            }
        };
        let total_unread = self
            .chats
            .iter()
            .fold(0u32, |sum, c| sum.saturating_add(c.unread));
        let sub = if !words.is_empty() {
            match list_rows.len() {
                1 => " · 1 match".to_owned(),
                n => format!(" · {n} matches"),
            }
        } else if total_unread > 0 {
            format!(" · {total_unread} unread")
        } else {
            String::new()
        };
        let mut right = Vec::new();
        self.hit.unread_above = None;
        if above > 0 {
            let pill = chrome::accent_pill(&pill_text("▲", above, area.width));
            let w = pill.width() as u16;
            // The header drops its right part when the title would not fit.
            if w + 8 <= area.width {
                self.hit.unread_above = Some(Rect::new(area.right() - w, area.y, w, 1));
            }
            right.push(pill);
        }
        chrome::header(f, area, "Chats", &sub, right, focused);
        self.hit.unread_below = None;
        if let Some(row) = footer_row {
            let pill = (below > 0).then(|| chrome::accent_pill(&pill_text("▼", below, row.width)));
            let pill_w = pill.as_ref().map_or(0, |p| p.width());
            let note = bottom.map_or(String::new(), |b| {
                ellipsize(b, (row.width as usize).saturating_sub(pill_w + 2))
            });
            let mut spans = vec![Span::styled(format!(" {note}"), theme::muted())];
            if let Some(pill) = pill {
                let w = pill_w as u16;
                spans.push(Span::raw(
                    " ".repeat((row.width as usize).saturating_sub(note.width() + 1 + pill_w)),
                ));
                spans.push(pill);
                self.hit.unread_below = Some(Rect::new(row.right().saturating_sub(w), row.y, w, 1));
            }
            f.render_widget(Paragraph::new(Line::from(spans)), row);
        }
        let inner = self.hit.chats;
        let visible: Vec<String> = list_rows
            .iter()
            .skip(self.list.offset())
            .take(inner.height as usize / rows_h + 1)
            .map(|r| self.row_mid(r).to_owned())
            .collect();
        for (k, mid) in visible.iter().enumerate() {
            if avatars.contains(mid) {
                let at = Position::new(inner.x + 1, inner.y + CHAT_ROW_H * k as u16);
                self.draw_avatar(f, mid, at, LIST_AVATAR, inner);
            }
        }
    }

    fn draw_conversation(&mut self, f: &mut Frame, area: Rect) {
        let (title, sub) = match &self.open {
            Some(mid) => {
                let muted = self.chats.iter().any(|c| &c.mid == mid && c.muted);
                let title = format!("{}{}", self.name(mid), if muted { " 🔕" } else { "" });
                let mut sub = String::new();
                if let Some((who, until)) = self.typing.get(mid)
                    && *until > std::time::Instant::now()
                {
                    let who = if MidType::of(mid) == MidType::User {
                        String::new()
                    } else {
                        format!("{} ", self.name(who))
                    };
                    sub = format!(" · ✎ {who}typing…");
                }
                (title, sub)
            }
            None => ("rune".to_owned(), String::new()),
        };
        chrome::header(f, area, &title, &sub, Vec::new(), self.focus == Focus::Messages);
        let inner = Rect {
            y: area.y + 1,
            height: area.height.saturating_sub(1),
            ..area
        };
        self.hit.conv = inner;
        self.hit.conv_title = Rect::new(area.x, area.y, area.width, 1);
        self.hit.msgs.clear();
        self.hit.heads.clear();
        self.hit.links.clear();
        self.hit.reactions.clear();
        let mut heads: Vec<(usize, String)> = Vec::new();
        // Header avatars: row, column offset, sender.
        let mut head_avatars: Vec<(usize, u16, String)> = Vec::new();
        // Pictures asked for during layout, by row: placed once the window is known.
        let mut placed: Vec<(usize, MediaKey)> = Vec::new();
        // Bubbles and quotes to lay out once the window is known, if they are in it:
        // until then blank rows hold their place, so a frame costs what it shows
        // and not what is loaded.
        let mut later: Vec<LaterBubble> = Vec::new();
        // Quotes: row, message index, width.
        let mut later_quotes: Vec<(usize, usize, usize)> = Vec::new();
        let Some(chat) = self.open.clone() else {
            use keymap::{Cmd, Ctx};
            let key = Style::new().fg(theme::t().accent);
            let (help, typing_help) = (
                keymap::shortcut(Ctx::ChatList, Cmd::Help),
                keymap::global(Cmd::Help),
            );
            let help_what = if typing_help.is_empty() || typing_help == help {
                "all shortcuts".to_owned()
            } else {
                format!("all shortcuts ({typing_help} while typing)")
            };
            // The keys as they are now; one without a key is left out.
            let tips: Vec<(String, String)> = [
                (
                    keymap::shortcut(Ctx::ChatList, Cmd::Search),
                    "search chats and friends".to_owned(),
                ),
                (
                    keymap::shortcut(Ctx::ChatList, Cmd::NewGroup),
                    "new group".to_owned(),
                ),
                (
                    keymap::global(Cmd::MainMenu),
                    "menu: profile, pin lists, settings, plugins…".to_owned(),
                ),
                (if help.is_empty() { typing_help } else { help }, help_what),
            ]
            .into_iter()
            .filter(|(k, _)| !k.is_empty())
            .collect();
            let key_w = tips.iter().map(|(k, _)| k.width()).max().unwrap_or(0).max(7);
            let mut lines = vec![
                Line::raw(""),
                Line::raw("Pick a chat on the left to open it."),
                Line::raw(""),
            ];
            lines.extend(tips.into_iter().map(|(k, what)| {
                let pad = " ".repeat(key_w - k.width());
                Line::from(vec![Span::styled(format!("{pad}{k}  "), key), Span::raw(what)])
            }));
            let width = lines.iter().map(Line::width).max().unwrap_or(0) as u16;
            let x = inner.x + inner.width.saturating_sub(width) / 2;
            let area = Rect::new(x, inner.y, width.min(inner.width), inner.height);
            f.render_widget(Paragraph::new(lines).style(theme::muted()), area);
            return;
        };
        let width = inner.width as usize;
        let height = inner.height as usize;
        // Borrowed out of `self` while drawing (and put back at the end)
        // rather than cloned on every frame.
        let stored = self.messages.remove(&chat);
        let msgs = stored.as_deref().unwrap_or_default();
        let mut rows: Vec<Row> = Vec::new();
        let mut spans: Vec<(usize, usize)> = Vec::with_capacity(msgs.len());
        if msgs.is_empty() && self.loading.contains(&chat) {
            rows.push(Row::Text(Line::from(Span::styled("loading…", theme::muted()))));
        } else if self.older_loading.contains(&chat) {
            rows.push(Row::Text(
                Line::from(Span::styled("loading older messages…", theme::muted())).centered(),
            ));
        } else if self.no_older.contains(&chat) {
            rows.push(Row::Text(
                Line::from(Span::styled("— beginning of the conversation —", theme::muted())).centered(),
            ));
        } else if !msgs.is_empty() {
            rows.push(Row::Text(
                Line::from(Span::styled("↑ scroll up for older messages", theme::muted())).centered(),
            ));
        } else {
            rows.push(Row::Text(
                Line::from(Span::styled(
                    "no messages yet — type below to start the conversation",
                    theme::muted(),
                ))
                .centered(),
            ));
        }
        let group_chat = MidType::of(&chat) != MidType::User;
        let read_state = self.read_state(&chat);
        let readers = reading::ReaderCount::new(&read_state);
        let selecting = self.focus == Focus::Messages && self.viewer.is_none();
        let unread_index = self.unread_index(&chat, msgs);
        let mut unread_row = None;
        let t = theme::t();
        for (i, m) in msgs.iter().enumerate() {
            let prev = i.checked_sub(1).map(|p| &msgs[p]);
            let new_day = prev.is_none_or(|p| day_of(p.time) != day_of(m.time));
            if new_day && m.time > 0 {
                rows.push(Row::Text(Line::raw("")));
                rows.push(Row::Text(
                    Line::from(Span::styled(day_label(m.time), theme::muted().bold())).centered(),
                ));
            }
            if unread_index == Some(i) {
                unread_row = Some(rows.len());
                rows.push(Row::Text(Line::raw("")));
                rows.push(Row::Text(
                    Line::from(Span::styled(
                        "── Unread Messages ──",
                        Style::new().fg(t.warn).bold(),
                    ))
                    .centered(),
                ));
            }
            // A run of messages from one sender, minutes apart, reads as one
            // block: the name (and the gap before it) only on the first.
            let continued = prev.is_some_and(|p| {
                p.from == m.from
                    && !new_day
                    && unread_index != Some(i)
                    && m.time.abs_diff(p.time) < GROUP_GAP_MS.unsigned_abs()
                    && !p.unsent
            });
            if !continued {
                rows.push(Row::Text(Line::raw("")));
            }
            let start = rows.len();
            let mine = m.from == self.me;
            let selected = selecting && self.sel == Some(i);
            let place = |l: Line<'static>| if mine { l.right_aligned() } else { l };
            // Others' name (with their picture first, as in LINE); ours has none.
            if !mine && !continued {
                let mut head = vec![Span::raw(" ")];
                placed.push((rows.len(), MediaKey::Avatar(m.from.clone())));
                if self.avatar_ready(&m.from) {
                    head_avatars.push((rows.len(), 1, m.from.clone()));
                    head.push(Span::raw("   "));
                }
                head.push(Span::styled(
                    self.name(&m.from),
                    Style::new().fg(sender_color(&m.from)).bold(),
                ));
                heads.push((rows.len(), m.from.clone()));
                rows.push(Row::Text(Line::from(head)));
            }
            // Time and read marks beside the bubble.
            let mut meta = Vec::new();
            if mine && !m.id.is_empty() && !m.unsent {
                let read = match (readers.of(&m.id), group_chat) {
                    (0, _) => None,
                    (_, false) => Some("✓ Read ".to_owned()),
                    (n, true) => Some(format!("✓ Read by {n} ")),
                };
                if let Some(read) = read {
                    meta.push(Span::styled(read, Style::new().fg(t.accent)));
                }
            }
            meta.push(Span::styled(clock(m.time), theme::muted()));
            let marker = selected.then(|| Style::new().fg(t.accent).bold());
            // Text on a fill brings its own colour: the terminal's may not suit it.
            let fill = if m.unsent {
                theme::muted().italic()
            } else if selected {
                Style::new().fg(t.text).bg(t.surface_hi)
            } else if mine {
                Style::new().fg(t.text).bg(t.accent_soft)
            } else {
                Style::new().fg(t.text).bg(t.surface)
            };
            let look = Look { fill, marker, meta };
            let plain = Look {
                meta: Vec::new(),
                ..look.clone()
            };
            // Bubbles leave room for the meta beside them.
            let bubble_w = layout::bubble_width(width).min(width.saturating_sub(look.meta_w() + 1));
            if m.reply_to.is_some() || m.forwarded {
                later_quotes.push((rows.len(), i, bubble_w.saturating_sub(4)));
                rows.push(Row::Pad);
            }
            let mut push_bubble = |rows: &mut Vec<Row>, text, look: &Look| {
                let text: Cow<str> = text;
                let (row, height) = (rows.len(), bubble_height(&text, bubble_w));
                rows.extend((0..height).map(|_| Row::Pad));
                later.push(LaterBubble {
                    row,
                    height,
                    text,
                    max_w: bubble_w,
                    mine,
                    look: look.clone(),
                });
            };
            let mut thumb = None;
            if m.is_visual() && (self.prefs.auto_pictures || self.thumbs.contains_key(&m.id)) {
                match self.thumbs.get(&m.id) {
                    Some(Load::Ready(p)) => {
                        let (tw, th) = THUMB_SIZES[self.thumb_size];
                        let max = Size::new(tw.min(inner.width.saturating_sub(2)), th);
                        let sz = p.size_for(max);
                        thumb = Some(sz);
                    }
                    Some(Load::Loading) => {}
                    Some(Load::Failed(_)) => {}
                    None => {
                        if let Some(raw) = m.raw.clone() {
                            let key = MediaKey::Thumb(m.id.clone());
                            self.media
                                .want(key.clone(), fetchq::UNPLACED, MediaStart::Thumb(Box::new(raw)));
                            placed.push((start, key));
                        }
                    }
                }
            }
            match thumb {
                Some(sz) if sz.height > 0 && sz.width > 0 => {
                    rows.push(Row::Image {
                        id: m.id.clone(),
                        w: sz.width,
                        h: sz.height,
                        right: mine,
                    });
                    for _ in 1..sz.height {
                        rows.push(Row::Pad);
                    }
                    let mut meta_shown = false;
                    if m.raw.as_ref().is_some_and(|r| media_type(r) == ct::VIDEO) {
                        let mut text = Cow::Borrowed(m.text.as_str());
                        if selected {
                            text.to_mut().push_str("   ⏎ play");
                        }
                        push_bubble(&mut rows, text, &look);
                        meta_shown = true;
                    }
                    for code in self.qr.get(&m.id).into_iter().flatten() {
                        push_bubble(&mut rows, format!("▣ QR  {code}").into(), &plain);
                    }
                    if !meta_shown {
                        // Under the picture: the selection bar, a note, the meta.
                        let mut parts = Vec::new();
                        if m.raw.as_ref().is_some_and(Message::is_animated_sticker) {
                            let hint = if selected {
                                "▶ animated · ⏎ play"
                            } else {
                                "▶ animated"
                            };
                            parts.push(Span::styled(hint, theme::muted()));
                            parts.push(Span::raw("  "));
                        }
                        let line = if mine {
                            parts.extend(look.meta.iter().cloned());
                            parts.push(look.margin());
                            Line::from(parts).right_aligned()
                        } else {
                            let mut spans = vec![look.margin()];
                            spans.extend(parts);
                            spans.extend(look.meta.iter().cloned());
                            Line::from(spans)
                        };
                        rows.push(Row::Text(line));
                    }
                }
                _ => {
                    let mut text = Cow::Borrowed(m.text.as_str());
                    if matches!(self.thumbs.get(&m.id), Some(Load::Loading))
                        || self.media.is_waiting(&MediaKey::Thumb(m.id.clone()))
                    {
                        text.to_mut().push_str(" …");
                    }
                    if selected && m.plays() {
                        text.to_mut().push_str("   ⏎ play · v view · s save");
                    } else if selected && m.media_kind().is_some() {
                        text.to_mut().push_str("   ⏎ view · s save · o open");
                    }
                    if selected && m.media_kind().is_none() && !links::find_links(&text).is_empty() {
                        text.to_mut().push_str("   ⏎/u open link");
                    }
                    push_bubble(&mut rows, text, &look);
                }
            }
            if !m.reactions.is_empty() && !m.unsent {
                rows.push(Row::Reaction {
                    id: m.id.clone(),
                    line: place(self.reaction_line(&m.reactions, mine)),
                });
            }
            spans.push((start, rows.len()));
        }
        if !msgs.is_empty() {
            rows.push(Row::Text(Line::raw("")));
        }
        let line_w = width.saturating_sub(1);
        let messages = self.outbox.iter().filter(|o| o.chat == chat);
        let uploads = self.uploads.iter().filter(|u| u.chat == chat);
        for (line, failed) in messages
            .map(|o| (o.line(line_w), o.failure().is_some()))
            .chain(uploads.map(|u| (u.line(line_w), u.failed.is_some())))
        {
            let style = if failed {
                Style::new().fg(theme::t().warn)
            } else {
                theme::muted()
            };
            rows.push(Row::Text(
                Line::from(vec![Span::styled(line, style), Span::raw(" ")]).right_aligned(),
            ));
        }

        // A short conversation sits at the bottom, next to the message line.
        let pad = height.saturating_sub(rows.len());
        if pad > 0 {
            rows.splice(
                0..0,
                std::iter::repeat_with(|| Row::Text(Line::raw(""))).take(pad),
            );
            for (r, _) in heads.iter_mut() {
                *r += pad;
            }
            for (r, _, _) in head_avatars.iter_mut() {
                *r += pad;
            }
            for (r, _) in placed.iter_mut() {
                *r += pad;
            }
            for b in later.iter_mut() {
                b.row += pad;
            }
            for (r, _, _) in later_quotes.iter_mut() {
                *r += pad;
            }
            for (s0, s1) in spans.iter_mut() {
                *s0 += pad;
                *s1 += pad;
            }
            if let Some(r) = unread_row.as_mut() {
                *r += pad;
            }
        }
        // Window: `scroll` rows up from the bottom, but keep the selection visible.
        let total = rows.len();
        let max_scroll = total.saturating_sub(height);
        let follow = std::mem::take(&mut self.follow_sel);
        if let (true, Some((s0, s1))) = (selecting && follow, self.sel.and_then(|i| spans.get(i).copied())) {
            let win_start = total.saturating_sub(height + self.scroll);
            if s0 < win_start {
                self.scroll = total.saturating_sub(height + s0);
            } else if s1 > win_start + height {
                self.scroll = total.saturating_sub(s1.max(height));
            }
        }
        if self.jump_unread
            && let Some(divider_row) = unread_row
        {
            let current_start = total.saturating_sub(height + self.scroll.min(max_scroll));
            if !(current_start..current_start.saturating_add(height)).contains(&divider_row) {
                let target_start = divider_row.saturating_sub(1);
                self.scroll = total.saturating_sub(height + target_start);
            }
            self.jump_unread = false;
        }
        self.scroll = self.scroll.min(max_scroll);

        let start = total.saturating_sub(height + self.scroll);
        let window = start..start + height;
        // Links per row: row index, right-aligned, row width, links.
        let mut link_rows: Vec<(usize, bool, u16, Vec<LinkSpan>)> = Vec::new();
        for b in later {
            if b.row >= window.end || b.row + b.height <= window.start {
                continue;
            }
            let lines = bubble(&b.text, b.max_w, b.mine, &b.look);
            debug_assert_eq!(lines.len(), b.height);
            for (row, (line, links)) in (b.row..).zip(lines) {
                if !links.is_empty() {
                    link_rows.push((row, b.mine, line.width() as u16, links));
                }
                rows[row] = Row::Text(line);
            }
        }
        for (row, i, max_w) in later_quotes {
            if !window.contains(&row) {
                continue;
            }
            let m = &msgs[i];
            let quote = match &m.reply_to {
                Some(id) => format!("↩ {}", self.quote_line(msgs.iter().find(|q| q.id == *id), max_w)),
                None => "↪ Forwarded".to_owned(),
            };
            let quote = Span::styled(quote, theme::muted().italic());
            rows[row] = Row::Text(if m.from == self.me {
                Line::from(vec![quote, Span::raw(" ")]).right_aligned()
            } else {
                Line::from(vec![Span::raw("  "), quote])
            });
        }
        self.at_top = start == 0 && !msgs.is_empty();
        for (r, key) in &placed {
            self.media.nearer(key, rows_away(*r, start, height));
        }
        for (i, &(s0, s1)) in spans.iter().enumerate() {
            let (y0, y1) = (s0.max(start), s1.min(start + height));
            if y0 < y1 {
                let y = |r: usize| inner.y + (r - start) as u16;
                self.hit.msgs.push((y(y0), y(y1), i));
            }
        }
        for (r, from) in heads {
            if (start..start + height).contains(&r) {
                self.hit.heads.push((inner.y + (r - start) as u16, from));
            }
        }
        for (r, row) in rows.iter().enumerate() {
            if (start..start + height).contains(&r)
                && let Row::Reaction { id, .. } = row
            {
                self.hit
                    .reactions
                    .push((inner.y + (r - start) as u16, id.clone()));
            }
        }
        for (r, right, line_w, links) in link_rows {
            if !(start..start + height).contains(&r) {
                continue;
            }
            let x0 = if right {
                inner.x + inner.width.saturating_sub(line_w)
            } else {
                inner.x
            };
            for l in links {
                let rect = Rect::new(x0 + l.off, inner.y + (r - start) as u16, l.w, 1).intersection(inner);
                self.hit.links.push((rect, l.url));
            }
        }
        let visible: Vec<&Row> = rows.iter().skip(start).take(height).collect();
        let lines: Vec<Line> = visible
            .iter()
            .map(|r| match r {
                Row::Text(l) => l.clone(),
                Row::Reaction { line, .. } => line.clone(),
                _ => Line::raw(""),
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
        if self.scroll > 0 && inner.height > 1 && inner.width > 4 {
            let key = if self.focus == Focus::Messages {
                "End"
            } else {
                "PgDn"
            };
            let label = Line::from(vec![
                chrome::warn_pill(&format!("↓ newer messages · {key}")),
                Span::raw(" "),
            ])
            .right_aligned();
            let row = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
            f.render_widget(Paragraph::new(label), row);
        }
        for (r, off, from) in head_avatars {
            if (start..start + height).contains(&r) {
                let at = Position::new(inner.x + off, inner.y + (r - start) as u16);
                self.draw_avatar(f, &from, at, HEAD_AVATAR, inner);
            }
        }
        // Thumbnails, cropped to the rows inside the window.
        for (r0, r) in rows.iter().enumerate() {
            let Row::Image { id, w, h, right } = r else {
                continue;
            };
            let (top, bottom) = (r0.max(start), (r0 + *h as usize).min(start + height));
            if top >= bottom {
                continue;
            }
            let Some(Load::Ready(p)) = self.thumbs.get_mut(id) else {
                continue;
            };
            let x = if *right {
                inner.x + inner.width.saturating_sub(*w + 1)
            } else {
                inner.x + 1
            };
            let rect = Rect::new(x, inner.y + (top - start) as u16, *w, (bottom - top) as u16);
            let skip = (top - r0) as u16;
            p.render(f, rect, Size::new(*w, *h), skip, self.cell_mode, THUMB_FILTER);
        }
        if let Some(list) = stored {
            self.messages.insert(chat, list);
        }
    }

    /// " 👍 2  ❤️ 1 " under a message; our own reaction is highlighted.
    pub fn reaction_line(&self, reactions: &[MessageReaction], mine_msg: bool) -> Line<'static> {
        let mut counts: Vec<(&'static str, usize, bool)> = Vec::new();
        for r in reactions {
            let emoji = reaction_glyph(&r.kind);
            let me = r.from == self.me;
            match counts.iter_mut().find(|c| c.0 == emoji) {
                Some(c) => {
                    c.1 += 1;
                    c.2 |= me;
                }
                None => counts.push((emoji, 1, me)),
            }
        }
        let mut spans = Vec::new();
        if !mine_msg {
            spans.push(Span::raw("  "));
        }
        for (emoji, n, me) in counts {
            let style = if me {
                Style::new().bg(theme::t().accent_soft).bold()
            } else {
                Style::new().bg(theme::t().surface)
            };
            let label = if n > 1 {
                format!(" {emoji} {n} ")
            } else {
                format!(" {emoji} ")
            };
            spans.push(Span::styled(label, style));
            spans.push(Span::raw(" "));
        }
        if mine_msg {
            spans.push(Span::raw(" "));
        }
        Line::from(spans)
    }

    fn draw_input(&mut self, f: &mut Frame, area: Rect) {
        self.hit.input = area;
        if area.height == 0 || area.width == 0 {
            return;
        }
        let t = theme::t();
        let focused = self.focus == Focus::Input;
        let width = area.width as usize;
        // First row: what the message answers, else a rule (with the line count).
        let context = match (&self.replying, &self.open) {
            (Some(id), Some(chat)) => {
                let cancel = keymap::with_keys(keymap::Ctx::Compose, keymap::Cmd::Back, "cancel");
                let max = width.saturating_sub(cancel.width() + 16).max(10);
                let quote = self.quote(chat, id, max);
                let used = 13 + quote.width() + cancel.width();
                Line::from(vec![
                    Span::styled(" ↩ Reply to ", Style::new().fg(t.accent).bold()),
                    Span::raw(quote),
                    Span::raw(" ".repeat(width.saturating_sub(used))),
                    Span::styled(cancel, theme::muted()),
                ])
            }
            _ => match self.input.line_count() {
                1 => chrome::rule("", width),
                n => chrome::rule(&format!("{n} lines"), width),
            },
        };
        f.render_widget(Paragraph::new(context), Rect { height: 1, ..area });
        let field = Rect {
            y: area.y + 1,
            height: area.height - 1,
            ..area
        };
        if field.height == 0 {
            return;
        }
        let text = Rect {
            x: field.x + COMPOSER_PROMPT_W,
            width: composer_text_w(field.width) as u16,
            ..field
        };
        let fill = Style::new().bg(t.surface);
        let prompt = Style::new().fg(if focused { t.accent } else { t.muted }).bold();
        let (rows, (x, y)) = self.input.view_rows(text.width as usize, text.height as usize);
        let empty = self.input.as_str().is_empty();
        let lines: Vec<Line> = if empty {
            let to = self.open.as_ref().map(|c| self.name(c)).unwrap_or_default();
            let placeholder = if to.is_empty() {
                "Message".to_owned()
            } else {
                format!("Message {to}")
            };
            vec![Line::from(vec![
                Span::styled(" › ", prompt),
                Span::styled(ellipsize(&placeholder, text.width as usize), theme::muted()),
            ])]
        } else {
            rows.into_iter()
                .enumerate()
                .map(|(i, r)| {
                    let lead = if i == 0 { " › " } else { "   " };
                    Line::from(vec![Span::styled(lead, prompt), Span::raw(r.to_owned())])
                })
                .collect()
        };
        f.render_widget(Paragraph::new(lines).style(fill), field);
        if focused
            && self.modal.is_none()
            && self.profile.is_empty()
            && self.viewer.is_none()
            && text.width > 0
        {
            let at = Position::new(text.x + x.min(text.width - 1), text.y + y.min(text.height - 1));
            f.set_cursor_position(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[tokio::test]
    async fn every_overlay_draws_at_any_size() {
        let mut a = app();
        a.open_chat("Ua".into());
        a.contacts.insert("Ub".into(), "Bob".into());
        a.names.insert("Ub".into(), "Bob".into());
        a.messages.get_mut("Ua").unwrap()[0].reactions = vec![MessageReaction {
            from: "Ub".into(),
            at: 0,
            kind: ReactionKind::Predefined(2),
        }];
        type Opener = Box<dyn Fn(&mut App)>;
        let overlays: Vec<Opener> = vec![
            Box::new(|a| a.chat_menu("Ua")),
            Box::new(|a| a.open_help(keymap::Ctx::ChatList)),
            Box::new(|a| a.compose_menu()),
            Box::new(|a| a.run_action(Action::Location)),
            Box::new(|a| a.run_action(Action::ShareContact)),
            Box::new(|a| a.run_action(Action::ConfirmLeave("Ua".into()))),
            Box::new(|a| a.run_action(Action::ReadBy("02".into()))),
            Box::new(|a| a.run_action(Action::Reactions("00".into()))),
            Box::new(|a| a.open_attach(None)),
            Box::new(|a| {
                a.store
                    .set(
                        "cache.sticker_packages",
                        r#"{"at": 99999999999999, "packages": []}"#,
                    )
                    .unwrap();
                a.open_stickers();
            }),
            Box::new(|a| a.main_menu()),
            Box::new(|a| a.open_settings_at(settings::Tab::Notifications)),
            Box::new(|a| a.open_settings_at(settings::Tab::Chats)),
            Box::new(|a| a.open_settings_at(settings::Tab::Account)),
            Box::new(|a| a.open_settings_at(settings::Tab::Plugins)),
            Box::new(|a| a.open_settings_at(settings::Tab::Storage)),
            Box::new(|a| {
                a.modal = Some(Modal::PluginView(plugin_ui::PluginView::new(plugins::View {
                    plugin: "p".into(),
                    id: "v".into(),
                    title: "A plugin view".into(),
                    lines: (0..50)
                        .map(|i| rune_plugin::proto::ViewLine::new(format!("line {i} สวัสดี 👋")))
                        .collect(),
                    selected: Some(40),
                    keys: vec![rune_plugin::proto::KeyHelp::new("a", "add")],
                })))
            }),
        ];
        for open in &overlays {
            for (w, h) in [(100, 30), (40, 12), (24, 8)] {
                open(&mut a);
                assert!(a.modal.is_some());
                let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
                term.draw(|f| a.draw(f)).unwrap();
                key(&mut a, KeyCode::Esc);
                a.modal = None;
            }
        }
    }

    #[test]
    fn the_status_line_hides_an_empty_status_and_marks_failures() {
        let mut a = app();
        a.status.clear();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        term.draw(|f| a.draw(f)).unwrap();
        // The status line starts straight with the help key, no empty chip.
        assert_eq!(term.backend().buffer()[(0, 29)].symbol(), "?");
        a.status = "could not unsend: gone".into();
        term.draw(|f| a.draw(f)).unwrap();
        assert_eq!(term.backend().buffer()[(1, 29)].bg, theme::t().danger);
        a.status = "saved".into();
        term.draw(|f| a.draw(f)).unwrap();
        assert_eq!(term.backend().buffer()[(1, 29)].bg, theme::t().accent);
    }

    #[test]
    fn empty_and_welcome_screens_say_what_to_do() {
        let mut a = app();
        let s = screen(&mut a);
        assert!(s.contains("Pick a chat on the left"), "{s}");
        assert!(s.contains("search chats and friends"), "{s}");
        a.open = Some("Unew".into());
        assert!(screen(&mut a).contains("no messages yet"));
    }

    #[test]
    fn the_status_line_fits_any_width() {
        let hint = "? help · Enter open · Tab focus · / search · Ctrl-q quit";
        for status in ["", "sent", &"a very long failure message ".repeat(6)] {
            for w in 0..120 {
                let (message, keys) = status_line(status, hint, w);
                let message_w = message.as_ref().map_or(0, |m| m.width() + 1);
                assert!(message_w + keys.width() <= w.max(message_w), "{status:?} at {w}");
                if w >= 40 {
                    // A long message gives way to the help key.
                    assert!(keys.starts_with("? help"), "{status:?} at {w}: {keys:?}");
                    assert!(message_w + keys.width() <= w, "{status:?} at {w}");
                }
            }
        }
    }

    fn draw_at(a: &mut App, w: u16, h: u16) -> String {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| a.draw(f)).unwrap();
        term.backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    #[tokio::test]
    async fn every_window_size_draws() {
        let mut a = app();
        a.open_chat("Ua".into());
        for focus in [Focus::Chats, Focus::Input] {
            a.focus = focus;
            for w in [1, 10, 19, 20, 40, 63, 64, 80, 109, 110, 200] {
                for h in [1, 5, 6, 10, 30, 60] {
                    draw_at(&mut a, w, h);
                    // Hit areas never point outside the window.
                    for r in [a.hit.chats, a.hit.conv, a.hit.input] {
                        assert!(r.right() <= w && r.bottom() <= h, "{w}×{h}: {r:?}");
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn narrow_windows_show_the_focused_pane() {
        let mut a = app();
        a.open_chat("Ua".into());
        a.focus = Focus::Input;
        draw_at(&mut a, 50, 20);
        assert_eq!(a.hit.chats, Rect::default());
        assert!(a.hit.conv.width > 40, "conversation takes the width");
        a.focus = Focus::Chats;
        draw_at(&mut a, 50, 20);
        assert_eq!(a.hit.conv, Rect::default());
        assert!(a.hit.chats.width > 40);
        // Wide enough: both.
        draw_at(&mut a, 100, 20);
        assert!(a.hit.chats.width > 0 && a.hit.conv.width > 0);
    }

    #[tokio::test]
    async fn tiny_windows_say_so() {
        let mut a = app();
        assert!(draw_at(&mut a, 19, 10).contains("small"));
    }

    #[test]
    fn extreme_server_numbers_do_not_overflow() {
        let mut a = app();
        for c in &mut a.chats {
            c.unread = u32::MAX;
        }
        for (i, m) in a.messages.get_mut("Ua").unwrap().iter_mut().enumerate() {
            m.time = [i64::MIN, i64::MAX, 0][i];
        }
        a.open_chat("Ua".into());
        screen(&mut a);
    }

    #[test]
    fn a_background_panic_is_reported_and_repainted() {
        let mut a = app();
        a.on_event(AppEvent::Panicked);
        assert!(a.status.contains("background"));
        assert!(a.needs_clear);
    }

    /// Only what is in the window is laid out: scrolled anywhere, it must show the
    /// same rows as a terminal tall enough for the whole conversation.
    #[test]
    fn a_scrolled_window_shows_the_rows_of_the_whole_conversation() {
        let mut a = app();
        let template = a.messages["Ua"][0].clone();
        let texts = [
            "short",
            "a longer message that wraps over a few rows because it does not fit the bubble at all",
            "น้ำท่วมทำนากำนัน\nsecond line https://example.com/a/b?c=d and more after it",
        ];
        let msgs = (0..60)
            .map(|i| UiMsg {
                id: (100 + i).to_string(),
                from: if i % 5 < 2 { "Ume" } else { "Ub" }.into(),
                time: 1_700_000_000_000 + i as i64 * 25_000,
                text: texts[i % 3].into(),
                reply_to: (i % 7 == 3).then(|| (100 + i - 2).to_string()),
                forwarded: i % 11 == 5,
                ..template.clone()
            })
            .collect();
        a.messages.insert("Ua".into(), msgs);
        a.open_chat("Ua".into());
        a.focus = Focus::Messages;
        // One of someone else's, one of ours.
        for selected in [4, 21] {
            a.sel = Some(selected);
            let mut rows_at = |height: u16, scroll: usize| {
                a.scroll = scroll;
                a.follow_sel = false;
                let mut term =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, height)).unwrap();
                term.draw(|f| a.draw(f)).unwrap();
                let (conv, buf) = (a.hit.conv, term.backend().buffer().clone());
                let rows: Vec<Vec<_>> = conv
                    .rows()
                    .map(|r| r.positions().map(|p| buf[p].clone()).collect())
                    .collect();
                let links: Vec<_> = a
                    .hit
                    .links
                    .iter()
                    .map(|(r, u)| (r.x, r.y - conv.y, u.clone()))
                    .collect();
                (rows, links, a.scroll)
            };
            let (whole, whole_links, _) = rows_at(600, 0);
            for scroll in (0..200).step_by(7) {
                let (window, links, scroll) = rows_at(24, scroll);
                // Both end with the newest message. Scrolled up, the last row says so.
                let start = whole.len() - window.len() - scroll;
                let shown = window.len() - usize::from(scroll > 0);
                assert!(
                    window[..shown] == whole[start..start + shown],
                    "scrolled {scroll} rows up"
                );
                let expected: Vec<_> = whole_links
                    .iter()
                    .filter(|l| (start..start + window.len()).contains(&(l.1 as usize)))
                    .map(|(x, y, u)| (*x, y - start as u16, u.clone()))
                    .collect();
                assert_eq!(links, expected);
            }
        }
    }

    /// Time per frame with much loaded: `cargo test --release --features tui
    /// --bin rune-tui frame_speed -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "benchmark"]
    async fn frame_speed() {
        let texts = [
            "ok, see you there",
            "ไปกินข้าวกันไหม น้ำท่วมที่ร้านกาแฟหรือเปล่า จะได้ไปที่อื่นแทน",
            "the plan is at https://example.com/plans/2026?week=3 and it is long enough to wrap over rows",
            "haha 😂",
        ];
        for (messages, chats) in [(200, 50), (2000, 50), (200, 1000)] {
            let mut a = app();
            for i in 0..chats {
                let mid = format!("U{i:032x}");
                a.names.insert(mid.clone(), format!("Friend number {i}"));
                a.chats.push(ChatEntry {
                    mid,
                    preview: texts[i % texts.len()].into(),
                    last_time: 1_700_000_000_000,
                    ..Default::default()
                });
            }
            let template = a.messages["Ua"][0].clone();
            let msgs = (0..messages)
                .map(|i| UiMsg {
                    id: (1_000_000 + i).to_string(),
                    from: if i % 3 == 0 { "Ume" } else { "Ub" }.into(),
                    time: 1_700_000_000_000 + i as i64 * 40_000,
                    text: texts[i % texts.len()].into(),
                    ..template.clone()
                })
                .collect();
            a.messages.insert("Ua".into(), msgs);
            a.open_chat("Ua".into());
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 50)).unwrap();
            term.draw(|f| a.draw(f)).unwrap();
            let started = std::time::Instant::now();
            let frames = 100;
            for _ in 0..frames {
                term.draw(|f| a.draw(f)).unwrap();
            }
            println!(
                "{messages} messages, {chats} chats: {:?} per frame",
                started.elapsed() / frames
            );
        }
    }
}
