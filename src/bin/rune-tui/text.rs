//! Text layout for the terminal: width-aware wrapping and ellipsis, message
//! bubbles with their links marked, and the Thai/Lao SARA AM fix-up that keeps
//! every cell one column wide (see `split_spacing_marks`).

use crate::*;

/// `s` with every grapheme at most one cell wide unless it is a wide character.
/// Thai SARA AM (and the Lao AM) is a spacing mark: it joins the preceding consonant
/// into one grapheme that ratatui keeps in a single two-column cell, while terminals
/// draw it as two characters (or, grapheme-aware ones, one column). Repainting that
/// cell then leaves a lone `ำ` behind, or shifts the rest of the row. Its compatibility
/// decomposition (NIKHAHIT + SARA AA) looks the same and splits into a zero-width mark
/// on the consonant plus a one-column vowel, which every terminal agrees on.
pub fn cell_safe(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains(['\u{0E33}', '\u{0EB3}']) {
        return s.into();
    }
    s.chars()
        .fold(String::with_capacity(s.len() + 8), |mut out, ch| {
            match ch {
                '\u{0E33}' => out.push_str("\u{0E4D}\u{0E32}"),
                '\u{0EB3}' => out.push_str("\u{0ECD}\u{0EB2}"),
                _ => out.push(ch),
            }
            out
        })
        .into()
}

/// Where the last letter of `s` (with any zero-width marks after it) starts.
pub fn letter_start(s: &str) -> Option<usize> {
    s.char_indices()
        .rev()
        .find(|&(_, c)| c.width().unwrap_or(0) > 0)
        .map(|(i, _)| i)
}

/// Whether `c` is a SARA AM (Thai or Lao), which belongs to the letter before it:
/// text is never wrapped between the two.
pub fn joins_previous(c: char) -> bool {
    matches!(c, '\u{0E33}' | '\u{0EB3}')
}

/// Lay every cell holding a SARA AM out as [`cell_safe`] text, one column per
/// cell, whatever drew it (messages, the message line, menus, plugin views).
/// ratatui keeps `กำ` in one two-column cell, which WezTerm and other
/// grapheme-aware terminals draw one column wide: the rest of the row then
/// shifts left and its vowels and tone marks land on the wrong letters.
pub fn split_spacing_marks(buf: &mut ratatui::buffer::Buffer) {
    let area = buf.area;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let sym = buf[(x, y)].symbol();
            if sym.len() < 3 || !sym.contains(['\u{0E33}', '\u{0EB3}']) {
                continue;
            }
            let safe = cell_safe(sym).into_owned();
            // One part per column: a letter with its zero-width marks.
            let mut parts: Vec<(String, usize)> = Vec::new();
            for ch in safe.chars() {
                let w = ch.width().unwrap_or(0);
                match parts.last_mut() {
                    Some((p, pw)) if w == 0 || *pw == 0 => {
                        p.push(ch);
                        *pw += w;
                    }
                    _ => parts.push((ch.to_string(), w)),
                }
            }
            // Only into the columns the cell already covers.
            let fits = parts.iter().all(|&(_, w)| w == 1)
                && parts.len() == sym.width()
                && x + parts.len() as u16 <= area.right();
            if !fits {
                buf[(x, y)].set_symbol(&safe);
                continue;
            }
            let cell = buf[(x, y)].clone();
            for (i, (part, _)) in parts.into_iter().enumerate() {
                let mut c = cell.clone();
                c.set_symbol(&part);
                buf[(x + i as u16, y)] = c;
            }
        }
    }
}

/// `s` cut to `max` columns with a trailing `…`, made safe to draw (`cell_safe`).
pub fn ellipsize(s: &str, max: usize) -> String {
    let s = cell_safe(s);
    if s.width() <= max {
        return s.into_owned();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        out.push(ch);
        w += cw;
    }
    if max > 0 {
        out.push('…');
    }
    out
}

