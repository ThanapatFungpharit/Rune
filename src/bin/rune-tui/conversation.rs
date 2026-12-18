//! The open chat: opening it, its history (store first, then LINE, with
//! gaps filled: `spawn_history`, `load_older`), its draft, and what can be
//! done with the selected message (reply, go to the quoted one, copy, open
//! its links).

use crate::*;

/// Pages fetched backwards to close a gap between stored and new messages.
const GAP_PAGES: usize = 4;

/// Fetch a chat's recent history from the server (when the store does not
/// have its newest messages). If the store holds older messages that the
/// recent page does not reach, page back to join them up; if that fails,
/// the stored ones are dropped so the history never has a silent hole.
pub fn spawn_history(client: Client, tx: mpsc::UnboundedSender<AppEvent>, store: Store, chat: String) {
    let (report, lost) = (
        tx.clone(),
        AppEvent::Failed(
            Job::History(chat.clone()),
            format!("history failed: {}", guard::LOST),
        ),
    );
    guard::spawn(report, lost, async move {
        let res = async {
            let mut msgs = client.recent_messages(&chat, 60).await?;
            msgs.reverse();
            let c = chat.clone();
            let newest_stored = store.run(move |s| s.newest_message(&c)).await.ok().flatten();
            if let Some(stored) = newest_stored.map(|s| s.message) {
                let mut joined = msgs.iter().any(|m| message_id_cmp(&m.id, &stored.id).is_le());
                let mut pages = 0;
                while !joined && pages < GAP_PAGES {
                    let Some(oldest) = msgs.first().cloned() else {
                        break;
                    };
                    let delivered = oldest.delivered_time().or(oldest.created_time).unwrap_or(0);
                    let mut older = client
                        .previous_messages(&chat, &oldest.id, delivered, 100)
                        .await?;
                    if older.is_empty() {
                        break;
                    }
                    older.reverse();
                    joined = older.iter().any(|m| message_id_cmp(&m.id, &stored.id).is_le());
                    older.append(&mut msgs);
                    msgs = older;
                    pages += 1;
                }
                if !joined {
                    tracing::info!(%chat, "history gap too large; dropping stored messages");
                    let c = chat.clone();
                    let _ = store.run(move |s| s.clear_messages(&c)).await;
                }
            }
            let mut out = Vec::with_capacity(msgs.len());
            for m in msgs {
                // Keep undecryptable messages; describe() shows them as sealed.
                out.push(client.decrypt_message(&m).await.unwrap_or(m));
            }
            Ok::<_, rune::Error>(out)
        }
        .await;
        match res {
            Ok(out) => {
                let senders: Vec<String> = out
                    .iter()
                    .map(|m| m.from.clone())
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                let _ = tx.send(AppEvent::History(chat, out));
                resolve_names(&client, &tx, senders).await;
            }
            Err(e) => {
                let _ = tx.send(AppEvent::Failed(
                    Job::History(chat),
                    format!("history failed: {e}"),
                ));
            }
        }
    });
}

/// Older messages than `(id, delivered)` from the server.
fn spawn_older(
    client: Client,
    tx: mpsc::UnboundedSender<AppEvent>,
    chat: String,
    id: String,
    delivered: i64,
) {
    const PAGE: u32 = 50;
    let (report, lost) = (tx.clone(), AppEvent::Older(chat.clone(), Vec::new(), false));
    guard::spawn(report, lost, async move {
        match client.previous_messages(&chat, &id, delivered, PAGE).await {
            Ok(mut msgs) => {
                msgs.reverse();
                let done = msgs.len() < PAGE as usize;
                let mut out = Vec::with_capacity(msgs.len());
                for m in msgs {
                    out.push(client.decrypt_message(&m).await.unwrap_or(m));
                }
                let _ = tx.send(AppEvent::Older(chat, out, done));
            }
            Err(e) => {
                let _ = tx.send(AppEvent::Older(chat, Vec::new(), false));
                let _ = tx.send(AppEvent::Status(format!("older messages failed: {e}")));
            }
        }
    });
}

