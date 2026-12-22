//! Read receipts and what has been seen: the user's reads go through
//! `note_read` into `receipts::Receipts` and are sent one request per chat
//! while receipts are on (`flush_receipts`, `on_receipt`); with them off
//! nothing clears a chat's unread count (`mark_seen`). Also who else has
//! seen a message (`read_state`, `readers`).

use crate::*;

/// The members of `state` who have seen message `id`, sorted by mid; a read
/// receipt wins over an inference.
pub fn readers_in(state: &HashMap<String, Seen>, id: &str) -> Vec<(String, SeenBy)> {
    let covers = |mark: &str| message_id_cmp(mark, id).is_ge();
    let mut v: Vec<(String, SeenBy)> = state
        .iter()
        .filter_map(|(who, seen)| {
            let how = match (&seen.receipt, &seen.inferred) {
                (Some(r), _) if covers(r) => SeenBy::Receipt,
                (_, Some((i, how))) if covers(i) => *how,
                _ => return None,
            };
            Some((who.clone(), how))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// How many members have seen each message: [`readers_in`]'s count, for asking
/// about many messages of one chat (ids are parsed once).
pub struct ReaderCount<'a>(Vec<[Option<MessagePosition<'a>>; 2]>);

/// A message id, compared as [`message_id_cmp`] does.
#[derive(Clone, Copy)]
struct MessagePosition<'a>(&'a str, Option<i64>);

impl<'a> MessagePosition<'a> {
    fn new(id: &'a str) -> Self {
        MessagePosition(id, id.parse().ok())
    }

    fn covers(self, other: Self) -> bool {
        match (self.1, other.1) {
            (Some(a), Some(b)) => a >= b,
            _ => message_id_cmp(self.0, other.0).is_ge(),
        }
    }
}

impl<'a> ReaderCount<'a> {
    pub fn new(state: &'a HashMap<String, Seen>) -> Self {
        ReaderCount(
            state
                .values()
                .map(|seen| {
                    [seen.receipt.as_ref(), seen.inferred.as_ref().map(|(id, _)| id)]
                        .map(|id| id.map(|id| MessagePosition::new(id)))
                })
                .collect(),
        )
    }

    pub fn of(&self, id: &str) -> usize {
        let id = MessagePosition::new(id);
        self.0
            .iter()
            .filter(|marks| marks.iter().flatten().any(|m| m.covers(id)))
            .count()
    }
}

/// How a failed read receipt request is handled: the server refusing that
/// position for good (a `TalkException`, e.g. the message is gone) drops it;
/// anything else — network, server trouble, token refresh — is retried.
fn receipt_outcome(e: &rune::Error) -> receipts::Outcome {
    match e.api() {
        Some(a)
            if a.talk_code.is_some()
                && !a.is_retryable()
                && !a.is_auth()
                && !a.must_refresh_token()
                && a.status < 500 =>
        {
            receipts::Outcome::Refused
        }
        _ => receipts::Outcome::Retry,
    }
}

impl App {
    pub fn read_receipts(&self) -> bool {
        self.prefs.read_receipts && !self.no_read_receipts_flag
    }

    /// `Ctrl-r`: the *Send read receipts* setting, from anywhere. Turned
    /// back on in a chat, what was read there meanwhile is marked read;
    /// other chats are marked when next opened (see `receipts.rs`).
    pub fn toggle_read_receipts(&mut self) {
        if self.no_read_receipts_flag {
            self.status = "read receipts are off for this run (--no-read-receipts)".into();
            return;
        }
        self.prefs.read_receipts ^= true;
        self.prefs.save(&self.store);
        self.receipts_switched();
        self.status = if self.prefs.read_receipts {
            "read receipts on: chats you read are marked read".into()
        } else {
            match keymap::global(keymap::Cmd::ReadReceipts) {
                key if key.is_empty() => {
                    "read receipts off: read without others seeing it (Settings › Chats turns them back on)"
                        .into()
                }
                key => format!("read receipts off: read without others seeing it ({key} turns them back on)"),
            }
        };
    }