/// Wrap text to `width` display columns (handles Thai, CJK, emoji).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        let mut w = 0;
        for ch in para.chars() {
            let cw = ch.width().unwrap_or(0);
            if w + cw > width && !line.is_empty() {
                if ch == ' ' {
                    // Break at this space and drop it.
                    out.push(std::mem::take(&mut line));
                    w = 0;
                    continue;
                }
                // Break after the last space, if any; long words split anywhere
                // but between a letter and its SARA AM.
                match line.rfind(' ') {
                    Some(i) if i > 0 => {
                        let rest = line.split_off(i + 1);
                        line.pop();
                        out.push(std::mem::replace(&mut line, rest));
                    }
                    _ => match letter_start(&line).filter(|&i| i > 0 && joins_previous(ch)) {
                        Some(i) => {
                            let rest = line.split_off(i);
                            out.push(std::mem::replace(&mut line, rest));
                        }
                        None => out.push(std::mem::take(&mut line)),
                    },
                }
                w = line.width();
            }
            line.push(ch);
            w += cw;
        }
        out.push(line);
    }
    out
}

/// A link drawn on one bubble row: column offset from the row's start, width, URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSpan {
    pub off: u16,
    pub w: u16,
    pub url: String,
}

/// One drawn bubble row and the links on it.
pub type BubbleRow = (Line<'static>, Vec<LinkSpan>);

/// How a bubble is drawn: its background (and text style), the selection
/// bar in its outer margin, and what sits beside its last row.
#[derive(Clone, Default)]
pub struct Look {
    /// The bubble's background and text style.
    pub fill: Style,
    /// The selection: a bar of this style in the outer margin.
    pub marker: Option<Style>,
    /// Time and read marks, beside the last row on the inner side.
    pub meta: Vec<Span<'static>>,
}

impl Look {
    pub fn meta_w(&self) -> usize {
        match self.meta.iter().map(Span::width).sum::<usize>() {
            0 => 0,
            w => w + 1,
        }
    }

    /// The outer margin: the selection bar or a blank column.
    pub fn margin(&self) -> Span<'static> {
        match self.marker {
            Some(style) => Span::styled("▌", style),
            None => Span::raw(" "),
        }
    }
}

/// Columns of a bubble's text: its width less padding and outer margin.
fn bubble_text_width(max_w: usize) -> usize {
    max_w.saturating_sub(3).max(1)
}

/// How many rows [`bubble`] gives `text`, without laying it out.
pub fn bubble_height(text: &str, max_w: usize) -> usize {
    let width = bubble_text_width(max_w);
    text.split('\n')
        .map(|para| {
            // `wrap` breaks a line only once its characters exceed the width.
            let columns: usize = para.chars().map(|c| c.width().unwrap_or(0)).sum();
            if columns <= width {
                1
            } else {
                wrap(para, width).len()
            }
        })
        .sum()
}

