//! The chat list: its rows (`list_rows`: pins first, unread chats under them,
//! nameless groups hidden), the search field that filters and ranks chats
//! and friends, pins and pin lists, group invitations, paging in older
//! chats, and moving the selection (`jump_to_unread`).

use crate::*;

/// Where [`App::jump_to_unread`] looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    /// The closest to the selection, either way.
    Nearest,
    /// The closest above what is on screen.
    Above,
    /// The closest below what is on screen.
    Below,
}

/// The position in `rows` nearest to `from`, never `from` itself; on a tie
/// the one above (unread chats float up, so that is where more of them are).
fn nearest_unread(rows: &[usize], from: usize) -> Option<usize> {
    rows.iter()
        .copied()
        .filter(|&k| k != from)
        .min_by_key(|&k| (k.abs_diff(from), k > from))
}

/// Cut `s` to at most `max` columns, ending with `…` when shortened.
/// Where `word` (lowercase) occurs in `text`, ignoring case: byte ranges of
/// `text`, each with whether it starts a word there.
pub fn find_word(text: &str, word: &str) -> Vec<(std::ops::Range<usize>, bool)> {
    let needle: Vec<char> = word.chars().collect();
    // Lowercased characters, each with the byte range of the character it came from.
    let lower: Vec<(char, usize, usize)> = text
        .char_indices()
        .flat_map(|(at, c)| c.to_lowercase().map(move |l| (l, at, at + c.len_utf8())))
        .collect();
    let mut hits = Vec::new();
    let mut i = 0;
    while !needle.is_empty() && i + needle.len() <= lower.len() {
        let char_start = i == 0 || lower[i - 1].1 != lower[i].1;
        if char_start
            && lower[i..i + needle.len()]
                .iter()
                .map(|l| l.0)
                .eq(needle.iter().copied())
        {
            let word_start = i == 0 || !lower[i - 1].0.is_alphanumeric();
            hits.push((lower[i].1..lower[i + needle.len() - 1].2, word_start));
            i += needle.len();
        } else {
            i += 1;
        }
    }
    hits
}

/// How well `name` matches every query word: 0 when each starts a word of
/// it, 1 when each is somewhere in it, `None` when one is missing.
pub fn name_rank(name: &str, words: &[String]) -> Option<u8> {
    let mut rank = 0;
    for w in words {
        let hits = find_word(name, w);
        if hits.is_empty() {
            return None;
        }
        if !hits.iter().any(|(_, word_start)| *word_start) {
            rank = 1;
        }
    }
    Some(rank)
}

/// The complete list of pending group invitations.
pub async fn fetch_invitations(client: &Client, tx: &mpsc::UnboundedSender<AppEvent>) {
    let _ = tx.send(match client.invited_chats().await {
        Ok(inv) => AppEvent::Invitations(inv, true),
        Err(e) => AppEvent::Failed(Job::Invitations, format!("invitations failed: {e}")),
    });
}

/// Chats fetched per "load more" page.
const MORE_CHATS_PAGE: u32 = 100;

/// Fetch the next page of all chats, inactive ones included (the start-up
/// list only has the active ones). `known` chats are left out; pages that
/// hold nothing new are skipped. Posts `AppEvent::MoreChats`.
fn spawn_more_chats(
    client: Client,
    tx: mpsc::UnboundedSender<AppEvent>,
    mut after: Option<String>,
    known: HashSet<String>,
) {
    let (report, lost) = (tx.clone(), AppEvent::MoreChats(Err(guard::LOST.into())));
    guard::spawn(report, lost, async move {
        loop {
            let page = match client
                .message_boxes_page(after.as_deref(), MORE_CHATS_PAGE, false)
                .await
            {
                Ok(v) => v,
                Err(e) => return drop(tx.send(AppEvent::MoreChats(Err(e.to_string())))),
            };
            let last = page["messageBoxes"]
                .as_array()
                .and_then(|a| a.last())
                .and_then(|b| b["id"].as_str())
                .map(str::to_owned);
            let has_next = page["hasNext"].as_bool().unwrap_or(false) && last.is_some();
            let mut chats = parse_boxes(&client, &page).await;
            chats.retain(|c| !known.contains(&c.mid));
            after = last;
            if chats.is_empty() && has_next {
                continue;
            }
            let mids: Vec<String> = chats.iter().map(|c| c.mid.clone()).collect();
            let next = if has_next { after } else { None };
            let _ = tx.send(AppEvent::MoreChats(Ok((chats, next))));
            return resolve_names(&client, &tx, mids).await;
        }
    });
}

/// Check whether a `NOTIFIED_INVITE_INTO_CHAT` invited us (the same operation
/// tells members about others being invited) and list it if so.
pub fn spawn_invite_check(client: Client, tx: mpsc::UnboundedSender<AppEvent>, chat: String, me: String) {
    tokio::spawn(async move {
        if let Ok(chats) = client.chats(&[chat]).await {
            let inv: Vec<Chat> = chats
                .into_iter()
                .filter(|c| c.invitee_mids().contains(&me))
                .collect();
            if !inv.is_empty() {
                let _ = tx.send(AppEvent::Invitations(inv, false));
            }
        }
    });
}

impl App {
    pub fn is_pinned(&self, mid: &str) -> bool {
        self.pinned.iter().any(|p| p == mid)
    }

    pub fn selected_mid(&self) -> Option<String> {
        let rows = self.list_rows();
        Some(self.row_mid(rows.get(self.list.selected()?)?).to_owned())
    }

    pub fn row_mid<'a>(&'a self, row: &'a ListRow) -> &'a str {
        match row {
            ListRow::Chat(i) => &self.chats[*i].mid,
            ListRow::Friend(mid) => mid,
        }
    }

    /// A search query is typed (the list shows only what it matches).
    pub fn filtering(&self) -> bool {
        self.searching && !self.chat_query.as_str().trim().is_empty()
    }

    /// The search query's words, lowercased (none unless [`App::filtering`]).
    pub fn search_words(&self) -> Vec<String> {
        if !self.searching {
            return Vec::new();
        }
        self.chat_query
            .as_str()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect()
    }

    /// The chat list's rows. While a query is typed: the chats it matches,
    /// best first (see [`App::chat_rank`]; list order — invitations, pins,
    /// recent activity — among equals), then the matching friends who have
    /// no chat listed.
    pub fn list_rows(&self) -> Vec<ListRow> {
        let words = self.search_words();
        if words.is_empty() {
            return (0..self.chats.len())
                .filter(|&i| !self.hidden(&self.chats[i]))
                .map(ListRow::Chat)
                .collect();
        }
        let mut chats: Vec<(u8, usize)> = self
            .chats
            .iter()
            .enumerate()
            .filter(|(_, c)| !self.hidden(c))
            .filter_map(|(i, c)| Some((self.chat_rank(c, &words)?, i)))
            .collect();
        chats.sort_by_key(|&(rank, _)| rank);
        let listed: HashSet<&str> = self.chats.iter().map(|c| c.mid.as_str()).collect();
        let mut friends: Vec<(u8, String, &String)> = self
            .contacts
            .iter()
            .filter(|(mid, _)| **mid != self.me && !listed.contains(mid.as_str()))
            .filter_map(|(mid, contact_name)| {
                let name = self.known_name(mid).unwrap_or(contact_name);
                Some((name_rank(name, &words)?, name.to_lowercase(), mid))
            })
            .collect();
        // By name for reading, the mid breaking ties (names may collide).
        friends.sort();
        chats
            .into_iter()
            .map(|(_, i)| ListRow::Chat(i))
            .chain(
                friends
                    .into_iter()
                    .map(|(_, _, mid)| ListRow::Friend(mid.clone())),
            )
            .collect()
    }

    /// The listed chats in list order (the rows that are chats).
    #[cfg(test)]
    pub fn visible_chats(&self) -> Vec<usize> {
        self.list_rows()
            .into_iter()
            .filter_map(|r| match r {
                ListRow::Chat(i) => Some(i),
                ListRow::Friend(_) => None,
            })
            .collect()
    }

    /// A group or room with no name is left out of the chat list: almost
    /// always one we are no longer in (LINE no longer answers for it). An
    /// invitation, or the chat that is open, stays.
    pub fn hidden(&self, c: &ChatEntry) -> bool {
        matches!(MidType::of(&c.mid), MidType::Group | MidType::Room)
            && !c.invited
            && self.open.as_deref() != Some(c.mid.as_str())
            && self.known_name(&c.mid).is_none()
    }