    /// The *Send read receipts* setting changed (`Ctrl-r` or the settings
    /// page). Off: requests in flight are cancelled, their positions kept.
    /// On: what was read in the open chat meanwhile goes out.
    pub fn receipts_switched(&mut self) {
        if !self.read_receipts() {
            for ticket in self.receipts.disable() {
                if let Some(task) = self.receipt_tasks.remove(&ticket) {
                    task.abort();
                }
            }
            return;
        }
        match self.open.clone() {
            Some(open) if self.focused => {
                self.mark_seen(&open);
                self.note_read(&open, None);
            }
            _ => self.flush_receipts(),
        }
    }

    /// Clear `chat`'s unread count and divider position up to its newest
    /// message — only with read receipts on. With them off a chat stays
    /// unread, here as on the server, until it is read with them on or on
    /// another device (op 40, [`OpEvent::ChatChecked`]).
    fn mark_seen(&mut self, chat: &str) {
        if !self.read_receipts() {
            return;
        }
        let Some(c) = self.chats.iter_mut().find(|c| c.mid == chat) else {
            return;
        };
        if c.unread == 0 && c.last_seen == c.last_id {
            return;
        }
        c.unread = 0;
        c.last_seen = c.last_id.clone();
        self.persist_chat(chat);
        self.sort_chats(self.selected_mid());
    }

    /// The user read `chat` (they are in it) up to `id`, or saw nothing new
    /// there (`None`: being there still approves what was read with
    /// receipts off). With receipts on it is sent; off, it is held — also
    /// under `--no-read-receipts`, which counts as off: held reads go out
    /// only when the user is in that chat again in a run with receipts on.
    pub fn note_read(&mut self, chat: &str, id: Option<&str>) {
        let on = self.read_receipts();
        let changed = match id {
            Some(id) => self.receipts.read(chat, id, on),
            None => on && self.receipts.promote(chat),
        };
        if changed {
            self.persist_receipt(chat);
        }
        self.flush_receipts();
    }

    pub fn persist_receipt(&self, chat: &str) {
        let (approved, held) = self.receipts.row(chat);
        self.saved(self.store.set_pending_receipt(chat, approved, held));
    }

    /// Start the read receipt requests that are due (none while receipts are off).
    pub fn flush_receipts(&mut self) {
        for s in self.receipts.take_due(self.read_receipts()) {
            self.start_receipt(s);
        }
    }

    #[cfg(not(test))]
    fn start_receipt(&mut self, s: receipts::Send) {
        let (client, tx, ticket) = (self.client.clone(), self.tx.clone(), s.ticket);
        let lost = AppEvent::Receipt(s.clone(), receipts::Outcome::Retry);
        let report = tx.clone();
        let task = guard::spawn(report, lost, async move {
            let outcome = match client.mark_read(&s.chat, &s.id).await {
                Ok(()) => receipts::Outcome::Acked,
                Err(e) => {
                    tracing::warn!("read receipt for {} up to {} failed: {e}", s.chat, s.id);
                    receipt_outcome(&e)
                }
            };
            let _ = tx.send(AppEvent::Receipt(s, outcome));
        });
        self.receipt_tasks.insert(ticket, task.abort_handle());
    }

    #[cfg(test)]
    fn start_receipt(&mut self, s: receipts::Send) {
        self.sent_receipts.push(s);
    }

    /// A read receipt request ended.
    pub fn on_receipt(&mut self, s: receipts::Send, outcome: receipts::Outcome) {
        self.receipt_tasks.remove(&s.ticket);
        let (changed, next) = self.receipts.finished(&s, outcome);
        if changed {
            self.persist_receipt(&s.chat);
        }
        let job = Job::Receipt(s.chat);
        match next {
            receipts::Next::BackOff => {
                self.retry.failed(job, Instant::now());
            }
            receipts::Next::Flush => {
                self.retry.succeeded(&job);
                self.flush_receipts();
            }
            receipts::Next::Nothing => {
                if outcome != receipts::Outcome::Retry {
                    self.retry.succeeded(&job);
                }
            }
        }
    }

    /// The terminal gained or lost focus. Coming back to the open chat reads
    /// what arrived there meanwhile (marked read with read receipts on).
    pub fn on_focus(&mut self, focused: bool) {
        self.focused = focused;
        if !focused {
            // The release of a key held while leaving never arrives.
            self.held_keys.clear();
            self.sync_held();
            return;
        }
        let Some(open) = self.open.clone() else {
            return;
        };
        let on = self.read_receipts();
        let Some(c) = self.chats.iter_mut().find(|c| c.mid == open) else {
            return;
        };
        let last = c.last_id.clone();
        let new = last.is_some() && c.last_seen != last;
        if new && on {
            self.mark_seen(&open);
        }
        self.note_read(&open, if new { last.as_deref() } else { None });
    }