/// A message bubble: `text` wrapped on a filled background, at most `max_w`
/// columns wide with its padding and its one-column outer margin, plus the
/// look's meta beside the last row. Ours (`right`) are right-aligned with
/// the meta on their left. Web links are underlined and reported per row
/// (offsets from the row's first column) so clicks can open them.
pub fn bubble(text: &str, max_w: usize, right: bool, look: &Look) -> Vec<BubbleRow> {
    // Which link (if any) each character of `text` belongs to.
    let ranges = links::find_links(text);
    let flags: Vec<(char, Option<usize>)> = text
        .char_indices()
        .map(|(i, c)| (c, ranges.iter().position(|r| r.contains(&i))))
        .collect();
    let fill = look.fill;
    let link_style = fill.fg(theme::t().link).underlined();
    let mut lines = wrap(text, bubble_text_width(max_w));
    if lines.is_empty() {
        lines.push(String::new());
    }
    let inner = lines.iter().map(|l| l.width()).max().unwrap_or(0);
    let last = lines.len() - 1;
    let mut out = Vec::with_capacity(lines.len());
    let mut p = 0;
    for (n, l) in lines.into_iter().enumerate() {
        // Walk the original text alongside the wrapped line (wrapping only
        // drops spaces and newlines) to recover each character's link.
        let mut runs: Vec<(String, Option<usize>)> = Vec::new();
        for c in l.chars() {
            while p < flags.len() && flags[p].0 != c {
                p += 1;
            }
            let link = flags.get(p).and_then(|f| f.1);
            p += 1;
            match runs.last_mut() {
                Some((s, k)) if *k == link => s.push(c),
                _ => runs.push((c.to_string(), link)),
            }
        }
        let with_meta = n == last && !look.meta.is_empty();
        let mut spans = Vec::new();
        if !right {
            spans.push(look.margin());
        } else if with_meta {
            spans.extend(look.meta.iter().cloned());
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(" ", fill));
        let mut col: u16 = spans.iter().map(|s| s.width() as u16).sum();
        let mut found = Vec::new();
        for (run, link) in runs {
            let w = run.width() as u16;
            match link {
                Some(k) => {
                    found.push(LinkSpan {
                        off: col,
                        w,
                        url: text[ranges[k].clone()].to_owned(),
                    });
                    spans.push(Span::styled(run, link_style));
                }
                None => spans.push(Span::styled(run, fill)),
            }
            col += w;
        }
        spans.push(Span::styled(format!("{} ", " ".repeat(inner - l.width())), fill));
        let line = if right {
            spans.push(look.margin());
            Line::from(spans).right_aligned()
        } else {
            if with_meta {
                spans.push(Span::raw(" "));
                spans.extend(look.meta.iter().cloned());
            }
            Line::from(spans)
        };
        out.push((line, found));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::highlighted;
    use crate::test_support::*;

    #[test]
    fn thai_rows_keep_every_cell_one_column() {
        let mut a = app();
        a.names.insert("Ua".into(), "กำนันทำนาน้ำท่วม".into());
        a.names.insert("Ub".into(), "ครูเปิ้ล".into());
        a.chats[0].preview = "ครูบอกให้ซันทักไปหาครูเปิ้ลครูเคมี เดี๋ยวทำงานส่งนะ น้ำท่วมบ้านกำนันแล้ว".into();
        a.chats[1].preview = "ทำ".into();
        let s = screen(&mut a);
        // SARA AM would join its consonant into one two-column cell, which terminals
        // draw differently (shifted borders, a lone `ำ` left behind on repaint).
        assert!(!s.contains('\u{0E33}'), "SARA AM is decomposed: {s}");
        assert!(s.contains("ก\u{0E4D}านันท\u{0E4D}านาน\u{0E49}\u{0E4D}า"), "{s}");
        assert!(s.contains("ครูบอกให้ซันทักไปหาครูเปิ้ล"), "{s}");
        assert!(s.contains('…'), "the long preview is cut: {s}");
        // No cell is wider than one column, so every row's border lands in the same place.
        assert_eq!(s.width(), 100 * 30, "{s}");
        // Search highlights still find words typed with SARA AM.
        let spans = highlighted(&ellipsize("ทำนา", 10), &["ทำ".into()], Style::new());
        assert_eq!(spans[0].content, "ท\u{0E4D}า");
    }

    /// Every cell of the screen one column wide with no SARA AM left, and no
    /// vowel or tone mark alone at the start of a cell (where a terminal would
    /// put it on whatever came before).
    fn assert_thai_cells(a: &mut App, w: u16, h: u16) -> String {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| a.draw(f)).unwrap();
        let cells = term.backend().buffer().content();
        for (i, c) in cells.iter().enumerate() {
            let s = c.symbol();
            assert!(!s.contains(['\u{0E33}', '\u{0EB3}']), "cell {i}: {s:?}");
            assert!(
                s.chars().next().is_none_or(|ch| ch.width().unwrap_or(0) > 0),
                "cell {i} starts with a mark: {s:?}"
            );
        }
        let s: String = cells.iter().map(|c| c.symbol()).collect();
        assert_eq!(s.width(), usize::from(w) * usize::from(h), "{s}");
        s
    }

    #[test]
    fn thai_messages_and_drafts_keep_every_cell_one_column() {
        let mut a = app();
        a.open = Some("Ua".into());
        let text = "น้ำท่วมบ้านกำนันแล้ว ทำงานส่งนะ กำลังทำอยู่ ญี่ปุ่น ขอบคุณครับ";
        let thai: Vec<UiMsg> = (0..3)
            .map(|j| UiMsg {
                id: format!("{j}"),
                text: text.repeat(j + 1),
                ..a.messages["Ua"][0].clone()
            })
            .collect();
        a.messages.insert("Ua".into(), thai);
        a.focus = Focus::Input;
        type_text(&mut a, "ทำไมน้ำถึงท่วมบ้านกำนันทุกปี");
        for (w, h) in [(100, 30), (63, 20), (41, 20), (120, 40)] {
            let s = assert_thai_cells(&mut a, w, h);
            assert!(s.contains("น\u{0E49}\u{0E4D}าท\u{0E48}วม"), "{s}");
        }
        // A profile page draws the name as it is.
        a.names.insert("Ub".into(), "คุณน้ำ".into());
        a.profile.push("Ub".into());
        assert_thai_cells(&mut a, 100, 30);
    }

    #[test]
    fn wrapping_keeps_sara_am_with_its_letter() {
        // `ทำ` is two columns: it moves to the next row whole.
        assert_eq!(wrap("กทำ", 2), vec!["ก", "ทำ"]);
        assert_eq!(wrap("กน้ำ", 2), vec!["ก", "น้ำ"]);
        for width in 2..12 {
            for row in wrap("กำนันทำนาน้ำท่วมบ้านทำงาน", width)
            {
                assert!(!row.starts_with('\u{0E33}'), "{width}: {row}");
                assert!(row.width() <= width, "{width}: {row}");
            }
            let input = input::TextInput::from("กำนันทำนาน้ำท่วมบ้านทำงาน");
            for (s, e) in input.rows(width + 1) {
                assert!(!input.as_str()[s..e].starts_with('\u{0E33}'), "{width}");
            }
        }
    }

    #[test]
    fn bubbles_wrap_and_align() {
        let b = bubble("hello world", 8, false, &Look::default());
        let text: Vec<String> = b.iter().map(|(l, _)| l.to_string()).collect();
        assert_eq!(text, ["  hello ", "  world "]);
        let look = Look {
            meta: vec![Span::raw("12:30")],
            ..Look::default()
        };
        let b = bubble("日本", 20, true, &look);
        assert_eq!(b[0].0.to_string(), "12:30  日本  ");
        assert_eq!(b[0].0.alignment, Some(ratatui::layout::Alignment::Right));
        // Others' meta follows their last row; the selection is a bar in the margin.
        let look = Look {
            marker: Some(Style::new()),
            ..look
        };
        let b = bubble("a b", 4, false, &look);
        let text: Vec<String> = b.iter().map(|(l, _)| l.to_string()).collect();
        assert_eq!(text, ["▌ a ", "▌ b  12:30"]);
        assert_eq!(bubble("", 10, false, &Look::default()).len(), 1);
    }

    #[test]
    fn bubbles_mark_links() {
        let b = bubble("go https://a.bc/xyz now", 13, false, &Look::default());
        let text: Vec<String> = b.iter().map(|(l, _)| l.to_string()).collect();
        assert_eq!(text, ["  go         ", "  https://a. ", "  bc/xyz now "]);
        // The link wraps across rows; every piece opens the whole URL, and
        // "now" after it on the same row is not part of it.
        let url = "https://a.bc/xyz".to_owned();
        assert!(b[0].1.is_empty());
        assert_eq!(
            b[1].1,
            [LinkSpan {
                off: 2,
                w: 10,
                url: url.clone()
            }]
        );
        assert_eq!(
            b[2].1,
            [LinkSpan {
                off: 2,
                w: 6,
                url: url.clone()
            }]
        );
        // Ours: offsets count the meta before the last row.
        let look = Look {
            meta: vec![Span::raw("09:00")],
            ..Look::default()
        };
        let b = bubble("https://a.bc", 40, true, &look);
        assert_eq!(
            b[0].1,
            [LinkSpan {
                off: 7,
                w: 12,
                url: "https://a.bc".into()
            }]
        );
    }

    #[test]
    fn wraps_by_display_width() {
        assert_eq!(wrap("abcdef", 4), vec!["abcd", "ef"]);
        assert_eq!(wrap("日本語です", 4), vec!["日本", "語で", "す"]);
        assert_eq!(wrap("a\nb", 10), vec!["a", "b"]);
        assert_eq!(wrap("hello big world", 9), vec!["hello big", "world"]);
        assert_eq!(wrap("hi wonderful", 6), vec!["hi", "wonder", "ful"]);
    }

    #[test]
    fn bubble_heights_are_known_without_laying_them_out() {
        for text in [
            "",
            "\n",
            "one\n\nthree\n",
            "hello world, this wraps at spaces",
            "averyveryverylongwordwithoutanyspaces",
            "น้ำท่วมทำนากำนัน ไปกินข้าว",
            "日本語のテキスト と 👨‍👩‍👧 emoji",
            "see https://example.com/a/long/path?with=query now",
        ] {
            for max_w in 0..50 {
                let rows = bubble(text, max_w, false, &Look::default()).len();
                assert_eq!(bubble_height(text, max_w), rows, "{text:?} at {max_w}");
            }
        }
    }
}