    /// How well a chat matches the query words: its name's [`name_rank`],
    /// else 2 when every word is in its name or a member's (or invitee's).
    fn chat_rank(&self, chat: &ChatEntry, words: &[String]) -> Option<u8> {
        let name = self.name(&chat.mid);
        if let Some(rank) = name_rank(&name, words) {
            return Some(rank);
        }
        words
            .iter()
            .all(|w| !find_word(&name, w).is_empty() || self.members_matching(chat, w).next().is_some())
            .then_some(2)
    }

    /// Names of the chat's members and invitees (other than us) that contain `word`.
    pub fn members_matching<'a>(
        &'a self,
        chat: &'a ChatEntry,
        word: &'a str,
    ) -> impl Iterator<Item = &'a str> + 'a {
        self.members
            .get(&chat.mid)
            .into_iter()
            .chain(self.invitees.get(&chat.mid))
            .flatten()
            .filter(|mid| **mid != self.me)
            .filter_map(|mid| self.known_name(mid))
            .filter(move |name| !find_word(name, word).is_empty())
    }

    /// The chat at list position `pos` (`None` for a friend row).
    pub fn chat_at(&self, pos: usize) -> Option<&ChatEntry> {
        match self.list_rows().get(pos)? {
            ListRow::Chat(i) => self.chats.get(*i),
            ListRow::Friend(_) => None,
        }
    }

    pub fn select_chat_mid(&mut self, mid: Option<&str>) {
        let rows = self.list_rows();
        self.list
            .select(mid.and_then(|mid| rows.iter().position(|r| self.row_mid(r) == mid)));
    }

    pub fn set_chat_query(&mut self, query: String) {
        let selected = self.selected_mid();
        self.chat_query.set(query);
        self.chat_query_changed(selected);
    }

    /// The query was edited: the best match is selected, so Enter opens it.
    /// With the query emptied the full list is back, `selected` still selected.
    pub fn chat_query_changed(&mut self, selected: Option<String>) {
        if self.filtering() {
            let any = !self.list_rows().is_empty();
            self.list.select(any.then_some(0));
            return;
        }
        self.select_chat_mid(selected.as_deref());
        if self.list.selected().is_none() && !self.chats.is_empty() {
            self.list.select(Some(0));
        }
    }

    /// `/` in the chat list or Ctrl-f anywhere: type in the search field, the
    /// query left by an earlier search (if any) still there.
    pub fn start_search(&mut self) {
        self.focus = Focus::Chats;
        if !self.searching {
            self.searching = true;
            self.set_chat_query(String::new());
        }
    }

    /// The focus moved away from the search field: a typed query stays (the
    /// list stays filtered) until Esc or a chat is opened; an empty one ends.
    pub fn left_search(&mut self) {
        if self.searching && self.focus != Focus::Chats && !self.filtering() {
            self.end_search();
        }
    }

    pub fn end_search(&mut self) {
        let selected = self.selected_mid();
        self.searching = false;
        self.chat_query.clear();
        self.select_chat_mid(selected.as_deref());
    }

    /// Open a chat the way the user asked for it (Enter, a click, a profile's
    /// Chat button): the chat list follows it and the message line takes the
    /// keys. An invitation asks whether to join instead.
    pub fn enter_chat(&mut self, mid: String) {
        if self.chats.iter().any(|c| c.mid == mid && c.invited) {
            return self.invitation_menu(&mid);
        }
        if self.searching {
            self.end_search();
        }
        self.open_chat(mid.clone());
        if self.open.as_deref() == Some(mid.as_str()) {
            // A chat that is not listed (a friend never written to) keeps the old selection.
            if self.chats.iter().any(|c| c.mid == mid) {
                self.select_chat_mid(Some(&mid));
            }
            self.focus = Focus::Input;
        }
    }

    /// Move the chat-list selection by `delta` rows, staying on the list
    /// (ratatui only clamps a selection when drawing, which is too late for
    /// keys that arrive before the next frame).
    pub fn move_chat_sel(&mut self, delta: isize) {
        let n = self.list_rows().len();
        if n == 0 {
            self.list.select(None);
            return;
        }
        let i = match self.list.selected() {
            Some(i) => i.min(n - 1).saturating_add_signed(delta).min(n - 1),
            None if delta < 0 => n - 1,
            None => 0,
        };
        self.list.select(Some(i));
    }

    /// Forget a chat (left, declined, removed).
    pub fn remove_chat(&mut self, mid: &str) {
        let selected = self.selected_mid();
        if let Some(task) = self
            .receipts
            .forget(mid)
            .and_then(|t| self.receipt_tasks.remove(&t))
        {
            task.abort();
        }
        self.retry.forget(&Job::Receipt(mid.to_owned()));
        self.chats.retain(|c| c.mid != mid);
        self.pinned.retain(|p| p != mid);
        if self.unread_divider.as_ref().is_some_and(|(chat, _)| chat == mid) {
            self.unread_divider = None;
            self.jump_unread = false;
        }
        self.messages.remove(mid);
        for set in [
            &mut self.stale,
            &mut self.resync,
            &mut self.older_loading,
            &mut self.no_older,
        ] {
            set.remove(mid);
        }
        self.read_marks.remove(mid);
        self.typing.remove(mid);
        self.drafts.remove(mid);
        self.forget_unsent_of(mid);
        self.saved(self.store.remove(&format!("{DRAFT_KEY}{mid}")));
        self.saved(self.store.delete_chat(mid));
        if self.open.as_deref() == Some(mid) {
            self.open = None;
            self.sel = None;
            self.replying = None;
            self.input.clear();
            self.focus = Focus::Chats;
            // The viewer only ever shows the open chat's media.
            if self.viewer.is_some() {
                self.close_viewer();
            }
        }
        self.sort_chats(selected);
        let visible_len = self.list_rows().len();
        if self.list.selected().is_none_or(|i| i >= visible_len) {
            self.list.select((visible_len > 0).then_some(0));
        }
    }

    /// Re-read the active pin list (pins and name) from the store. Returns
    /// false, with the error in the status line, when it cannot be read.
    pub fn reload_pins(&mut self) -> bool {
        let lists = match self.store.pin_profiles() {
            Ok(lists) => lists,
            Err(e) => {
                self.status = format!("could not load pin lists: {e}");
                return false;
            }
        };
        self.pin_list = (lists.len() > 1)
            .then(|| lists.into_iter().find(|p| p.active).map(|p| p.name))
            .flatten();
        match self.store.pinned_chats() {
            Ok(pins) => {
                self.pinned = pins;
                true
            }
            Err(e) => {
                self.status = format!("could not refresh pinned chats: {e}");
                false
            }
        }
    }

    pub fn set_pinned(&mut self, mid: &str, pinned: bool) {
        if self.chats.iter().any(|c| c.mid == mid && c.invited) {
            self.status = "invitations cannot be pinned".into();
            return;
        }
        if let Err(e) = self.store.set_pinned(mid, pinned) {
            self.status = format!("could not {} chat: {e}", if pinned { "pin" } else { "unpin" });
            return;
        }
        if !self.reload_pins() {
            return;
        }
        let selected = self.selected_mid();
        if pinned && selected.as_deref() == Some(mid) {
            // Pinning the selected chat moves it up; the selection stays at the
            // same list position so the next chat down is selected.
            let index = self.list.selected();
            self.sort_chats(None);
            let visible_len = self.list_rows().len();
            self.list
                .select(index.map(|i| i.min(visible_len.saturating_sub(1))));
        } else {
            self.sort_chats(selected);
        }
        self.status = format!(
            "{} {}",
            if pinned { "pinned" } else { "unpinned" },
            self.name(mid)
        );
    }

    pub fn move_pin(&mut self, mid: &str, delta: i32) {
        if self.chats.iter().any(|c| c.mid == mid && c.invited) {
            self.status = "invitations cannot be moved".into();
            return;
        }
        if !self.is_pinned(mid) {
            self.status = "chat is not pinned".into();
            return;
        }
        match self.store.move_pinned(mid, delta) {
            Ok(true) => {}
            Ok(false) => {
                self.status = "pin cannot move further".into();
                return;
            }
            Err(e) => {
                self.status = format!("could not move pin: {e}");
                return;
            }
        }
        if !self.reload_pins() {
            return;
        }
        let selected = self.selected_mid();
        self.sort_chats(selected);
        self.status = format!(
            "moved {} pin {}",
            self.name(mid),
            if delta < 0 { "up" } else { "down" }
        );
    }

    pub fn on_invitations(&mut self, chats: Vec<Chat>, full: bool) {
        let selected = self.selected_mid();
        if full {
            // Invitations answered elsewhere since the last run disappear.
            let pending: HashSet<&str> = chats.iter().map(|c| c.chat_mid.as_str()).collect();
            let gone: Vec<String> = self
                .chats
                .iter()
                .filter(|c| c.invited && !pending.contains(c.mid.as_str()))
                .map(|c| c.mid.clone())
                .collect();
            for mid in gone {
                self.chats.retain(|c| c.mid != mid);
                self.pinned.retain(|p| p != &mid);
                self.saved(self.store.delete_chat(&mid));
            }
        }
        let new: Vec<String> = chats
            .iter()
            .filter(|c| !self.chats.iter().any(|e| e.mid == c.chat_mid && e.invited))
            .map(|c| c.chat_mid.clone())
            .collect();
        for chat in chats {
            self.learn_pictures(HashMap::from([(chat.chat_mid.clone(), chat.picture())]));
            self.names.insert(chat.chat_mid.clone(), chat.chat_name.clone());
            match self.chats.iter_mut().find(|c| c.mid == chat.chat_mid) {
                Some(c) => *c = ChatEntry::invitation(&chat),
                None => self.chats.push(ChatEntry::invitation(&chat)),
            }
            self.persist_chat(&chat.chat_mid);
        }
        if !full && self.prefs.notify != NotifyMode::Off {
            for mid in new.into_iter().filter(|m| !self.is_muted(m)) {
                let mids = vec![mid.clone()];
                self.notify_later(&mids, mids.clone(), Some(mid.clone()), move |names| {
                    Some(notice::invitation_notice(names.get(&mid).map(String::as_str)))
                });
            }
        }
        self.sort_chats(selected);
        let visible_len = self.list_rows().len();
        if self.list.selected().is_none() && visible_len > 0 {
            self.list.select(Some(0));
        }
    }

    /// Join (`accept`) or decline a group invitation.
    pub fn answer_invite_for(&mut self, mid: String, accept: bool) {
        let name = self.name(&mid);
        self.status = if accept {
            format!("joining {name}…")
        } else {
            format!("declining {name}…")
        };
        let (client, tx) = (self.client.clone(), self.tx.clone());
        tokio::spawn(async move {
            let res = if accept {
                client.accept_chat_invitation(&mid).await
            } else {
                client.reject_chat_invitation(&mid).await
            };
            let _ = tx.send(AppEvent::InviteAnswered(
                mid,
                accept,
                res.map_err(|e| e.to_string()),
            ));
        });
    }

    pub fn on_invite_answered(&mut self, mid: String, accepted: bool, res: Result<(), String>) {
        let name = self.name(&mid);
        if let Err(e) = res {
            let verb = if accepted { "accept" } else { "decline" };
            self.status = format!("could not {verb} {name}: {e}");
            return;
        }
        let selected = self.selected_mid();
        if accepted {
            if let Some(c) = self.chats.iter_mut().find(|c| c.mid == mid) {
                c.invited = false;
                c.preview = "You joined".into();
                c.last_time = now_ms();
            }
            self.persist_chat(&mid);
            self.status = format!("joined {name}");
        } else {
            self.chats.retain(|c| c.mid != mid);
            self.pinned.retain(|p| p != &mid);
            self.saved(self.store.delete_chat(&mid));
            self.status = format!("declined {name}");
        }
        self.sort_chats(selected);
        let visible_len = self.list_rows().len();
        if self.list.selected().is_none_or(|i| i >= visible_len) {
            self.list.select((visible_len > 0).then_some(0));
        }
    }

    pub fn sort_chats(&mut self, keep_selected: Option<String>) {
        // Invitations stay first, then pinned chats, then unread chats, then
        // recent activity. Pinned chats with unread messages float to the top
        // of the pinned section (among themselves in pin order) until they are
        // read, then drop back to their pin position: the pin order itself
        // never changes. Unpinned unread (not muted) chats likewise sit above
        // the other unpinned ones, newest first, until read; nothing is stored.
        self.chats.sort_by_cached_key(|c| {
            let pin_position = self.pinned.iter().position(|mid| mid == &c.mid);
            let pinned = pin_position.is_some() && !c.invited;
            (
                std::cmp::Reverse(c.invited),
                std::cmp::Reverse(pinned),
                std::cmp::Reverse(pinned && c.unread > 0),
                pin_position.unwrap_or(usize::MAX),
                std::cmp::Reverse(!pinned && c.wants_attention()),
                std::cmp::Reverse(c.last_time),
                // Never the name (display-only, may collide): the mid makes
                // equal-time chats deterministic.
                c.mid.clone(),
            )
        });
        if let Some(sel) = keep_selected {
            self.select_chat_mid(Some(&sel));
        }
    }

    /// The selection reached the last chat: fetch the next page of older chats.
    /// Not while a query filters the list (typing must not page through every
    /// chat): there ↓ at the end asks for it ([`App::search_older_chats`]).
    pub fn maybe_more_chats(&mut self) {
        if self.filtering() {
            return;
        }
        let visible_len = self.list_rows().len();
        let at_end = self.list.selected().is_some_and(|i| i + 1 >= visible_len);
        if at_end && visible_len > 0 {
            self.load_more_chats();
        }
    }

    /// ↓ past the last search result (or with none): look through the older
    /// chats, page after page until one matches or all are listed.
    pub fn search_older_chats(&mut self) {
        match self.more_chats {
            MoreChats::Ready(_) => self.load_more_chats(),
            MoreChats::Loading(_) => self.status = "searching older chats…".into(),
            MoreChats::Done => self.status = format!("all {} chats searched", self.chats.len()),
        }
    }

    fn load_more_chats(&mut self) {
        let MoreChats::Ready(after) = &self.more_chats else {
            return;
        };
        let after = after.clone();
        self.more_chats = MoreChats::Loading(after.clone());
        self.status = if self.filtering() {
            "searching older chats…"
        } else {
            "loading more chats…"
        }
        .into();
        let known = self.chats.iter().map(|c| c.mid.clone()).collect();
        spawn_more_chats(self.client.clone(), self.tx.clone(), after, known);
    }

    /// Chat rows of the list (search results that are chats).
    fn chat_rows(&self) -> usize {
        self.list_rows()
            .iter()
            .filter(|r| matches!(r, ListRow::Chat(_)))
            .count()
    }

    pub fn on_more_chats(&mut self, res: Result<(Vec<ChatEntry>, Option<String>), String>) {
        let matches_before = self.filtering().then(|| self.chat_rows());
        let (mut chats, next) = match res {
            Ok(v) => v,
            Err(e) => {
                // Back to where it was: the next time the end is reached tries again.
                if let MoreChats::Loading(after) = &self.more_chats {
                    self.more_chats = MoreChats::Ready(after.clone());
                }
                self.status = format!("could not load more chats: {e}");
                return;
            }
        };
        // Chats that showed up meanwhile (live) keep what they have.
        chats.retain(|c| !self.chats.iter().any(|k| k.mid == c.mid));
        let n = chats.len();
        let done = next.is_none();
        self.more_chats = match next {
            Some(after) => MoreChats::Ready(Some(after)),
            None => MoreChats::Done,
        };
        if n > 0 {
            self.on_server_chats(chats);
        }
        self.status = match (n, done) {
            (0, _) => format!("{} chats · all loaded", self.chats.len()),
            (_, true) => format!("{n} more chats · {} chats · all loaded", self.chats.len()),
            (_, false) => format!("{n} more chats · {} chats", self.chats.len()),
        };
        // Searching older chats goes on until one matches (or the search ends).
        if let Some(before) = matches_before
            && self.filtering()
        {
            let found = self.chat_rows().saturating_sub(before);
            match (found, done) {
                (0, false) => self.load_more_chats(),
                (0, true) => {
                    self.status = format!("no other chat matches · all {} chats searched", self.chats.len())
                }
                (1, _) => self.status = "1 more chat matches".into(),
                (k, _) => self.status = format!("{k} more chats match"),
            }
        }
    }

    /// Chat-list rows that fit on screen (for PgUp / PgDn).
    pub fn chat_page(&self) -> isize {
        (self.hit.chats.height / CHAT_ROW_H).max(1) as isize
    }

    /// List positions of the chats that want attention (see
    /// [`ChatEntry::wants_attention`]).
    pub fn unread_rows(&self) -> Vec<usize> {
        self.list_rows()
            .iter()
            .enumerate()
            .filter(|(_, r)| matches!(r, ListRow::Chat(i) if self.chats[*i].wants_attention()))
            .map(|(k, _)| k)
            .collect()
    }

    /// List positions shown in full by the last frame.
    pub fn chat_view(&self) -> std::ops::Range<usize> {
        let first = self.list.offset();
        first..first + (self.hit.chats.height / CHAT_ROW_H).max(1) as usize
    }

    /// Select an unread chat: the nearest to the selection, or the nearest
    /// above / below what is on screen. Says so when there is none.
    pub fn jump_to_unread(&mut self, toward: Toward) {
        let rows = self.unread_rows();
        let view = self.chat_view();
        let target = match toward {
            Toward::Nearest => nearest_unread(&rows, self.list.selected().unwrap_or(view.start)),
            Toward::Above => rows.iter().copied().rfind(|&k| k < view.start),
            Toward::Below => rows.iter().copied().find(|&k| k >= view.end),
        };
        match target {
            Some(k) => self.list.select(Some(k)),
            None => self.status = "no other unread chat".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::highlighted;
    use crate::test_support::*;

    #[test]
    fn nameless_groups_are_hidden_from_the_chat_list() {
        let mut a = app();
        for mid in ["Cgone", "Cnamed", "Rroom", "Cinvite", "Copen"] {
            a.chats.push(ChatEntry {
                mid: mid.into(),
                invited: mid == "Cinvite",
                ..Default::default()
            });
        }
        a.names.insert("Cnamed".into(), "Club".into());
        a.open = Some("Copen".into());
        let listed: Vec<&str> = a
            .visible_chats()
            .iter()
            .map(|&i| a.chats[i].mid.as_str())
            .collect();
        // Users without a name stay (shown by mid until it arrives).
        assert_eq!(listed, ["Ua", "Ub", "Cnamed", "Cinvite", "Copen"]);
        // Not found by a search either.
        a.chat_query = TextInput::from("c".to_owned());
        assert!(a.visible_chats().iter().all(|&i| a.chats[i].mid != "Cgone"));
        a.chat_query = TextInput::default();
        // Its name arrives: listed again, the selection kept on its chat.
        a.list.select(Some(2));
        a.learn_names(HashMap::from([("Cgone".to_owned(), "Back".to_owned())]));
        assert_eq!(a.selected_mid().as_deref(), Some("Cnamed"));
        assert!(a.visible_chats().iter().any(|&i| a.chats[i].mid == "Cgone"));
    }

    #[test]
    fn pinned_divider_follows_rows_not_chat_indices() {
        let mut a = app();
        a.chats.insert(
            0,
            ChatEntry {
                mid: "Cgone".into(),
                ..Default::default()
            },
        );
        a.pinned = vec!["Cgone".into(), "Ua".into()];
        let rows = a.list_rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(a.row_mid(&rows[0]), "Ua");
        // The hidden pinned group has no row: the divider goes under "Ua",
        // not under the second row (its index among all chats).
        let s = screen(&mut a);
        let (div, ua, ub) = (
            s.find("── pinned ──").expect("divider"),
            s.find("Ua…").unwrap(),
            s.find("Ub…").unwrap(),
        );
        assert!(ua < div && div < ub, "{s}");
    }

    #[test]
    fn chat_search_filters_names_and_backspace_clears_the_query() {
        let mut a = app();
        a.names.insert("Ua".into(), "Alpha Group".into());
        a.names.insert("Ub".into(), "Bravo".into());
        a.list.select(Some(0));

        key(&mut a, KeyCode::Char('/'));
        assert!(a.searching);
        type_text(&mut a, "ALPHA");
        assert_eq!(a.visible_chats(), vec![0]);
        assert_eq!(a.selected_mid().as_deref(), Some("Ua"));

        key(&mut a, KeyCode::Backspace);
        assert_eq!(a.chat_query, "ALPH");
        assert_eq!(a.visible_chats(), vec![0]);
        for _ in 0..3 {
            key(&mut a, KeyCode::Backspace);
        }
        assert_eq!(a.chat_query, "A");
        assert_eq!(a.visible_chats(), vec![0, 1]);
        key(&mut a, KeyCode::Backspace);
        assert!(a.chat_query.is_empty());
        assert_eq!(a.visible_chats(), vec![0, 1]);
    }

    #[test]
    fn chat_search_edits_at_the_cursor_and_refilters() {
        let mut a = app();
        a.names.insert("Ua".into(), "Alpha".into());
        a.names.insert("Ub".into(), "Bravo".into());
        a.list.select(Some(0));
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "avo");
        assert_eq!(a.visible_chats(), vec![1]);
        // "avo" → "Bavo" → "Bravo": typing in the middle refilters.
        key(&mut a, KeyCode::Home);
        type_text(&mut a, "B");
        assert_eq!(a.chat_query, "Bavo");
        assert!(a.visible_chats().is_empty());
        type_text(&mut a, "r");
        assert_eq!(a.chat_query, "Bravo");
        assert_eq!(a.visible_chats(), vec![1]);
        assert_eq!(a.selected_mid().as_deref(), Some("Ub"));
        // ← → move without leaving the search; Delete removes after the cursor.
        key(&mut a, KeyCode::Left);
        key(&mut a, KeyCode::Delete);
        assert_eq!(a.chat_query, "Bavo");
        assert!(a.searching && a.focus == Focus::Chats);
        key(&mut a, KeyCode::End);
        key(&mut a, KeyCode::Right);
        key(&mut a, KeyCode::Delete);
        assert_eq!(a.chat_query, "Bavo");
        // Backspace at the start does nothing.
        key(&mut a, KeyCode::Home);
        key(&mut a, KeyCode::Backspace);
        assert_eq!(a.chat_query, "Bavo");
        // A paste lands at the cursor too.
        a.on_paste("Br");
        assert_eq!(a.chat_query, "BrBavo");
        key(&mut a, KeyCode::Esc);
        assert!(a.chat_query.is_empty());
    }

    #[test]
    fn chat_search_matches_group_member_names() {
        let mut a = app();
        a.names.insert("Ua".into(), "Project".into());
        a.names.insert("Ub".into(), "Other".into());
        a.names.insert("Uc".into(), "Caroline".into());
        a.members.insert("Ua".into(), vec!["Ume".into(), "Uc".into()]);
        a.list.select(Some(0));

        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "carol");
        assert_eq!(a.visible_chats(), vec![0]);
        assert_eq!(a.selected_mid().as_deref(), Some("Ua"));
    }

    #[test]
    fn chat_search_escape_keeps_selection_and_enter_opens_a_filtered_chat() {
        let mut a = app();
        a.names.insert("Ua".into(), "Alpha".into());
        a.names.insert("Ub".into(), "Beta".into());
        a.list.select(Some(1));
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "bet");
        key(&mut a, KeyCode::Esc);
        assert!(!a.searching);
        assert!(a.chat_query.is_empty());
        assert_eq!(a.visible_chats(), vec![0, 1]);
        assert_eq!(a.selected_mid().as_deref(), Some("Ub"));

        a.list.select(Some(0));
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "beta");
        assert_eq!(a.selected_mid().as_deref(), Some("Ub"));
        key(&mut a, KeyCode::Enter);
        assert!(!a.searching);
        assert_eq!(a.open.as_deref(), Some("Ub"));
    }

    #[tokio::test]
    async fn chat_search_without_matches_has_no_selection_and_shows_empty_state() {
        let mut a = app();
        a.list.select(Some(0));
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "missing");
        assert!(a.list_rows().is_empty());
        assert_eq!(a.list.selected(), None);
        key(&mut a, KeyCode::Enter);
        assert!(a.searching);
        assert_eq!(a.open, None);
        let s = screen(&mut a);
        assert!(s.contains("no chat or friend matches “missing”"), "{s}");
        assert!(s.contains("↓ to search older chats"), "{s}");
        // Typing never pages through older chats; ↓ asks for it.
        a.maybe_more_chats();
        assert_eq!(a.more_chats, MoreChats::Ready(None));
        key(&mut a, KeyCode::Up);
        key(&mut a, KeyCode::Down);
        assert_eq!(a.list.selected(), None);
        assert_eq!(a.more_chats, MoreChats::Loading(None));
        assert!(screen(&mut a).contains("searching older chats…"));
    }

    #[tokio::test]
    async fn searching_older_chats_goes_on_until_one_matches() {
        let mut a = app();
        a.names.insert("Ua".into(), "Alpha".into());
        a.names.insert("Ub".into(), "Bravo".into());
        let entry = |mid: &str| ChatEntry {
            mid: mid.into(),
            ..Default::default()
        };
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "carl");
        key(&mut a, KeyCode::Down);
        assert_eq!(a.more_chats, MoreChats::Loading(None));
        // A page without a match: the next one is asked for at once.
        a.on_event(AppEvent::MoreChats(Ok((
            vec![entry("Cold")],
            Some("Cold".into()),
        ))));
        assert_eq!(a.more_chats, MoreChats::Loading(Some("Cold".into())));
        a.names.insert("Ucarl".into(), "Carla".into());
        a.on_event(AppEvent::MoreChats(Ok((
            vec![entry("Ucarl")],
            Some("Ucarl".into()),
        ))));
        assert_eq!(
            a.more_chats,
            MoreChats::Ready(Some("Ucarl".into())),
            "found: it stops"
        );
        assert_eq!(a.selected_mid().as_deref(), Some("Ucarl"));
        assert_eq!(a.status, "1 more chat matches");
        // A failure leaves ↓ to try again.
        key(&mut a, KeyCode::Down);
        a.on_event(AppEvent::MoreChats(Err("boom".into())));
        assert_eq!(a.more_chats, MoreChats::Ready(Some("Ucarl".into())));
        assert!(a.status.contains("could not load more chats"), "{}", a.status);
        // The last page holds none: everything was searched.
        key(&mut a, KeyCode::Down);
        a.on_event(AppEvent::MoreChats(Ok((vec![entry("Colder")], None))));
        assert_eq!(a.more_chats, MoreChats::Done);
        assert!(a.status.contains("all 5 chats searched"), "{}", a.status);
        type_text(&mut a, "zzz");
        assert!(screen(&mut a).contains("all chats searched"));
    }

    #[tokio::test]
    async fn a_query_with_one_match_does_not_page_through_older_chats() {
        let mut a = app();
        a.names.insert("Ua".into(), "Alpha".into());
        a.names.insert("Ub".into(), "Bravo".into());
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "bravo");
        // The only match is selected, so it is the last row too.
        assert_eq!(a.list.selected(), Some(0));
        a.maybe_more_chats();
        assert_eq!(a.more_chats, MoreChats::Ready(None));
        key(&mut a, KeyCode::Esc);
        a.list.select(Some(1));
        a.maybe_more_chats();
        assert_eq!(
            a.more_chats,
            MoreChats::Loading(None),
            "the plain list still pages"
        );
    }

    #[test]
    fn chat_search_ranks_name_matches_before_member_matches() {
        let mut a = app();
        for (mid, name) in [
            ("Ua", "Project"),
            ("Ub", "Kabob"),
            ("Uc", "Bob"),
            ("Ud", "Bobby Lee"),
        ] {
            a.names.insert(mid.into(), name.into());
        }
        for mid in ["Uc", "Ud"] {
            a.chats.push(ChatEntry {
                mid: mid.into(),
                ..Default::default()
            });
        }
        a.members.insert("Ua".into(), vec!["Ume".into(), "Uc".into()]);
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "bob");
        let order: Vec<String> = a.list_rows().iter().map(|r| a.row_mid(r).to_owned()).collect();
        // Word starts (list order among them), then inside a word, then members.
        assert_eq!(order, ["Uc", "Ud", "Ub", "Ua"]);
        assert_eq!(
            a.selected_mid().as_deref(),
            Some("Uc"),
            "the best match is selected"
        );
        let s = screen(&mut a);
        // (A wide emoji takes two cells in the test buffer.)
        assert!(
            s.contains("👥") && s.contains(" Bob "),
            "a member match says whose: {s}"
        );
        // Every word has to match, in any order.
        a.set_chat_query("lee bob".into());
        assert_eq!(a.list_rows(), vec![ListRow::Chat(3)]);
        // Our own name never makes every group match.
        a.names.insert("Ume".into(), "Me Myself".into());
        a.set_chat_query("myself".into());
        assert!(a.list_rows().is_empty());
    }

    #[tokio::test]
    async fn chat_search_finds_friends_without_a_chat() {
        let mut a = app();
        a.names.insert("Ua".into(), "Dan's group".into());
        a.names.insert("Ub".into(), "Other".into());
        for (mid, name) in [("Udana", "Dana"), ("Ub", "Other"), ("Ume", "Me")] {
            a.contacts.insert(mid.into(), name.into());
            a.names.insert(mid.into(), name.into());
        }
        a.open = None;
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "dan");
        assert_eq!(
            a.list_rows(),
            vec![ListRow::Chat(0), ListRow::Friend("Udana".into())],
            "friends with a chat show as the chat"
        );
        let s = screen(&mut a);
        assert!(
            s.contains("── friends ──") && s.contains("friend · no messages yet"),
            "{s}"
        );
        assert!(s.contains("Chats · 2 matches"), "{s}");
        key(&mut a, KeyCode::Down);
        assert_eq!(a.selected_mid().as_deref(), Some("Udana"));
        assert!(a.hint().contains("Enter open"), "{}", a.hint());
        key(&mut a, KeyCode::Enter);
        assert_eq!(a.open.as_deref(), Some("Udana"));
        assert!(!a.searching);
        assert_eq!(a.focus, Focus::Input);
    }

    #[test]
    fn chat_search_query_stays_when_the_focus_leaves_without_a_choice() {
        let mut a = app();
        a.names.insert("Ua".into(), "Alpha".into());
        a.names.insert("Ub".into(), "Bravo".into());
        a.open = Some("Ua".into());
        a.focus = Focus::Chats;
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "bra");
        key(&mut a, KeyCode::Tab);
        assert_eq!(a.focus, Focus::Input);
        assert!(a.searching && a.chat_query == "bra");
        assert_eq!(a.list_rows(), vec![ListRow::Chat(1)], "the list stays filtered");
        assert!(screen(&mut a).contains("bra"));
        // Back in the list: in the search field again, the query as it was.
        key(&mut a, KeyCode::BackTab);
        assert_eq!(a.key_context(), keymap::Ctx::ChatSearch);
        type_text(&mut a, "v");
        assert_eq!(a.chat_query, "brav");
        // Ctrl-f from the message line comes back to it too.
        a.focus = Focus::Input;
        key_with_modifiers(&mut a, KeyCode::Char('f'), KeyModifiers::CONTROL);
        assert_eq!((a.focus, a.chat_query.as_str()), (Focus::Chats, "brav"));
        // Esc ends it; an empty search does not outlive the focus.
        key(&mut a, KeyCode::Esc);
        assert!(!a.searching);
        key(&mut a, KeyCode::Char('/'));
        key(&mut a, KeyCode::Tab);
        assert!(!a.searching);
    }

    #[test]
    fn ctrl_f_searches_from_the_messages_but_not_the_viewer() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.focus = Focus::Messages;
        key_with_modifiers(&mut a, KeyCode::Char('f'), KeyModifiers::CONTROL);
        assert!(a.searching);
        assert_eq!(a.key_context(), keymap::Ctx::ChatSearch);
        type_text(&mut a, "x");
        assert_eq!(a.chat_query, "x", "letters go into the field");
        assert_eq!(
            keymap::resolve(
                keymap::Ctx::Viewer,
                &KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)
            ),
            None
        );
    }

    #[test]
    fn chat_search_pages_through_results_and_hides_the_pinned_divider() {
        let mut a = app();
        for i in 0..30 {
            let mid = format!("Ux{i:02}");
            a.names.insert(mid.clone(), format!("Person {i}"));
            a.chats.push(ChatEntry {
                mid,
                ..Default::default()
            });
        }
        a.pinned = vec!["Ux05".into()];
        a.sort_chats(None);
        assert!(screen(&mut a).contains("── pinned ──"));
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "person");
        let s = screen(&mut a);
        assert!(!s.contains("── pinned ──") && s.contains("📌"), "{s}");
        assert_eq!(a.list.selected(), Some(0));
        key(&mut a, KeyCode::PageDown);
        assert_eq!(a.list.selected(), Some(a.chat_page() as usize));
        key(&mut a, KeyCode::PageUp);
        assert_eq!(a.list.selected(), Some(0));
    }

    #[test]
    fn search_matching_ignores_case_and_marks_word_starts() {
        assert_eq!(find_word("Alpha Group", "gro"), vec![(6..9, true)]);
        assert_eq!(find_word("ALPHA", "lph"), vec![(1..4, false)]);
        assert_eq!(find_word("Ünal", "ün"), vec![(0..3, true)]);
        assert!(find_word("Alpha", "").is_empty());
        assert_eq!(name_rank("Alpha Group", &["gr".into(), "al".into()]), Some(0));
        assert_eq!(name_rank("Alpha Group", &["roup".into()]), Some(1));
        assert_eq!(name_rank("Alpha Group", &["x".into()]), None);
        let spans = highlighted("Alpha Group", &["gro".into()], Style::new());
        let text: Vec<&str> = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, ["Alpha ", "Gro", "up"]);
    }

    #[test]
    fn chat_search_right_at_the_end_moves_to_the_message_line() {
        let mut a = app();
        a.list.select(Some(0));
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "ab");
        // No chat open: there is no message line to move to.
        key(&mut a, KeyCode::Right);
        assert!(a.searching && a.focus == Focus::Chats);

        a.open = Some("Ua".into());
        key(&mut a, KeyCode::Left);
        assert!(
            a.searching && a.focus == Focus::Chats,
            "→ inside the query only moves the cursor"
        );
        key(&mut a, KeyCode::End);
        key(&mut a, KeyCode::Delete);
        assert!(
            a.searching && a.focus == Focus::Chats,
            "End and Delete at the end stay in the field"
        );
        key(&mut a, KeyCode::Right);
        assert_eq!(a.focus, Focus::Input);
        assert!(
            a.searching && a.chat_query == "ab",
            "the query stays for coming back"
        );
    }

    #[test]
    fn chat_search_letters_do_not_trigger_chat_shortcuts() {
        let mut a = app();
        a.list.select(Some(0));
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "nm");
        assert_eq!(a.chat_query, "nm");
        assert!(a.modal.is_none());
        assert!(a.searching);
        key(&mut a, KeyCode::Tab);
        assert_eq!(a.focus, Focus::Chats);
        assert!(a.searching);
    }

    #[test]
    fn mouse_click_opens_the_filtered_chat_at_its_visible_position() {
        let mut a = app();
        a.names.insert("Ua".into(), "Alpha".into());
        a.names.insert("Ub".into(), "Beta".into());
        a.list.select(Some(0));
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "beta");
        screen(&mut a);

        let chats = a.hit.chats;
        click(&mut a, chats.x + 1, chats.y + 1);
        assert_eq!(a.selected_mid().as_deref(), Some("Ub"));
        assert_eq!(a.open.as_deref(), Some("Ub"));
    }

    #[test]
    fn invitations_sit_on_top_and_need_answering() {
        let mut a = app();
        a.list.select(Some(1));
        let chat: Chat = serde_json::from_value(serde_json::json!({
            "chatMid": "Cinv", "chatName": "Party", "createdTime": "5"
        }))
        .unwrap();
        a.on_event(AppEvent::Invitations(vec![chat], false));
        assert_eq!(a.chats[0].mid, "Cinv", "invitations are listed first");
        assert_eq!(a.selected_mid().as_deref(), Some("Ub"), "selection is kept");
        assert_eq!(a.name("Cinv"), "Party");

        a.list.select(Some(0));
        key(&mut a, KeyCode::Enter);
        assert_eq!((a.open.as_deref(), a.focus), (None, Focus::Chats), "not opened");
        let Some(Modal::Menu(menu)) = &a.modal else {
            panic!("Enter on an invitation asks what to do")
        };
        assert!(menu.title.contains("Party"), "{}", menu.title);
        assert_eq!(menu.items[0].1, Action::Accept("Cinv".into()));

        // Declining asks again, starting on the safe button.
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Enter);
        assert!(
            matches!(&a.modal, Some(Modal::Confirm(c)) if !c.yes && c.action == Action::Decline("Cinv".into()))
        );
        key(&mut a, KeyCode::Enter);
        assert!(
            a.modal.is_none() && a.chats[0].invited,
            "Enter on Cancel keeps it"
        );
        // Letters do not answer invitations by accident.
        for c in ['a', 'd', 'd'] {
            key(&mut a, KeyCode::Char(c));
        }
        assert!(a.modal.is_none() && a.chats[0].invited);
        // The menu key offers the same choices.
        key(&mut a, KeyCode::Char('m'));
        assert!(matches!(&a.modal, Some(Modal::Menu(m)) if m.items[0].1 == Action::Accept("Cinv".into())));
        a.modal = None;

        a.on_event(AppEvent::InviteAnswered("Cinv".into(), false, Err("boom".into())));
        assert!(a.chats[0].invited, "a failure keeps the invitation");
        a.on_event(AppEvent::InviteAnswered("Cinv".into(), true, Ok(())));
        let c = a.chats.iter().find(|c| c.mid == "Cinv").unwrap();
        assert!(!c.invited && c.preview == "You joined");
        a.on_event(AppEvent::Invitations(
            vec![serde_json::from_value(serde_json::json!({"chatMid": "Cx", "chatName": "X"})).unwrap()],
            false,
        ));
        a.on_event(AppEvent::InviteAnswered("Cx".into(), false, Ok(())));
        assert!(
            a.chats.iter().all(|c| c.mid != "Cx"),
            "declined invitations vanish"
        );
        assert!(a.list.selected().is_some_and(|i| i < a.chats.len()));
    }

    #[test]
    fn pin_lists_switch_create_rename_delete_and_persist() {
        let mut a = app();
        a.set_pinned("Ub", true);
        assert_eq!(a.pinned, ["Ub"]);
        assert_eq!(a.pin_list, None, "a single list is not named on screen");

        // "Pin lists…" (main menu, Settings › Chats) opens the switcher;
        // create a list from it (it becomes active, empty).
        a.run_action(Action::PinLists);
        let Some(Modal::Menu(menu)) = &a.modal else {
            panic!("pin list menu")
        };
        assert!(menu.items[menu.sel].0.starts_with("● Default · 1 pin"));
        a.run_action(Action::NewPinList);
        key(&mut a, KeyCode::Enter);
        assert!(
            matches!(&a.modal, Some(Modal::Form(f)) if f.error.is_some()),
            "blank name refused"
        );
        type_text(&mut a, "default");
        key(&mut a, KeyCode::Enter);
        assert!(
            matches!(&a.modal, Some(Modal::Form(f)) if f.error.is_some()),
            "duplicate refused"
        );
        a.modal = None;
        a.run_action(Action::NewPinList);
        type_text(&mut a, "Work");
        key(&mut a, KeyCode::Enter);
        assert!(a.modal.is_none());
        assert!(a.pinned.is_empty());
        assert_eq!(a.pin_list.as_deref(), Some("Work"));
        a.set_pinned("Ua", true);
        let screen = screen(&mut a);
        assert!(screen.contains("── pinned · Work ──"), "{screen}");

        // Switching back restores the other list and its order.
        let lists = a.store.pin_profiles().unwrap();
        let (default, work) = (lists[0].id, lists[1].id);
        a.run_action(Action::SwitchPinList(default));
        assert_eq!(a.pinned, ["Ub"]);
        assert_eq!(a.chats[0].mid, "Ub");
        a.run_action(Action::SwitchPinList(work));
        assert_eq!(a.pinned, ["Ua"]);
        assert_eq!(a.chats[0].mid, "Ua");

        a.run_action(Action::RenamePinList(work));
        let Some(Modal::Form(f)) = &mut a.modal else {
            panic!("rename form")
        };
        assert_eq!(f.fields[0].value, "Work");
        f.fields[0].value = "Office".into();
        key(&mut a, KeyCode::Enter);
        assert_eq!(a.pin_list.as_deref(), Some("Office"));

        // The active list survives restarting the app.
        let (tx, _rx) = mpsc::unbounded_channel();
        let b = App::new(test_client(Config::default()), "Ume".into(), tx, a.store.clone());
        assert_eq!(b.pinned, ["Ua"]);
        assert_eq!(b.pin_list.as_deref(), Some("Office"));

        a.run_action(Action::ConfirmDeletePinList(work));
        assert!(matches!(&a.modal, Some(Modal::Confirm { .. })));
        a.modal = None;
        a.run_action(Action::DeletePinList(work));
        assert_eq!(a.pinned, ["Ub"]);
        assert_eq!(a.pin_list, None);
        a.pin_lists_menu();
        let Some(Modal::Menu(menu)) = &a.modal else {
            panic!("pin list menu")
        };
        assert!(
            !menu
                .items
                .iter()
                .any(|(_, action)| matches!(action, Action::ConfirmDeletePinList(_))),
            "the last list cannot be deleted"
        );
    }

    #[test]
    fn pinning_keeps_the_selection_at_the_same_list_position() {
        let mut a = app();
        a.chats.push(ChatEntry {
            mid: "Uc".into(),
            ..Default::default()
        });
        a.list.select(Some(2));
        a.set_pinned("Uc", true);
        assert_eq!(
            a.chats.iter().map(|c| c.mid.as_str()).collect::<Vec<_>>(),
            ["Uc", "Ua", "Ub"]
        );
        assert_eq!(a.list.selected(), Some(2));
        assert_eq!(a.selected_mid().as_deref(), Some("Ub"));

        a.list.select(Some(0));
        a.set_pinned("Ub", true);
        assert_eq!(
            a.selected_mid().as_deref(),
            Some("Uc"),
            "pinning another chat keeps the selected chat"
        );
    }

    #[tokio::test]
    async fn unread_pinned_chats_float_to_the_top_until_read() {
        let mut a = app();
        a.no_read_receipts_flag = false;
        a.prefs.read_receipts = true;
        // Opening a chat fetches history: LINE is a closed local port.
        a.client = test_client(Config {
            gateway: "http://127.0.0.1:9".into(),
            ..Config::default()
        });
        for mid in ["Uc", "Ud"] {
            a.chats.push(ChatEntry {
                mid: mid.into(),
                ..Default::default()
            });
        }
        for mid in ["Ua", "Ub", "Uc"] {
            a.set_pinned(mid, true);
        }
        let order = |a: &App| a.chats.iter().map(|c| c.mid.clone()).collect::<Vec<_>>();
        assert_eq!(order(&a), ["Ua", "Ub", "Uc", "Ud"]);
        let receive = |a: &mut App, rev: i64, id: &str, from: &str| {
            a.on_operation(op(serde_json::json!({
                "revision": rev, "type": 26, "message": sent(id, from, "Ume", "hi")
            })));
        };

        a.select_chat_mid(Some("Ua"));
        receive(&mut a, 1, "100", "Uc");
        assert_eq!(order(&a), ["Uc", "Ua", "Ub", "Ud"], "an unread pin floats up");
        assert_eq!(
            a.selected_mid().as_deref(),
            Some("Ua"),
            "the selection stays on its chat"
        );
        // An unpinned chat's unread message does not pass the pins.
        receive(&mut a, 2, "101", "Ud");
        assert_eq!(order(&a), ["Uc", "Ua", "Ub", "Ud"]);
        // Several unread pins keep their pin order among themselves.
        receive(&mut a, 3, "102", "Ub");
        assert_eq!(order(&a), ["Ub", "Uc", "Ua", "Ud"]);
        receive(&mut a, 4, "103", "Uc");
        assert_eq!(
            order(&a),
            ["Ub", "Uc", "Ua", "Ud"],
            "newer messages do not reshuffle them"
        );

        // Reading here (opening the chat) returns it to its pin position.
        a.open_chat("Uc".into());
        assert_eq!(order(&a), ["Ub", "Ua", "Uc", "Ud"]);
        // Reading elsewhere (another device) does too.
        a.on_operation(op(serde_json::json!({
            "revision": 5, "type": 40, "param1": "Ub", "param2": "102", "param3": "0"
        })));
        assert_eq!(order(&a), ["Ua", "Ub", "Uc", "Ud"]);
        assert_eq!(a.pinned, ["Ua", "Ub", "Uc"], "the pin order itself never changes");
        assert_eq!(a.store.pinned_chats().unwrap(), ["Ua", "Ub", "Uc"]);
    }

    /// `app()` plus unpinned chats `U00`… (`U00` newest) with nothing unread.
    fn many_chats(n: usize) -> App {
        let mut a = app();
        a.chats.clear();
        for i in 0..n {
            a.chats.push(ChatEntry {
                mid: format!("U{i:02}"),
                last_time: 1_000 - i as i64,
                ..Default::default()
            });
        }
        a.open = None;
        a.focus = Focus::Chats;
        a.sort_chats(None);
        a
    }

    fn set_unread(a: &mut App, mid: &str, unread: u32) {
        a.chats.iter_mut().find(|c| c.mid == mid).unwrap().unread = unread;
        a.sort_chats(a.selected_mid());
    }

    #[test]
    fn unread_chats_sit_under_the_pins_until_read() {
        let mut a = many_chats(6);
        let order = |a: &App| {
            a.chats
                .iter()
                .map(|c| c.mid.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        a.set_pinned("U05", true);
        assert_eq!(order(&a), "U05 U00 U01 U02 U03 U04");
        a.select_chat_mid(Some("U01"));
        set_unread(&mut a, "U03", 1);
        set_unread(&mut a, "U02", 4);
        // Under the pin, among themselves by activity; the rest by activity.
        assert_eq!(order(&a), "U05 U02 U03 U00 U01 U04");
        assert_eq!(
            a.selected_mid().as_deref(),
            Some("U01"),
            "the selection follows its chat"
        );
        // An unread pin stays in the pinned section.
        set_unread(&mut a, "U05", 1);
        assert_eq!(order(&a), "U05 U02 U03 U00 U01 U04");
        // Muted chats do not float; muting a floating one drops it back.
        a.chats.iter_mut().find(|c| c.mid == "U04").unwrap().muted = true;
        set_unread(&mut a, "U04", 9);
        assert_eq!(order(&a), "U05 U02 U03 U00 U01 U04");
        a.on_event(AppEvent::Mutes(HashMap::from([("U02".to_owned(), true)])));
        assert_eq!(order(&a), "U05 U03 U00 U01 U02 U04");
        // Read: back to its activity position, nothing about it is kept.
        set_unread(&mut a, "U03", 0);
        assert_eq!(order(&a), "U05 U00 U01 U02 U03 U04");
        assert_eq!(a.pinned, ["U05"]);
    }

    #[test]
    fn nearest_unread_prefers_the_closest_then_the_one_above() {
        assert_eq!(nearest_unread(&[], 3), None);
        assert_eq!(nearest_unread(&[3], 3), None, "never the selection itself");
        assert_eq!(nearest_unread(&[0, 9], 3), Some(0));
        assert_eq!(nearest_unread(&[0, 5], 3), Some(5));
        assert_eq!(nearest_unread(&[1, 3, 5], 3), Some(1), "a tie goes up");
    }

    #[test]
    fn unread_chats_out_of_view_are_counted_and_reachable() {
        let mut a = many_chats(30);
        set_unread(&mut a, "U10", 1);
        set_unread(&mut a, "U20", 2);
        let s = screen(&mut a);
        assert!(
            !s.contains('▲') && !s.contains('▼'),
            "both on screen: no indicator\n{s}"
        );
        assert!(a.hit.unread_above.is_none() && a.hit.unread_below.is_none());

        // Scrolled to the end, both are above.
        key(&mut a, KeyCode::End);
        let s = screen(&mut a);
        assert!(s.contains("▲ 2 unread"), "{s}");
        assert!(!s.contains('▼'), "{s}");
        assert!(a.available(keymap::Cmd::NextUnread));
        let r = a.hit.unread_above.expect("indicator area");
        click(&mut a, r.x + 1, r.y);
        assert_eq!(
            a.selected_mid().as_deref(),
            Some("U20"),
            "the nearest one above the view"
        );
        // The view scrolled to it; the other one is still above.
        let s = screen(&mut a);
        assert!(s.contains("▲ 1 unread") && s.contains("U20…"), "{s}");

        // `u` goes from one to the other, and says so when there is no other.
        key(&mut a, KeyCode::Char('u'));
        assert_eq!(a.selected_mid().as_deref(), Some("U10"));
        set_unread(&mut a, "U20", 0);
        assert!(!a.available(keymap::Cmd::NextUnread));
        key(&mut a, KeyCode::Char('u'));
        assert_eq!(a.selected_mid().as_deref(), Some("U10"));
        assert_eq!(a.status, "no other unread chat");
        assert!(!screen(&mut a).contains('▲'));
    }

    #[test]
    fn unread_indicator_keeps_the_list_title_readable() {
        let mut a = many_chats(30);
        set_unread(&mut a, "U10", 1);
        key(&mut a, KeyCode::End);
        // Receipts on: room for the whole title and label.
        a.no_read_receipts_flag = false;
        a.prefs.read_receipts = true;
        let s = screen(&mut a);
        assert!(s.contains("Chats · 1 unread") && s.contains("▲ 1 unread"), "{s}");
        // A narrow list shortens the label, never the title.
        let s = screen_at(&mut a, 64, 30);
        assert!(s.contains("Chats · 1 unread") && s.contains("▲ 1 "), "{s}");
    }

    #[test]
    fn unread_chats_below_many_pins_are_counted_below() {
        let mut a = many_chats(30);
        for i in 0..15 {
            a.set_pinned(&format!("U{i:02}"), true);
        }
        set_unread(&mut a, "U25", 1);
        key(&mut a, KeyCode::Home);
        let s = screen(&mut a);
        assert!(s.contains("▼ 1 "), "{s}");
        let r = a.hit.unread_below.expect("indicator area");
        click(&mut a, r.x + 1, r.y);
        assert_eq!(a.selected_mid().as_deref(), Some("U25"));
        assert!(!screen(&mut a).contains('▼'));
    }

    #[test]
    fn pinned_chats_survive_updates_and_app_recreation() {
        let mut a = app();
        let invite: Chat = serde_json::from_value(serde_json::json!({
            "chatMid": "Cinv", "chatName": "Party", "createdTime": "5"
        }))
        .unwrap();
        a.on_event(AppEvent::Invitations(vec![invite], false));

        a.chat_menu("Cinv");
        let Some(Modal::Menu(menu)) = &a.modal else {
            panic!("invitation menu")
        };
        assert!(
            !menu
                .items
                .iter()
                .any(|(_, action)| matches!(action, Action::Pin(..)))
        );
        a.set_pinned("Cinv", true);
        assert!(!a.store.is_pinned("Cinv").unwrap());

        a.chat_menu("Ua");
        let Some(Modal::Menu(menu)) = &a.modal else {
            panic!("chat menu")
        };
        let pin = menu
            .items
            .iter()
            .find_map(|(_, action)| match action {
                Action::Pin(mid, true) if mid == "Ua" => Some(action.clone()),
                _ => None,
            })
            .expect("pin action");
        a.run_action(pin);
        assert_eq!(a.chats.iter().position(|c| c.mid == "Ua"), Some(1));
        assert_eq!(a.chats[0].mid, "Cinv", "invitations remain ahead of pins");
        assert!(a.store.is_pinned("Ua").unwrap());
        a.persist_chat("Ua");
        a.set_pinned("Ub", true);

        a.chat_menu("Ua");
        let Some(Modal::Menu(menu)) = &a.modal else {
            panic!("pinned chat menu")
        };
        let move_down = menu
            .items
            .iter()
            .find_map(|(_, action)| match action {
                Action::MovePin(mid, 1) if mid == "Ua" => Some(action.clone()),
                _ => None,
            })
            .expect("move pin down action");
        a.run_action(move_down);
        assert_eq!(a.pinned, ["Ub", "Ua"]);
        assert_eq!(a.chats.iter().position(|c| c.mid == "Ub"), Some(1));
        a.modal = None;
        a.select_chat_mid(Some("Ua"));
        key(&mut a, KeyCode::Char('K'));
        assert_eq!(a.pinned, ["Ua", "Ub"], "K moves the selected pin up");

        a.on_event(AppEvent::Chats(vec![ChatEntry {
            mid: "Uc".into(),
            last_time: 100,
            ..Default::default()
        }]));
        assert_eq!(
            a.chats.iter().map(|c| c.mid.as_str()).collect::<Vec<_>>(),
            ["Cinv", "Ua", "Ub", "Uc"]
        );
        let screen = screen(&mut a);
        assert!(screen.contains("📌"), "pinned chat marker: {screen}");
        assert!(
            screen.contains("── pinned ──"),
            "pinned section divider: {screen}"
        );

        let (tx, _rx) = mpsc::unbounded_channel();
        let b = App::new(test_client(Config::default()), "Ume".into(), tx, a.store.clone());
        assert_eq!(b.pinned, ["Ua", "Ub"]);
        assert_eq!(b.chats.iter().position(|c| c.mid == "Ua"), Some(1));

        a.chat_menu("Ua");
        let Some(Modal::Menu(menu)) = &a.modal else {
            panic!("chat menu")
        };
        let unpin = menu
            .items
            .iter()
            .find_map(|(_, action)| match action {
                Action::Pin(mid, false) if mid == "Ua" => Some(action.clone()),
                _ => None,
            })
            .expect("unpin action");
        a.run_action(unpin);
        assert_eq!(a.chats.iter().position(|c| c.mid == "Ub"), Some(1));
        assert_eq!(a.chats.iter().position(|c| c.mid == "Uc"), Some(2));
        assert_eq!(a.chats.iter().position(|c| c.mid == "Ua"), Some(3));
        assert!(!a.store.is_pinned("Ua").unwrap());
    }

    #[tokio::test]
    async fn selecting_the_last_chat_loads_more() {
        let mut a = app();
        a.list.select(Some(0));
        a.maybe_more_chats();
        assert_eq!(a.more_chats, MoreChats::Ready(None), "not at the end yet");
        a.list.select(Some(a.chats.len() - 1));
        a.maybe_more_chats();
        assert_eq!(a.more_chats, MoreChats::Loading(None));
        let entry = |mid: &str, t: i64| ChatEntry {
            mid: mid.into(),
            last_time: t,
            ..Default::default()
        };
        a.on_event(AppEvent::MoreChats(Err("boom".into())));
        assert_eq!(a.more_chats, MoreChats::Ready(None), "a failure can be retried");
        a.more_chats = MoreChats::Loading(None);
        a.on_event(AppEvent::MoreChats(Ok((
            vec![entry("Ua", 1), entry("Cold", 1)],
            Some("Cold".into()),
        ))));
        assert_eq!(a.more_chats, MoreChats::Ready(Some("Cold".into())));
        assert_eq!(
            a.chats.iter().filter(|c| c.mid == "Ua").count(),
            1,
            "no duplicates"
        );
        assert!(a.chats.iter().any(|c| c.mid == "Cold"));
        a.more_chats = MoreChats::Loading(Some("Cold".into()));
        a.on_event(AppEvent::MoreChats(Ok((vec![entry("Colder", 0)], None))));
        assert_eq!(a.more_chats, MoreChats::Done);
        assert!(a.status.contains("all loaded"));
        a.list.select(Some(a.chats.len() - 1));
        a.maybe_more_chats();
        assert_eq!(a.more_chats, MoreChats::Done, "nothing left to load");
    }

    #[test]
    fn fast_chat_list_keys_stay_on_the_list() {
        let mut a = app();
        a.list.select(Some(0));
        // Several ↓ before the next frame used to leave the selection past
        // the end, so Enter opened nothing.
        for _ in 0..5 {
            key(&mut a, KeyCode::Down);
        }
        assert_eq!(a.list.selected(), Some(1));
        key(&mut a, KeyCode::Enter);
        assert_eq!((a.open.as_deref(), a.focus), (Some("Ub"), Focus::Input));
        a.focus = Focus::Chats;
        key(&mut a, KeyCode::PageUp);
        assert_eq!(a.list.selected(), Some(0));
        key(&mut a, KeyCode::PageDown);
        assert_eq!(a.list.selected(), Some(1));
    }

    #[test]
    fn chat_search_counts_its_matches() {
        let mut a = app();
        a.focus = Focus::Chats;
        key(&mut a, KeyCode::Char('/'));
        type_text(&mut a, "Ub");
        assert!(screen(&mut a).contains("Chats · 1 match "));
    }

    #[test]
    fn pasting_while_searching_filters_the_chat_list() {
        let mut a = app();
        a.names.insert("Ua".into(), "Alpha".into());
        a.names.insert("Ub".into(), "Beta".into());
        a.open = Some("Ua".into());
        a.list.select(Some(0));
        key(&mut a, KeyCode::Char('/'));
        a.on_paste("bet\n");
        assert_eq!(a.chat_query, "bet");
        assert_eq!(a.selected_mid().as_deref(), Some("Ub"));
        assert!(a.input.as_str().is_empty(), "nothing went to the message line");
    }
}