    pub fn unread_index(&self, chat: &str, msgs: &[UiMsg]) -> Option<usize> {
        let (divider_chat, unread) = self.unread_divider.as_ref()?;
        if divider_chat != chat {
            return None;
        }
        match unread {
            Unread::After(anchor) => msgs
                .iter()
                .position(|m| !m.id.is_empty() && m.from != self.me && message_id_cmp(&m.id, anchor).is_gt()),
            Unread::Last(n) => msgs
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, m)| !m.id.is_empty() && m.from != self.me)
                .nth(n.saturating_sub(1) as usize)
                .map(|(i, _)| i),
        }
    }

    /// How far each member (other than us) is known to have seen `chat`:
    /// their read receipts, and what their own messages and reactions imply.
    /// LINE answers no read history, so the latter is all there is for reads
    /// from before rune was listening.
    pub fn read_state(&self, chat: &str) -> HashMap<String, Seen> {
        let mut state: HashMap<String, Seen> = HashMap::new();
        for (reader, id) in self.read_marks.get(chat).into_iter().flatten() {
            if *reader != self.me {
                state.entry(reader.clone()).or_default().receipt = Some(id.clone());
            }
        }
        for m in self.messages.get(chat).into_iter().flatten() {
            if m.id.is_empty() {
                continue;
            }
            let writer = m.written.then_some((m.from.as_str(), SeenBy::WroteLater));
            let reactors = m.reactions.iter().map(|r| (r.from.as_str(), SeenBy::Reacted));
            for (who, how) in writer.into_iter().chain(reactors) {
                if who.is_empty() || who == self.me {
                    continue;
                }
                let seen = state.entry(who.to_owned()).or_default();
                if seen
                    .inferred
                    .as_ref()
                    .is_none_or(|(id, _)| message_id_cmp(&m.id, id).is_gt())
                {
                    seen.inferred = Some((m.id.clone(), how));
                }
            }
        }
        state
    }

    /// Who (other than us) has seen message `id` in `chat` as far as we know,
    /// and how we know, sorted by mid.
    pub fn readers(&self, chat: &str, id: &str) -> Vec<(String, SeenBy)> {
        readers_in(&self.read_state(chat), id)
    }

    /// The newest message of `chat` older than `id` that is still there
    /// (not unsent), from what is loaded or else the store.
    pub fn read_before(&self, chat: &str, id: &str) -> Option<String> {
        let older = |m: &str| message_id_cmp(m, id).is_lt();
        if let Some(m) = self.messages.get(chat).and_then(|list| {
            list.iter()
                .filter(|m| !m.unsent && older(&m.id))
                .max_by(|a, b| message_id_cmp(&a.id, &b.id))
        }) {
            return Some(m.id.clone());
        }
        let stored = self.store.messages(chat, 20, Some(id)).unwrap_or_default();
        stored
            .iter()
            .rev()
            .find(|m| !m.unsent && older(&m.message.id))
            .map(|m| m.message.id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn unread_divider_is_rendered_once_at_the_read_boundary() {
        let mut a = unread_app(Some("1"), 2);
        let screen = screen(&mut a);
        assert_eq!(screen.matches("Unread Messages").count(), 1, "{screen}");
        let last_read = screen.find("last read message").unwrap();
        let divider = screen.find("Unread Messages").unwrap();
        let first_unread = screen.find("first unread message").unwrap();
        assert!(last_read < divider && divider < first_unread, "{screen}");
    }

    #[test]
    fn unread_divider_stays_until_another_chat_is_opened() {
        let mut a = unread_app(Some("1"), 2);
        a.on_operation(op(serde_json::json!({
            "revision": 1, "type": 40, "param1": "Ua", "param2": "3", "param3": "0"
        })));
        a.on_operation(op(serde_json::json!({
            "revision": 2, "type": 25, "message": sent("4", "Ume", "Ua", "my reply")
        })));
        assert_eq!(a.unread_index("Ua", a.open_messages()), Some(1));
        assert!(screen(&mut a).contains("Unread Messages"));

        a.open_chat("Ub".into());
        a.open_chat("Ua".into());
        assert!(a.unread_divider.is_none());
    }

    #[test]
    fn ctrl_r_toggles_read_receipts_unless_the_flag_forbids_them() {
        let mut a = unread_app(Some("1"), 2);
        a.no_read_receipts_flag = false;
        a.prefs.read_receipts = true;
        key_with_modifiers(&mut a, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(!a.read_receipts());
        let shown = screen(&mut a);
        assert_eq!(
            shown.matches("◌ receipts off").count(),
            1,
            "the status line: {shown}"
        );
        a.focus = Focus::Input;
        key_with_modifiers(&mut a, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(a.read_receipts());
        assert_eq!(a.input.as_str(), "", "the chord is not typed");
        assert!(!screen(&mut a).contains("receipts off"));

        a.no_read_receipts_flag = true;
        key_with_modifiers(&mut a, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(a.prefs.read_receipts && !a.read_receipts());
    }

    #[tokio::test]
    async fn with_receipts_off_nothing_clears_unread() {
        let mut a = receipts_app(false);
        let chat = |a: &App| {
            let c = a.chats.iter().find(|c| c.mid == "Ua").unwrap();
            (c.unread, c.last_seen.clone())
        };
        let still = (2, Some("1".to_owned()));
        a.open_chat("Ua".into());
        assert_eq!(chat(&a), still, "opening does not read it");
        assert!(
            a.unread_divider.is_some(),
            "the divider still shows where unread starts"
        );
        a.on_focus(false);
        a.on_focus(true);
        assert_eq!(chat(&a), still, "nor does coming back to it");
        // A message arriving in the open chat counts as unread too.
        a.on_operation(op(serde_json::json!({
            "revision": 1, "type": 26, "message": sent("4", "Ua", "Ume", "more")
        })));
        assert_eq!(chat(&a).0, 3);
        // Neither our own reply nor the server's chat list clears it.
        a.on_operation(op(serde_json::json!({
            "revision": 2, "type": 25, "message": sent("5", "Ume", "Ua", "reply")
        })));
        a.on_event(AppEvent::Chats(vec![ChatEntry {
            mid: "Ua".into(),
            last_id: Some("5".into()),
            unread: 3,
            last_seen: Some("1".into()),
            ..Default::default()
        }]));
        assert_eq!(chat(&a), (3, Some("1".to_owned())));
        assert_eq!(a.store.chat("Ua").unwrap().unwrap().unread, 3, "nor in the store");
        assert!(take_sent(&mut a).is_empty(), "nothing marked read");
        // Turned on while in the chat: read now.
        toggle_receipts(&mut a);
        assert_eq!(chat(&a), (0, Some("5".to_owned())));
    }

    /// `unread_app` with read receipts allowed for this run and set to `on`;
    /// `Ua` (messages 1–3, read up to 1) is not open yet.
    fn receipts_app(on: bool) -> App {
        let mut a = unread_app(Some("1"), 2);
        a.open_chat("Ub".into());
        let c = a.chats.iter_mut().find(|c| c.mid == "Ua").unwrap();
        c.last_seen = Some("1".into());
        c.unread = 2;
        a.no_read_receipts_flag = false;
        a.prefs.read_receipts = on;
        a
    }

    fn stored_receipts(a: &App) -> Vec<(String, Option<String>, Option<String>)> {
        a.store.pending_receipts().unwrap()
    }

    fn row(
        chat: &str,
        approved: Option<&str>,
        held: Option<&str>,
    ) -> (String, Option<String>, Option<String>) {
        (chat.into(), approved.map(Into::into), held.map(Into::into))
    }

    fn take_sent(a: &mut App) -> Vec<(String, String)> {
        a.sent_receipts.drain(..).map(|s| (s.chat, s.id)).collect()
    }

    fn toggle_receipts(a: &mut App) {
        key_with_modifiers(a, KeyCode::Char('r'), KeyModifiers::CONTROL);
    }

    #[test]
    fn reading_with_receipts_on_sends_and_clears_on_acknowledgement() {
        let mut a = receipts_app(true);
        a.open_chat("Ua".into());
        let s = a.sent_receipts.clone();
        assert_eq!(take_sent(&mut a), vec![("Ua".into(), "3".into())]);
        assert_eq!(
            stored_receipts(&a),
            vec![row("Ua", Some("3"), None)],
            "kept until acknowledged"
        );
        a.on_event(AppEvent::Receipt(s[0].clone(), receipts::Outcome::Acked));
        assert!(stored_receipts(&a).is_empty());
        // Opening it again sends nothing: no duplicate.
        a.open_chat("Ub".into());
        a.open_chat("Ua".into());
        a.flush_receipts();
        assert!(take_sent(&mut a).is_empty());
    }

    #[test]
    fn read_while_off_is_sent_when_turned_back_on_in_that_chat() {
        let mut a = receipts_app(false);
        a.open_chat("Ua".into());
        a.flush_receipts();
        assert!(take_sent(&mut a).is_empty(), "never sent while off");
        assert_eq!(stored_receipts(&a), vec![row("Ua", None, Some("3"))]);
        toggle_receipts(&mut a);
        assert_eq!(take_sent(&mut a), vec![("Ua".into(), "3".into())]);
        assert_eq!(stored_receipts(&a), vec![row("Ua", Some("3"), None)]);
    }

    #[test]
    fn turned_on_in_another_chat_it_waits_until_the_chat_is_opened_again() {
        let mut a = receipts_app(false);
        a.open_chat("Ua".into());
        a.open_chat("Ub".into());
        toggle_receipts(&mut a);
        a.flush_receipts();
        assert!(take_sent(&mut a).is_empty(), "not in Ua any more");
        assert_eq!(stored_receipts(&a), vec![row("Ua", None, Some("3"))]);
        // Nothing new in Ua, but being there approves what was held.
        a.open_chat("Ua".into());
        assert_eq!(take_sent(&mut a), vec![("Ua".into(), "3".into())]);
    }

    #[test]
    fn turned_on_while_the_terminal_is_unfocused_it_waits_for_focus() {
        let mut a = receipts_app(false);
        a.open_chat("Ua".into());
        a.on_focus(false);
        toggle_receipts(&mut a);
        assert!(take_sent(&mut a).is_empty());
        a.on_focus(true);
        assert_eq!(take_sent(&mut a), vec![("Ua".into(), "3".into())]);
    }

    #[test]
    fn only_messages_actually_seen_are_held() {
        let mut a = receipts_app(false);
        a.open_chat("Ua".into());
        // Arrives while the terminal is in the background: not read.
        a.on_focus(false);
        a.on_operation(op(serde_json::json!({
            "revision": 1, "type": 26, "message": sent("4", "Ua", "Ume", "away")
        })));
        assert_eq!(stored_receipts(&a), vec![row("Ua", None, Some("3"))]);
        // Coming back shows it.
        a.on_focus(true);
        assert_eq!(stored_receipts(&a), vec![row("Ua", None, Some("4"))]);
        // Arrives while looking at the chat: read.
        a.on_operation(op(serde_json::json!({
            "revision": 2, "type": 26, "message": sent("5", "Ua", "Ume", "here")
        })));
        assert_eq!(stored_receipts(&a), vec![row("Ua", None, Some("5"))]);
        // Arrives in another chat: not read.
        a.on_operation(op(serde_json::json!({
            "revision": 3, "type": 26, "message": sent("6", "Ub", "Ume", "elsewhere")
        })));
        assert_eq!(stored_receipts(&a), vec![row("Ua", None, Some("5"))]);
        assert!(take_sent(&mut a).is_empty());
    }

    #[test]
    fn pending_receipts_survive_a_restart() {
        let mut a = receipts_app(false);
        a.open_chat("Ua".into());
        let mut b = receipts_app(true);
        b.open_chat("Ua".into());
        let msgs = a.messages["Ua"].clone();
        // Held in one store, approved but never acknowledged in another.
        for (store, sent) in [(a.store.clone(), false), (b.store.clone(), true)] {
            let (tx, _rx) = mpsc::unbounded_channel();
            let mut c = App::new(test_client(Config::default()), "Ume".into(), tx, store);
            c.prefs.read_receipts = true;
            c.chats.push(ChatEntry {
                mid: "Ua".into(),
                last_id: Some("3".into()),
                last_seen: Some("3".into()),
                ..Default::default()
            });
            c.messages.insert("Ua".into(), msgs.clone());
            c.flush_receipts();
            if sent {
                assert_eq!(
                    take_sent(&mut c),
                    vec![("Ua".into(), "3".into())],
                    "retried at start"
                );
            } else {
                assert!(take_sent(&mut c).is_empty(), "held until the chat is opened");
                c.open_chat("Ua".into());
                assert_eq!(take_sent(&mut c), vec![("Ua".into(), "3".into())]);
            }
        }
    }

    #[test]
    fn failed_receipts_retry_with_backoff_and_only_while_on() {
        let mut a = receipts_app(true);
        a.open_chat("Ua".into());
        let s = a.sent_receipts.drain(..).next().unwrap();
        a.on_event(AppEvent::Receipt(s, receipts::Outcome::Retry));
        let job = Job::Receipt("Ua".into());
        assert!(a.retry.contains(&job));
        a.flush_receipts();
        assert!(take_sent(&mut a).is_empty(), "waits out the backoff");
        assert_eq!(stored_receipts(&a), vec![row("Ua", Some("3"), None)]);
        let now = Instant::now();
        a.run_retries_at(now + Duration::from_secs(3));
        let s = a.sent_receipts.drain(..).next().unwrap();
        assert_eq!((s.chat.as_str(), s.id.as_str()), ("Ua", "3"));
        a.on_event(AppEvent::Receipt(s, receipts::Outcome::Retry));
        // Turned off before the next attempt: the retry sends nothing.
        toggle_receipts(&mut a);
        a.run_retries_at(now + Duration::from_secs(600));
        a.flush_receipts();
        assert!(take_sent(&mut a).is_empty());
        // Back on (still in the chat): sent, and acknowledged at last.
        toggle_receipts(&mut a);
        let s = a.sent_receipts.drain(..).next().unwrap();
        a.on_event(AppEvent::Receipt(s, receipts::Outcome::Acked));
        assert!(stored_receipts(&a).is_empty());
        assert!(!a.retry.contains(&job));
    }

    #[test]
    fn a_request_cancelled_by_turning_off_is_not_retried() {
        let mut a = receipts_app(true);
        a.open_chat("Ua".into());
        let s = a.sent_receipts.drain(..).next().unwrap();
        toggle_receipts(&mut a);
        // Its failure arrives after all.
        a.on_event(AppEvent::Receipt(s.clone(), receipts::Outcome::Retry));
        assert!(!a.retry.contains(&Job::Receipt("Ua".into())));
        a.flush_receipts();
        assert!(take_sent(&mut a).is_empty());
        assert_eq!(stored_receipts(&a), vec![row("Ua", Some("3"), None)]);
        // Or its success: the server has it, so it is done.
        a.on_event(AppEvent::Receipt(s, receipts::Outcome::Acked));
        assert!(stored_receipts(&a).is_empty());
    }

    #[test]
    fn a_read_on_another_device_settles_pending_receipts() {
        let mut a = receipts_app(false);
        a.open_chat("Ua".into());
        a.on_operation(op(serde_json::json!({
            "revision": 1, "type": 40, "param1": "Ua", "param2": "3"
        })));
        assert!(stored_receipts(&a).is_empty());
        toggle_receipts(&mut a);
        assert!(take_sent(&mut a).is_empty(), "nothing left to send");
    }

    #[test]
    fn an_unsent_pending_message_moves_the_receipt_back() {
        let mut a = receipts_app(false);
        a.open_chat("Ua".into());
        a.on_operation(op(serde_json::json!({
            "revision": 1, "type": 65, "param1": "Ua", "param2": "3"
        })));
        assert_eq!(stored_receipts(&a), vec![row("Ua", None, Some("2"))]);
        toggle_receipts(&mut a);
        assert_eq!(take_sent(&mut a), vec![("Ua".into(), "2".into())]);
    }

    #[test]
    fn a_refused_receipt_is_dropped() {
        let mut a = receipts_app(true);
        a.open_chat("Ua".into());
        let s = a.sent_receipts.drain(..).next().unwrap();
        a.on_event(AppEvent::Receipt(s, receipts::Outcome::Refused));
        assert!(stored_receipts(&a).is_empty());
        assert!(!a.retry.contains(&Job::Receipt("Ua".into())));
    }

    #[test]
    fn leaving_a_chat_forgets_its_receipt() {
        let mut a = receipts_app(false);
        a.open_chat("Ua".into());
        a.remove_chat("Ua");
        assert!(stored_receipts(&a).is_empty());
        toggle_receipts(&mut a);
        a.flush_receipts();
        assert!(take_sent(&mut a).is_empty());
    }

    #[test]
    fn the_no_read_receipts_flag_holds_reads_for_a_later_run() {
        let mut a = receipts_app(true);
        a.no_read_receipts_flag = true;
        a.open_chat("Ua".into());
        a.on_focus(false);
        a.on_focus(true);
        a.flush_receipts();
        assert!(take_sent(&mut a).is_empty(), "never sent in this run");
        assert_eq!(stored_receipts(&a), vec![row("Ua", None, Some("3"))]);
        // Ctrl-r cannot turn them on this run either.
        toggle_receipts(&mut a);
        a.flush_receipts();
        assert!(take_sent(&mut a).is_empty());
        // A later run without the flag sends it once the chat is open there.
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut b = App::new(test_client(Config::default()), "Ume".into(), tx, a.store.clone());
        b.prefs.read_receipts = true;
        b.chats.push(ChatEntry {
            mid: "Ua".into(),
            last_id: Some("3".into()),
            last_seen: Some("3".into()),
            ..Default::default()
        });
        b.messages.insert("Ua".into(), a.messages["Ua"].clone());
        b.flush_receipts();
        assert!(take_sent(&mut b).is_empty(), "not before the chat is open");
        b.open_chat("Ua".into());
        assert_eq!(take_sent(&mut b), vec![("Ua".into(), "3".into())]);
    }

    #[test]
    fn receipt_failures_are_retried_unless_the_server_refuses_the_position() {
        let api = |status: u16, gateway: Option<i64>, talk: Option<i64>| {
            rune::Error::Api(Box::new(rune::ApiError {
                path: "/api/talk/thrift/Talk/TalkService/sendChatChecked".into(),
                status,
                gateway_code: gateway,
                talk_code: talk,
                reason: None,
                raw: serde_json::Value::Null,
            }))
        };
        use receipts::Outcome::{Refused, Retry};
        assert_eq!(receipt_outcome(&rune::Error::Timeout("x".into())), Retry);
        assert_eq!(receipt_outcome(&rune::Error::LoginRequired), Retry);
        assert_eq!(receipt_outcome(&api(500, Some(10052), None)), Retry);
        assert_eq!(
            receipt_outcome(&api(200, Some(10051), Some(115))),
            Retry,
            "SHOULD_RETRY"
        );
        assert_eq!(
            receipt_outcome(&api(200, Some(10051), Some(119))),
            Retry,
            "token refresh"
        );
        assert_eq!(receipt_outcome(&api(200, Some(10051), Some(1))), Retry, "auth");
        assert_eq!(receipt_outcome(&api(200, Some(10051), Some(5))), Refused);
    }

    #[test]
    fn count_placed_unread_divider_keeps_its_message_as_others_arrive() {
        let mut a = unread_app(None, 2);
        a.on_operation(op(serde_json::json!({
            "revision": 1, "type": 26, "message": sent("4", "Ua", "Ume", "another")
        })));
        assert_eq!(a.unread_index("Ua", a.open_messages()), Some(1));
    }

    #[test]
    fn unread_divider_is_omitted_when_read_and_uses_count_without_an_anchor() {
        let mut a = unread_app(Some("3"), 0);
        assert!(a.unread_divider.is_none());
        assert!(!screen(&mut a).contains("Unread Messages"));

        let a = unread_app(None, 2);
        assert_eq!(a.unread_divider, Some(("Ua".into(), Unread::Last(2))));
        assert_eq!(a.unread_index("Ua", a.open_messages()), Some(1));
    }

    #[tokio::test]
    async fn messages_arriving_while_away_are_marked_read_on_return() {
        let mut a = app();
        a.no_read_receipts_flag = false;
        a.open_chat("Ua".into());
        a.on_focus(false);
        a.on_event(AppEvent::Incoming(Box::new(op(serde_json::json!({
            "revision": 7, "type": 26, "message": sent("900", "Ua", "Ume", "are you there?")})))));
        let chat = |a: &App| a.chats.iter().find(|c| c.mid == "Ua").cloned().unwrap();
        assert_eq!(chat(&a).last_id.as_deref(), Some("900"));
        assert_ne!(
            chat(&a).last_seen.as_deref(),
            Some("900"),
            "not read while the terminal is unfocused"
        );
        a.on_focus(true);
        assert_eq!(
            chat(&a).last_seen.as_deref(),
            Some("900"),
            "read once you are back"
        );
        // Focused: read as it arrives.
        a.on_event(AppEvent::Incoming(Box::new(op(serde_json::json!({
            "revision": 8, "type": 26, "message": sent("901", "Ua", "Ume", "ok")})))));
        assert_eq!(chat(&a).last_seen.as_deref(), Some("901"));
    }

    #[tokio::test]
    async fn read_by_combines_receipts_with_replies_and_reactions() {
        let mut a = app();
        // Stored from an earlier run, then a read arrives before the chat is
        // opened: both must count.
        a.store.set_read_mark("Cg", "Ua", "500", Some(1_000)).unwrap();
        a.on_event(AppEvent::Incoming(Box::new(op(serde_json::json!({
            "revision": 1, "type": 55, "param1": "Cg", "param2": "Ub", "param3": "500",
            "createdTime": "2000"})))));
        let msg = |id: &str, from: &str, content_type: i64| {
            to_ui(
                &serde_json::from_value::<Message>(serde_json::json!({"id": id, "from": from,
                    "to": "Cg", "toType": 2, "contentType": content_type, "text": "x"}))
                .unwrap(),
                None,
            )
            .unwrap()
        };
        let mut later = msg("503", "Ume", ct::TEXT);
        later.reactions = vec![MessageReaction {
            from: "Ue".into(),
            at: 0,
            kind: ReactionKind::Predefined(2),
        }];
        a.messages.insert(
            "Cg".into(),
            vec![
                msg("500", "Ume", ct::TEXT),
                msg("501", "Uc", ct::TEXT),
                // A call record says nothing about reading.
                msg("502", "Ud", ct::CALL),
                later,
            ],
        );
        let members = ["Ume", "Ua", "Ub", "Uc", "Ud", "Ue"];
        a.members
            .insert("Cg".into(), members.iter().map(|m| (*m).to_owned()).collect());
        for (mid, name) in [
            ("Ua", "Alice"),
            ("Ub", "Bob"),
            ("Uc", "Carol"),
            ("Ud", "Dave"),
            ("Ue", "Eve"),
        ] {
            a.names.insert(mid.into(), name.into());
        }
        a.open_chat("Cg".into());
        let seen = |v: &[(&str, SeenBy)]| -> Vec<(String, SeenBy)> {
            v.iter().map(|(m, how)| ((*m).to_owned(), *how)).collect()
        };
        assert_eq!(
            a.readers("Cg", "500"),
            seen(&[
                ("Ua", SeenBy::Receipt),
                ("Ub", SeenBy::Receipt),
                ("Uc", SeenBy::WroteLater),
                ("Ue", SeenBy::Reacted),
            ])
        );
        assert_eq!(a.readers("Cg", "503"), seen(&[("Ue", SeenBy::Reacted)]));

        let (title, lines) = a.read_by_lines("500");
        assert_eq!(title, " Read by 4 of 5 ");
        assert_eq!(
            lines[..4],
            [
                format!("✓ Alice  {}", hhmm(1_000)),
                format!("✓ Bob    {}", hhmm(2_000)),
                "✓ Carol  wrote later".to_owned(),
                "✓ Eve    reacted".to_owned(),
            ],
            "receipts in reading order, then the rest by name"
        );
        assert_eq!(lines[5..7], ["Not yet (1):".to_owned(), "  Dave".to_owned()]);

        // The box follows new reads while it is open.
        a.run_action(Action::ReadBy("500".into()));
        assert!(screen(&mut a).contains("Read by 4 of 5"));
        a.on_event(AppEvent::Incoming(Box::new(op(serde_json::json!({
            "revision": 2, "type": 55, "param1": "Cg", "param2": "Ud", "param3": "503",
            "createdTime": "3000"})))));
        let rendered = screen(&mut a);
        assert!(rendered.contains("Read by 5 of 5"), "{rendered}");
        assert!(!rendered.contains("Not yet"), "{rendered}");
    }
}