/// Stored messages tried per decryption retry pass.
const DECRYPT_PAGE: usize = 100;

/// Whether a failed decryption may succeed later: the key was not available
/// yet, or fetching it failed transiently. Tampered, malformed or unsupported
/// messages would fail forever and are not retried.
pub fn retryable_kind(kind: Option<&rune::E2eeErrorKind>) -> bool {
    use rune::E2eeErrorKind as Kind;
    match kind {
        Some(
            Kind::Transient
            | Kind::NoKeys
            | Kind::MissingOwnKey { .. }
            | Kind::NegotiationFailed { .. }
            | Kind::PeerKeyUnavailable { .. },
        ) => true,
        Some(_) => false,
        // Network/session failures before a key could be fetched.
        None => true,
    }
}

pub fn decryption_retryable(e: &rune::Error) -> bool {
    retryable_kind(e.e2ee_kind())
}

/// Retry the stored messages of `chat` that are still sealed (or carry a
/// decryption error). Keys may have arrived since they were stored; anything
/// that opens goes back to the store and the screen.
pub fn spawn_decrypt(client: Client, tx: mpsc::UnboundedSender<AppEvent>, store: Store, chat: String) {
    let (report, lost) = (
        tx.clone(),
        AppEvent::Failed(
            Job::Decrypt(chat.clone()),
            format!("decryption retry failed: {}", guard::LOST),
        ),
    );
    guard::spawn(report, lost, async move {
        let c = chat.clone();
        let rows = match store.run(move |s| s.undecrypted_messages(&c, DECRYPT_PAGE)).await {
            Ok(rows) => rows,
            Err(e) => {
                return drop(tx.send(AppEvent::Failed(
                    Job::Decrypt(chat),
                    format!("decryption retry failed: {e}"),
                )));
            }
        };
        let full = rows.len() >= DECRYPT_PAGE;
        let mut opened = Vec::new();
        let mut waiting = false;
        for sm in rows {
            match client.decrypt_message(&sm.message).await {
                Ok(m) => opened.push(m),
                Err(e) => {
                    waiting |= decryption_retryable(&e);
                    tracing::debug!(message = %sm.message.id, "decryption retry: {e}");
                }
            }
        }
        // More to do when a key may still arrive, or when opening some of a
        // full page moved the window: retrying a page nothing opened and
        // nothing may open would only fetch the same rows again.
        let more = waiting || (!opened.is_empty() && full);
        let _ = tx.send(AppEvent::Decrypted(chat, opened, more));
    });
}

impl App {
    pub fn open_chat(&mut self, mid: String) {
        if self.chats.iter().any(|c| c.mid == mid && c.invited) {
            self.status = format!(
                "invitation to {} — {}",
                self.name(&mid),
                keymap::with_keys(keymap::Ctx::ChatList, keymap::Cmd::Confirm, "to join or decline")
            );
            return;
        }
        let mut mark = None;
        let mut has_unread = false;
        let on = self.read_receipts();
        if let Some(c) = self.chats.iter_mut().find(|c| c.mid == mid) {
            has_unread = c.unread > 0 || c.last_seen != c.last_id;
            if has_unread {
                self.unread_divider = Some((
                    mid.clone(),
                    c.last_seen
                        .clone()
                        .map(Unread::After)
                        .unwrap_or(Unread::Last(c.unread)),
                ));
                mark = c.last_id.clone();
            } else if self.open.as_deref() != Some(mid.as_str()) {
                self.unread_divider = None;
            }
            // With receipts off the chat stays unread, as it does on the server.
            if on {
                c.unread = 0;
                c.last_seen = c.last_id.clone();
            }
        } else if self.open.as_deref() != Some(mid.as_str()) {
            self.unread_divider = None;
        }
        self.jump_unread = has_unread;
        if !self.messages.contains_key(&mid) {
            let stored = self.store.messages(&mid, 200, None).unwrap_or_default();
            let sealed = stored
                .iter()
                .any(|m| m.message.is_e2ee() || m.e2ee_error.is_some());
            if !stored.is_empty() {
                self.messages
                    .insert(mid.clone(), stored.iter().filter_map(stored_to_ui).collect());
            }
            if sealed {
                self.retry_decryption(&mid);
            }
        }
        if !self.read_marks.contains_key(&mid) {
            let marks = self.store.read_marks(&mid).unwrap_or_default();
            self.read_marks.insert(mid.clone(), marks);
        }
        let empty = self.messages.get(&mid).is_none_or(Vec::is_empty);
        let suspect = self.stale.contains(&mid) || self.resync.contains(&mid);
        if (empty || suspect) && self.loading.insert(mid.clone()) {
            self.status = "loading…".into();
            spawn_history(
                self.client.clone(),
                self.tx.clone(),
                self.store.clone(),
                mid.clone(),
            );
        }
        self.note_read(&mid, mark.as_deref());
        self.persist_chat(&mid);
        if has_unread && on {
            // A pinned chat that floated while unread returns to its pin position.
            self.sort_chats(self.selected_mid());
        }
        self.switch_draft(Some(&mid));
        self.open = Some(mid.clone());
        self.scroll = 0;
        self.sel = None;
        self.plugins_chat_opened(&mid);
    }

    /// Write a chat-list entry (with its name and picture) to the store.
    pub fn persist_chat(&self, mid: &str) {
        let Some(c) = self.chats.iter().find(|c| c.mid == mid) else {
            return;
        };
        let row = ChatRow {
            mid: c.mid.clone(),
            name: self.names.get(mid).cloned().unwrap_or_default(),
            picture: self.picture_paths.get(mid).cloned(),
            preview: c.preview.clone(),
            last_message_id: c.last_id.clone(),
            last_time: c.last_time,
            unread: c.unread,
            invited: c.invited,
            muted: c.muted,
            last_seen: c.last_seen.clone(),
        };
        self.saved(self.store.upsert_chat(&row));
    }

    /// Take a chat's preview from `sm`, the chat's newest stored message,
    /// unless the chat already points at a newer message (one the store does
    /// not have yet). History in the store says more than a preview left from
    /// when the message was only known sealed, or by an older rune: it is
    /// decrypted, and its wording is the current one. The row is written back
    /// so the preview survives a restart.
    pub fn take_stored_preview(&mut self, chat: &str, sm: &StoredMessage) {
        let text = preview_of_stored(sm);
        let time = sm.message.created_time.unwrap_or(0);
        let id = sm.message.id.clone();
        let Some(c) = self.chats.iter_mut().find(|c| c.mid == chat) else {
            return;
        };
        // A pending invitation has no messages: keep the invitation line.
        if c.invited {
            return;
        }
        let known = match c.last_id.as_deref() {
            Some(last) => message_id_cmp(&id, last).is_ge(),
            None if time > 0 => c.last_time == 0 || time >= c.last_time,
            // A stored message with no time only fills a blank preview.
            None => c.preview.is_empty(),
        };
        if !known {
            return;
        }
        if c.preview == text && c.last_id.as_deref() == Some(id.as_str()) {
            return;
        }
        c.preview = text.clone();
        c.last_id = Some(id.clone());
        c.last_time = c.last_time.max(time);
        // Derived from the store, so a failed write only costs a recomputation.
        let _ = self.store.update_chat(chat, |row| {
            row.preview = text;
            row.last_message_id = Some(id);
            row.last_time = row.last_time.max(time);
        });
    }

    /// The preview of one chat, from its stored history.
    pub fn preview_from_store(&mut self, chat: &str) {
        if let Ok(Some(sm)) = self.store.newest_message(chat) {
            self.take_stored_preview(chat, &sm);
        }
    }

    /// Every chat's preview, from what the store holds (at start-up, and when
    /// the server's chat list is merged over it).
    pub fn previews_from_store(&mut self) {
        for (chat, sm) in self.store.newest_messages().unwrap_or_default() {
            self.take_stored_preview(&chat, &sm);
        }
    }

    /// Put the message line away with the open chat and bring back `to`'s.
    fn switch_draft(&mut self, to: Option<&str>) {
        if self.open.as_deref() == to {
            return;
        }
        let draft = Draft {
            input: std::mem::take(&mut self.input),
            replying: self.replying.take(),
        };
        if let Some(from) = self.open.clone() {
            self.save_draft(&from, &draft.input);
            if !draft.input.as_str().trim().is_empty() {
                self.drafts.insert(from, draft);
            }
        }
        if let Some(d) = to.and_then(|mid| self.drafts.remove(mid)) {
            self.input = d.input;
            self.replying = d.replying;
        }
    }

    /// Keep a chat's draft text across restarts (or forget it once empty).
    fn save_draft(&self, mid: &str, input: &TextInput) {
        let key = format!("{DRAFT_KEY}{mid}");
        self.saved(match input.as_str().trim() {
            "" => self.store.remove(&key),
            _ => self.store.set(&key, input.as_str()),
        });
    }

    /// The open chat's draft, at exit.
    pub fn save_open_draft(&self) {
        if let Some(mid) = &self.open {
            self.save_draft(mid, &self.input);
        }
    }

    pub fn find_msg(&self, id: &str) -> Option<&UiMsg> {
        self.messages.values().flatten().find(|m| m.id == id)
    }

    pub fn find_msg_mut(&mut self, id: &str) -> Option<&mut UiMsg> {
        self.messages.values_mut().flatten().find(|m| m.id == id)
    }

    /// Add older messages at the top of a chat.
    pub fn prepend(&mut self, chat: &str, older: Vec<UiMsg>) -> usize {
        let list = self.messages.entry(chat.to_owned()).or_default();
        let have: HashSet<String> = list.iter().map(|m| m.id.clone()).collect();
        let older: Vec<UiMsg> = older.into_iter().filter(|m| !have.contains(&m.id)).collect();
        let n = older.len();
        list.splice(0..0, older);
        if self.open.as_deref() == Some(chat) {
            self.sel = self.sel.map(|i| i + n);
        }
        n
    }

    /// Scrolled past the oldest loaded message: load more (store first, then LINE).
    pub fn load_older(&mut self) {
        let Some(chat) = self.open.clone() else { return };
        if self.older_loading.contains(&chat) || self.no_older.contains(&chat) || self.loading.contains(&chat)
        {
            return;
        }
        let Some(list) = self.messages.get(&chat) else {
            return;
        };
        let Some(oldest) = list.iter().find(|m| !m.id.is_empty()).cloned() else {
            return;
        };
        let stored = self
            .store
            .messages(&chat, 100, Some(&oldest.id))
            .unwrap_or_default();
        if !stored.is_empty() {
            let ui = stored.iter().filter_map(stored_to_ui).collect();
            let n = self.prepend(&chat, ui);
            self.status = format!("{n} older messages");
            return;
        }
        self.older_loading.insert(chat.clone());
        self.status = "loading older messages…".into();
        spawn_older(
            self.client.clone(),
            self.tx.clone(),
            chat,
            oldest.id,
            oldest.delivered,
        );
    }

    /// Rebuild a chat's loaded messages from the store (time order), keeping
    /// at least `keep` of the newest, the selection, and anything not stored yet.
    pub fn reload_from_store(&mut self, chat: &str, keep: usize) {
        let selected = (self.open.as_deref() == Some(chat))
            .then(|| self.selected_msg().map(|m| m.id.clone()))
            .flatten();
        let stored = self.store.messages(chat, keep, None).unwrap_or_default();
        let mut all: Vec<UiMsg> = stored.iter().filter_map(stored_to_ui).collect();
        for m in self.messages.remove(chat).unwrap_or_default() {
            if m.id.is_empty() {
                all.push(m);
            }
        }
        self.messages.insert(chat.to_owned(), all);
        if let Some(id) = selected {
            self.sel = self.open_messages().iter().position(|m| m.id == id);
        }
    }

    pub fn open_messages(&self) -> &[UiMsg] {
        self.open
            .as_ref()
            .and_then(|c| self.messages.get(c))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn selected_msg(&self) -> Option<&UiMsg> {
        self.sel.and_then(|i| self.open_messages().get(i))
    }

    pub fn can_unsend(&self, m: &UiMsg) -> bool {
        m.from == self.me && !m.unsent && !m.id.is_empty()
    }

    /// `c` on a selected message: its text to the clipboard.
    pub fn copy_selected(&mut self) {
        let Some(m) = self.selected_msg() else { return };
        if !m.copyable() {
            self.status = "only a text message can be copied".into();
            return;
        }
        let text = m.text.clone();
        let n = text.chars().count();
        let what = if n == 1 { "character" } else { "characters" };
        self.status = match clipboard::copy(&text, &self.tx) {
            clipboard::Via::Program(_) => format!("copied {n} {what}"),
            clipboard::Via::Terminal => {
                format!("copied {n} {what} through the terminal (if it allows that: OSC 52)")
            }
        };
    }

    /// `r` on a selected message: the next text message quotes it.
    pub fn start_reply(&mut self) {
        // From the viewer's menu: typing happens in the message line.
        if self.viewer.is_some() {
            self.close_viewer();
        }
        let Some(m) = self.selected_msg().filter(|m| !m.id.is_empty()) else {
            self.status = "this message cannot be replied to yet".into();
            return;
        };
        self.replying = Some(m.id.clone());
        self.focus = Focus::Input;
        self.status = format!(
            "replying — {}{}{}",
            keymap::with_keys(keymap::Ctx::Compose, keymap::Cmd::Confirm, "send"),
            keymap::HINT_SEP,
            keymap::with_keys(keymap::Ctx::Compose, keymap::Cmd::Back, "cancel")
        );
    }

    /// `g` on a reply: select the message it quotes.
    pub fn goto_quoted(&mut self) {
        let Some(id) = self.selected_msg().and_then(|m| m.reply_to.clone()) else {
            self.status = "not a reply".into();
            return;
        };
        match self.open_messages().iter().position(|m| m.id == id) {
            Some(i) => {
                // The viewer would keep showing the reply while the quote is selected.
                if self.viewer.is_some() {
                    self.close_viewer();
                }
                self.select_msg(Some(i));
            }
            None => self.status = "the quoted message is older than the loaded history".into(),
        }
    }

    /// "Name: text" of a quoted message in `chat`, if it is loaded.
    pub fn quote(&self, chat: &str, id: &str, max: usize) -> String {
        let q = self
            .messages
            .get(chat)
            .and_then(|l| l.iter().find(|m| m.id == id));
        self.quote_line(q, max)
    }

    pub fn quote_line(&self, q: Option<&UiMsg>, max: usize) -> String {
        match q {
            Some(q) => {
                let flat = q.text.replace(['\r', '\n'], " ");
                ellipsize(&format!("{}: {}", self.name(&q.from), flat.trim()), max)
            }
            None => "an earlier message".into(),
        }
    }

    /// Select a message and keep it in view (`None` changes nothing).
    pub fn select_msg(&mut self, i: Option<usize>) {
        if i.is_none() {
            return;
        }
        self.sel = i;
        self.focus = Focus::Messages;
        self.follow_sel = true;
    }

    /// Scroll the conversation; positive is towards older messages.
    pub fn scroll_by(&mut self, lines: isize) {
        if lines > 0 && self.at_top {
            self.load_older();
        }
        self.scroll = self.scroll.saturating_add_signed(lines);
        self.follow_sel = false;
    }

    pub fn act_on_selected(&mut self, after: After) {
        if let Some(m) = self.selected_msg().cloned() {
            self.fetch_full(&m, after);
        }
    }

    /// Web links of a message: in its text, then in QR codes in its picture.
    pub fn links_of(&self, m: &UiMsg) -> Vec<String> {
        let mut out: Vec<String> = links::find_links(&m.text)
            .into_iter()
            .map(|r| m.text[r].to_owned())
            .collect();
        for code in self.qr.get(&m.id).into_iter().flatten() {
            if links::is_web_link(code) {
                out.push(code.trim().to_owned());
            } else {
                out.extend(links::find_links(code).into_iter().map(|r| code[r].to_owned()));
            }
        }
        out
    }

    pub fn open_link(&mut self, url: &str) {
        self.status = match links::open_url(url) {
            Ok(()) => format!("opened {url}"),
            Err(e) => format!("could not open link: {e}"),
        };
    }

    /// Open the first link of the selected message (text or QR code).
    pub fn open_selected_link(&mut self) -> bool {
        let Some(m) = self.selected_msg().cloned() else {
            return false;
        };
        match self.links_of(&m).first() {
            Some(url) => {
                let url = url.clone();
                self.open_link(&url);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[tokio::test]
    async fn reply_to_selected_message() {
        let mut a = app();
        a.names.insert("Ume".into(), "Me".into());
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Enter); // open "Ua"
        key(&mut a, KeyCode::Up);
        key(&mut a, KeyCode::Up); // select m1
        key(&mut a, KeyCode::Char('r'));
        assert_eq!((a.replying.as_deref(), a.focus), (Some("01"), Focus::Input));
        assert_eq!(a.quote("Ua", "01", 40), "You: m1");
        assert_eq!(a.quote("Ua", "nope", 40), "an earlier message");
        key(&mut a, KeyCode::Esc);
        assert_eq!(
            (a.replying.as_deref(), a.focus),
            (None, Focus::Input),
            "Esc cancels first"
        );

        key(&mut a, KeyCode::Up);
        key(&mut a, KeyCode::Char('r'));
        for c in "ok".chars() {
            key(&mut a, KeyCode::Char(c));
        }
        key(&mut a, KeyCode::Enter);
        assert_eq!(
            (a.replying.as_deref(), a.input.as_str()),
            (None, ""),
            "sending consumes it"
        );

        // "Go to quoted message" on a reply selects the message it quotes.
        let msgs = a.messages.get_mut("Ua").unwrap();
        msgs[2].reply_to = Some("00".into());
        a.focus = Focus::Messages;
        a.select_msg(Some(2));
        a.run_action(Action::GotoQuoted);
        assert_eq!(a.sel, Some(0));
        a.run_action(Action::GotoQuoted);
        assert_eq!(a.status, "not a reply");

        // Switching chats drops a pending reply.
        key(&mut a, KeyCode::Char('r'));
        a.open_chat("Ub".into());
        assert_eq!(a.replying, None);
    }

    #[test]
    fn opens_links_from_selected_message() {
        let mut a = app();
        a.messages.get_mut("Ua").unwrap()[2].text = "see https://example.com/x".into();
        a.qr.insert(
            "01".into(),
            vec!["https://qr.example/y".into(), "WIFI:S:home;;".into()],
        );
        let m2 = a.messages["Ua"][2].clone();
        let m1 = a.messages["Ua"][1].clone();
        assert_eq!(a.links_of(&m2), ["https://example.com/x"]);
        assert_eq!(
            a.links_of(&m1),
            ["https://qr.example/y"],
            "non-web QR text is not a link"
        );
    }

    #[test]
    fn scrolled_up_conversations_say_newer_messages_are_below() {
        let mut a = app();
        a.open = Some("Ua".into());
        let long: Vec<UiMsg> = (0..40)
            .map(|j| UiMsg {
                id: format!("{j}"),
                text: format!("message {j}"),
                ..a.messages["Ua"][0].clone()
            })
            .collect();
        a.messages.insert("Ua".into(), long);
        assert!(!screen(&mut a).contains("newer messages"));
        a.scroll = 10;
        assert!(screen(&mut a).contains("newer messages · PgDn"));
    }

    #[test]
    fn drafts_stay_with_their_chat() {
        let mut a = app();
        a.enter_chat("Ua".into());
        type_text(&mut a, "for A");
        a.replying = Some("01".into());
        a.enter_chat("Ub".into());
        assert_eq!((a.input.as_str(), a.replying.as_deref()), ("", None));
        let shown = screen(&mut a);
        assert!(
            shown.contains("✎ for A"),
            "the chat list shows the draft: {shown}"
        );
        type_text(&mut a, "for B");
        // Enter in another chat never sends A's draft there.
        a.enter_chat("Ua".into());
        assert_eq!((a.input.as_str(), a.replying.as_deref()), ("for A", Some("01")));
        assert_eq!(
            a.store.get("cache.draft.Ub").unwrap().as_deref(),
            Some("for B"),
            "kept across restarts"
        );
        // At exit the open chat's draft is kept too; an emptied one is forgotten.
        a.save_open_draft();
        let (tx, _rx) = mpsc::unbounded_channel();
        let b = App::new(a.client.clone(), "Ume".into(), tx, a.store.clone());
        assert_eq!(b.drafts.get("Ua").map(|d| d.input.as_str()), Some("for A"));
        a.input.clear();
        a.enter_chat("Ub".into());
        assert_eq!(a.store.get("cache.draft.Ua").unwrap(), None);
        assert!(!a.drafts.contains_key("Ua"));
        // Removing a chat drops its draft.
        a.enter_chat("Ua".into());
        a.remove_chat("Ub");
        assert!(!a.drafts.contains_key("Ub"));
        assert_eq!(a.store.get("cache.draft.Ub").unwrap(), None);
    }

    #[test]
    fn reply_and_quote_from_the_viewer_menu_close_the_viewer() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.focus = Focus::Messages;
        a.messages.get_mut("Ua").unwrap()[2].reply_to = Some("00".into());
        a.sel = Some(2);
        a.viewer = Some("02".into());
        a.run_action(Action::Reply("02".into()));
        assert_eq!((a.viewer.as_deref(), a.focus), (None, Focus::Input));
        type_text(&mut a, "ok");
        assert_eq!(a.input, "ok", "typing reaches the message line");

        a.sel = Some(2);
        a.viewer = Some("02".into());
        a.run_action(Action::GotoQuoted);
        assert_eq!((a.viewer.as_deref(), a.sel), (None, Some(0)));
    }

    #[test]
    fn leaving_the_open_chat_clears_what_belonged_to_it() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.focus = Focus::Messages;
        a.sel = Some(0);
        a.viewer = Some("00".into());
        a.replying = Some("01".into());
        a.typing
            .insert("Ua".into(), ("Ub".into(), std::time::Instant::now()));
        a.no_older.insert("Ua".into());
        a.on_event(AppEvent::Left("Ua".into(), Ok(())));
        assert!(a.open.is_none() && a.viewer.is_none() && a.replying.is_none());
        assert!(!a.typing.contains_key("Ua") && !a.no_older.contains("Ua"));
        assert_eq!(a.focus, Focus::Chats);
    }

    #[tokio::test]
    async fn copy_puts_a_text_message_on_the_clipboard_and_nothing_else() {
        let copied = || clipboard::COPIED.with(|c| c.borrow().clone());
        let mut a = app();
        a.open_chat("Ua".into());
        a.select_msg(Some(1));
        key(&mut a, KeyCode::Char('c'));
        assert_eq!(copied(), ["m1"]);
        assert_eq!(a.status, "copied 2 characters");
        assert_eq!(a.focus, Focus::Messages, "c is not typed");
        // The message menu offers it too, with its key.
        key(&mut a, KeyCode::Char('m'));
        let Some(Modal::Menu(m)) = &a.modal else {
            panic!("message menu")
        };
        assert!(
            m.items.iter().any(|(l, _)| l == "📋 Copy text\tc"),
            "{:?}",
            m.items
        );
        choose(&mut a, "Copy text");
        assert_eq!(copied(), ["m1", "m1"]);
        // Nothing to copy from an unsent message (or media, sealed text, …).
        a.messages.get_mut("Ua").unwrap()[1].unsent = true;
        a.select_msg(Some(1));
        key(&mut a, KeyCode::Char('c'));
        assert!(a.status.contains("only a text message"), "{}", a.status);
        key(&mut a, KeyCode::Char('m'));
        let Some(Modal::Menu(m)) = &a.modal else {
            panic!("message menu")
        };
        assert!(!m.items.iter().any(|(l, _)| l.contains("Copy")));
        assert_eq!(copied().len(), 2);
        let sealed: Message = serde_json::from_value(serde_json::json!({
            "id": "9", "contentType": 0, "chunks": ["a", "b", "c", "d", "e"],
            "contentMetadata": {"e2eeVersion": "2"}
        }))
        .unwrap();
        assert!(sealed.is_e2ee() && !to_ui(&sealed, None).unwrap().copyable());
        let image: Message =
            serde_json::from_value(serde_json::json!({"id": "8", "contentType": 1})).unwrap();
        assert!(!to_ui(&image, None).unwrap().copyable());
        let text: Message =
            serde_json::from_value(serde_json::json!({"id": "7", "contentType": 0, "text": "hi"})).unwrap();
        assert!(to_ui(&text, None).unwrap().copyable());
        assert!(!to_ui(&text, Some("no key")).unwrap().copyable());
    }

    #[tokio::test]
    async fn previews_come_from_stored_history() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_chat(&ChatRow {
                mid: "Ua".into(),
                preview: "🔒 [sealed]".into(),
                last_message_id: Some("102".into()),
                last_time: 3000,
                ..Default::default()
            })
            .unwrap();
        let msgs = [
            at("100", "Ua", "Ume", 1000, "old"),
            at("101", "Ua", "Ume", 2000, "hello"),
            at("102", "Ua", "Ume", 3000, "see you"),
        ];
        store.put_messages("Ua", &msgs, None).unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut a = App::new(
            Client::new(Config::default()).unwrap(),
            "Ume".into(),
            tx,
            store.clone(),
        );
        a.no_read_receipts_flag = true;
        assert_eq!(a.chats[0].preview, "see you", "history, not the stale row");
        assert_eq!(
            store.chat("Ua").unwrap().unwrap().preview,
            "see you",
            "written back for the next run"
        );

        // The server knows a message the store does not have: it wins.
        a.on_event(AppEvent::Chats(vec![ChatEntry {
            mid: "Ua".into(),
            last_id: Some("103".into()),
            last_time: 4000,
            preview: "newer".into(),
            ..Default::default()
        }]));
        assert_eq!(a.chats[0].preview, "newer");
        assert_eq!(a.chats[0].last_id.as_deref(), Some("103"));
    }

    #[tokio::test]
    async fn fetched_history_becomes_the_preview() {
        let mut a = app();
        a.chats[0].preview = "🔒 [sealed]".into();
        let history = vec![
            at("100", "Ua", "Ume", 1000, "old"),
            at("101", "Ua", "Ume", 2000, "hello"),
            at("102", "Ua", "Ume", 3000, "see you"),
        ];
        a.on_event(AppEvent::History("Ua".into(), history));
        assert_eq!(a.chats[0].preview, "see you");
        assert_eq!(a.chats[0].last_id.as_deref(), Some("102"));
        assert_eq!(a.chats[0].last_time, 3000);
    }

    /// A message with a chosen time, for preview tests.
    fn at(id: &str, from: &str, to: &str, t: i64, text: &str) -> Message {
        serde_json::from_value(serde_json::json!({"id": id, "from": from, "to": to,
            "toType": if to.starts_with('C') { 2 } else { 0 }, "contentType": 0, "text": text,
            "createdTime": t.to_string()}))
        .unwrap()
    }
}
