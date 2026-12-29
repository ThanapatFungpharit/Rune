//! The outbox: messages on their way to LINE, and the messages and files that
//! did not get there. A chat's messages go out one at a time, in the order
//! they were written. Each is in the store (`cache.outbox.<id>`) until LINE
//! confirms it, so neither a failure nor quitting loses what was typed.
//! Nothing is sent again by itself: LINE may have a message whose answer
//! never arrived, and a second copy would be seen by others.

use serde::{Deserialize, Serialize};

use crate::*;

const OUTBOX_KEY: &str = "cache.outbox.";

/// Why something was not sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotSent {
    pub why: String,
    /// LINE (or rune itself) refused it. Otherwise no answer came: it may
    /// have arrived all the same.
    pub refused: bool,
}

impl NotSent {
    pub fn from_error(e: &rune::Error) -> Self {
        let refused = match e {
            rune::Error::Api(a) => a.status < 500,
            rune::Error::LoginRequired
            | rune::Error::Reauth(_)
            | rune::Error::Ltsm(_)
            | rune::Error::E2ee(_) => true,
            _ => false,
        };
        NotSent {
            why: e.to_string(),
            refused,
        }
    }

    pub fn unconfirmed(why: impl Into<String>) -> Self {
        NotSent {
            why: why.into(),
            refused: false,
        }
    }

    fn state(&self) -> &'static str {
        if self.refused { "not sent" } else { "not confirmed" }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum State {
    /// Waits for the chat's earlier messages.
    Queued,
    Sending,
    Failed(NotSent),
}

pub struct Outgoing {
    pub id: u64,
    pub chat: String,
    msg: OutgoingMessage,
    /// What it is, for a message that is not text.
    label: String,
    state: State,
}

/// An [`Outgoing`] in the store.
#[derive(Serialize, Deserialize)]
struct Stored {
    to: String,
    content_type: i64,
    text: Option<String>,
    content_metadata: std::collections::BTreeMap<String, String>,
    extra: serde_json::Map<String, serde_json::Value>,
    label: String,
    failed: Option<NotSent>,
}

impl Outgoing {
    pub fn failure(&self) -> Option<&NotSent> {
        match &self.state {
            State::Failed(f) => Some(f),
            _ => None,
        }
    }

    /// Its line under the conversation, at most `width` columns.
    pub fn line(&self, width: usize) -> String {
        match &self.state {
            State::Failed(f) => ellipsize(&format!("⚠ {}: {}", f.state(), one_line(&self.label)), width),
            _ => {
                let state = " · sending…";
                let room = width.saturating_sub(state.width());
                format!("{}{state}", ellipsize(&one_line(&self.label), room))
            }
        }
    }

    /// The text it can be edited as: only plain text messages have one.
    fn editable(&self) -> Option<&str> {
        (self.msg.content_type == ct::TEXT && !self.msg.extra.contains_key("location"))
            .then_some(self.msg.text.as_deref())
            .flatten()
            .filter(|t| !t.is_empty())
    }

    fn to_json(&self) -> String {
        let m = self.msg.clone();
        serde_json::to_string(&Stored {
            to: m.to,
            content_type: m.content_type,
            text: m.text,
            content_metadata: m.content_metadata,
            extra: m.extra,
            label: self.label.clone(),
            failed: self.failure().cloned(),
        })
        .expect("plain data")
    }

    /// One an earlier run left behind. It was not seen to fail or arrive when
    /// that run ended before LINE answered.
    fn from_json(id: u64, json: &str) -> Option<Self> {
        let s: Stored = serde_json::from_str(json).ok()?;
        Some(Outgoing {
            id,
            chat: s.to.clone(),
            msg: OutgoingMessage {
                to: s.to,
                content_type: s.content_type,
                text: s.text,
                content_metadata: s.content_metadata,
                extra: s.extra,
            },
            label: s.label,
            state: State::Failed(
                s.failed
                    .unwrap_or_else(|| NotSent::unconfirmed("rune closed before LINE answered")),
            ),
        })
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn store_key(id: u64) -> String {
    format!("{OUTBOX_KEY}{id}")
}

impl App {
    /// What earlier runs did not get sent (at start-up).
    pub fn load_outbox(&mut self) {
        let mut left: Vec<Outgoing> = self
            .store
            .values_with_prefix(OUTBOX_KEY)
            .unwrap_or_default()
            .iter()
            .filter_map(|(k, v)| Outgoing::from_json(k[OUTBOX_KEY.len()..].parse().ok()?, v))
            .collect();
        left.sort_by_key(|o| o.id);
        self.last_send = left.last().map_or(0, |o| o.id);
        self.outbox = left;
    }

    /// An id for a message or upload: rising, also from one run to the next.
    pub fn next_send_id(&mut self) -> u64 {
        self.last_send = (self.last_send + 1).max(now_ms() as u64);
        self.last_send
    }

    /// Send any message, showing it once LINE accepted it.
    pub fn send_outgoing(&mut self, chat: String, msg: OutgoingMessage, label: String) {
        // What we send shows at the bottom: go there, as if scrolled back down.
        if self.open.as_deref() == Some(chat.as_str()) {
            self.scroll = 0;
        }
        let out = Outgoing {
            id: self.next_send_id(),
            chat: chat.clone(),
            msg,
            label,
            state: State::Queued,
        };
        // First: a failure to keep the message has the last word.
        self.status = "sending…".into();
        self.saved(self.store.set(&store_key(out.id), &out.to_json()));
        self.outbox.push(out);
        self.send_next(&chat);
    }

    /// Start the chat's next waiting message, unless one is on its way.
    fn send_next(&mut self, chat: &str) {
        let mut waiting = self.outbox.iter_mut().filter(|o| o.chat == chat);
        if waiting.any(|o| o.state == State::Sending) {
            return;
        }
        let next = |o: &&mut Outgoing| o.chat == chat && o.state == State::Queued;
        let Some(o) = self.outbox.iter_mut().find(next) else {
            return;
        };
        o.state = State::Sending;
        let (id, out, label) = (o.id, o.msg.clone(), o.label.clone());
        let (client, tx, me) = (self.client.clone(), self.tx.clone(), self.me.clone());
        let lost = AppEvent::SendDone(id, Some(NotSent::unconfirmed(guard::LOST)));
        guard::spawn(tx.clone(), lost, async move {
            let failed = match client.send_message(&out).await {
                Ok(m) => {
                    let (ui, m) = sending::sent_message(&client, m, &out, label, me).await;
                    let _ = tx.send(AppEvent::Sent(out.to, Box::new(ui), Some(Box::new(m))));
                    None
                }
                Err(e) => Some(NotSent::from_error(&e)),
            };
            let _ = tx.send(AppEvent::SendDone(id, failed));
        });
    }

    /// LINE answered (or never will).
    pub fn on_send_done(&mut self, id: u64, failed: Option<NotSent>) {
        let Some(i) = self.outbox.iter().position(|o| o.id == id) else {
            return;
        };
        let chat = self.outbox[i].chat.clone();
        match failed {
            None => self.forget_outgoing(id),
            Some(f) => {
                self.status = not_sent_status(&f);
                self.outbox[i].state = State::Failed(f);
                let json = self.outbox[i].to_json();
                self.saved(self.store.set(&store_key(id), &json));
            }
        }
        self.send_next(&chat);
    }

    fn forget_outgoing(&mut self, id: u64) {
        self.outbox.retain(|o| o.id != id);
        self.saved(self.store.remove(&store_key(id)));
    }

    /// A chat is gone: so is what was meant for it.
    pub fn forget_unsent_of(&mut self, chat: &str) {
        let gone = self.outbox.iter().filter(|o| o.chat == chat).map(|o| o.id);
        for id in gone.collect::<Vec<_>>() {
            self.forget_outgoing(id);
        }
        self.uploads.retain(|u| u.chat != chat || u.failed.is_none());
    }

    /// What was not sent, the open chat's first: id, chat, what it is, why.
    fn unsent(&self) -> Vec<(u64, &str, &str, &NotSent)> {
        let messages = self
            .outbox
            .iter()
            .filter_map(|o| Some((o.id, o.chat.as_str(), o.label.as_str(), o.failure()?)));
        let files = self
            .uploads
            .iter()
            .filter_map(|u| Some((u.id, u.chat.as_str(), u.label.as_str(), u.failed.as_ref()?)));
        let mut all: Vec<_> = messages.chain(files).collect();
        all.sort_by_key(|&(id, chat, ..)| (self.open.as_deref() != Some(chat), id));
        all
    }

    /// The main menu's entry for what was not sent, if anything.
    pub fn unsent_item(&self) -> Option<(String, Action)> {
        match self.unsent().len() {
            0 => None,
            n => Some((format!("⚠ Not sent ({n})…"), Action::Unsent)),
        }
    }

    /// The newest message to `chat` that was not sent, for the chat list.
    pub fn unsent_preview(&self, chat: &str) -> Option<String> {
        let last = self
            .outbox
            .iter()
            .rfind(|o| o.chat == chat && o.failure().is_some())?;
        Some(format!(
            "⚠ {}: {}",
            last.failure()?.state(),
            one_line(&last.label)
        ))
    }

    /// Everything that was not sent; one alone opens at once.
    pub fn unsent_menu(&mut self) {
        let items: Vec<(String, Action)> = self
            .unsent()
            .into_iter()
            .map(|(id, chat, label, _)| {
                let what = ellipsize(&one_line(label), 36);
                (
                    format!("{}: {what}", ellipsize(&self.name(chat), 18)),
                    Action::UnsentItem(id),
                )
            })
            .collect();
        match items.as_slice() {
            [] => self.status = "everything was sent".into(),
            [(_, Action::UnsentItem(id))] => self.unsent_item_menu(*id),
            _ => self.open_menu(" ⚠ Not sent ", items),
        }
    }

    pub fn unsent_item_menu(&mut self, id: u64) {
        let unsent = self.unsent();
        let Some(&(_, chat, label, failure)) = unsent.iter().find(|u| u.0 == id) else {
            return;
        };
        let title = format!(
            " To {}: {} ",
            ellipsize(&self.name(chat), 18),
            ellipsize(&one_line(label), 28)
        );
        let again = if failure.refused {
            "🔁 Send again"
        } else {
            "🔁 Send again (LINE may have it: check the chat)"
        };
        let status = format!("{}: {}", failure.state(), failure.why);
        let mut items = vec![(again.to_owned(), Action::SendAgain(id))];
        if self.outbox.iter().any(|o| o.id == id && o.editable().is_some()) {
            items.push(("✏ Edit".to_owned(), Action::EditUnsent(id)));
        }
        items.push(("🗑 Discard…".to_owned(), Action::ConfirmDiscard(id)));
        self.status = status;
        self.open_menu(title, items);
    }

    /// Send it once more, after what already waits.
    pub fn send_again(&mut self, id: u64) {
        if let Some(i) = self
            .outbox
            .iter()
            .position(|o| o.id == id && o.failure().is_some())
        {
            let mut o = self.outbox.remove(i);
            o.state = State::Queued;
            let chat = o.chat.clone();
            self.status = "sending…".into();
            // Should this run end now, how the last try went says nothing.
            self.saved(self.store.set(&store_key(id), &o.to_json()));
            self.outbox.push(o);
            self.send_next(&chat);
        } else if self.uploads.iter().any(|u| u.id == id && u.failed.is_some()) {
            self.start_upload(id);
        }
    }

    /// Back into its chat's message line, unless something is written there.
    pub fn edit_unsent(&mut self, id: u64) {
        let Some(o) = self.outbox.iter().find(|o| o.id == id && o.failure().is_some()) else {
            return;
        };
        let Some(text) = o.editable() else { return };
        // The message line takes a leading `/` for a command.
        let text = if text.starts_with('/') {
            format!("/{text}")
        } else {
            text.to_owned()
        };
        let quoted = o.msg.extra.get("relatedMessageId").and_then(|v| v.as_str());
        let (chat, quoted) = (o.chat.clone(), quoted.map(str::to_owned));
        self.close_profile();
        if self.viewer.is_some() {
            self.close_viewer();
        }
        self.enter_chat(chat.clone());
        if self.open.as_deref() != Some(chat.as_str()) {
            return;
        }
        self.focus = Focus::Input;
        if !self.input.as_str().trim().is_empty() {
            self.status = "finish or clear the text in the message line first".into();
            return;
        }
        self.input.set(text);
        self.replying = quoted;
        self.save_open_draft();
        self.forget_outgoing(id);
        self.status = String::new();
    }

    pub fn discard_unsent(&mut self, id: u64) {
        if self.outbox.iter().any(|o| o.id == id && o.failure().is_some()) {
            self.forget_outgoing(id);
        }
        self.uploads.retain(|u| u.id != id || u.failed.is_none());
        self.status = "discarded".into();
    }
}

/// What the status line says about a failure: where to act on it first, as
/// the reason may be long.
pub fn not_sent_status(f: &NotSent) -> String {
    format!("{} — {} — {}", f.state(), keymap::via_menu("Not sent"), f.why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    fn refused() -> Option<NotSent> {
        Some(NotSent {
            why: "talk 20".into(),
            refused: true,
        })
    }

    fn states(a: &App) -> Vec<(&str, &State)> {
        a.outbox.iter().map(|o| (o.label.as_str(), &o.state)).collect()
    }

    /// `Ua` open with `text` just refused; returns its id.
    fn failed(a: &mut App, text: &str) -> u64 {
        a.enter_chat("Ua".into());
        submit(a, text);
        let id = a.outbox.last().unwrap().id;
        a.on_event(AppEvent::SendDone(id, refused()));
        id
    }

    #[tokio::test]
    async fn a_chats_messages_go_out_one_at_a_time_in_order() {
        let mut a = app();
        a.enter_chat("Ua".into());
        for text in ["one", "two", "three"] {
            submit(&mut a, text);
        }
        a.send_outgoing("Ub".into(), OutgoingMessage::text("Ub", "other"), "other".into());
        assert_eq!(
            states(&a),
            [
                ("one", &State::Sending),
                ("two", &State::Queued),
                ("three", &State::Queued),
                ("other", &State::Sending),
            ]
        );
        assert!(screen(&mut a).contains("two · sending…"));
        // A failure holds up nothing behind it, and success leaves no trace.
        let (one, two) = (a.outbox[0].id, a.outbox[1].id);
        a.on_event(AppEvent::SendDone(one, refused()));
        assert_eq!(a.outbox[1].state, State::Sending);
        a.on_event(AppEvent::SendDone(two, None));
        assert_eq!(a.outbox[1].state, State::Sending, "three");
        assert_eq!(a.store.get(&store_key(two)).unwrap(), None);
    }

    #[tokio::test]
    async fn a_failed_message_is_kept_shown_and_sent_again() {
        let mut a = app();
        failed(&mut a, "do not lose me");
        assert!(
            a.status.contains("Not sent") && status_is_error(&a.status),
            "{}",
            a.status
        );
        assert!(screen(&mut a).contains("⚠ not sent: do not lose me"));
        ctrl_x(&mut a);
        choose(&mut a, "Not sent (1)");
        assert_eq!(a.status, "not sent: talk 20");
        choose(&mut a, "Send again");
        assert_eq!(states(&a), [("do not lose me", &State::Sending)]);
        ctrl_x(&mut a);
        assert!(!screen(&mut a).contains("Not sent"));
    }

    #[tokio::test]
    async fn unsent_messages_survive_a_restart_and_are_not_sent_by_themselves() {
        let mut a = app();
        failed(&mut a, "refused");
        submit(&mut a, "in flight");
        let restart = |a: &App| {
            let (tx, _rx) = mpsc::unbounded_channel();
            App::new(test_client(Config::default()), "Ume".into(), tx, a.store.clone())
        };
        let mut b = restart(&a);
        assert_eq!(b.outbox.len(), 2);
        assert!(b.outbox[0].failure().unwrap().refused);
        // LINE may have this one: the menu says so.
        assert!(!b.outbox[1].failure().unwrap().refused);
        assert_eq!(b.outbox[1].msg, a.outbox[1].msg);
        let id = b.outbox[1].id;
        b.unsent_item_menu(id);
        assert!(screen(&mut b).contains("LINE may have it"));
        assert!(b.next_send_id() > id);
        b.discard_unsent(id);
        assert_eq!(restart(&b).outbox.len(), 1);
    }

    #[tokio::test]
    async fn editing_puts_the_text_back_without_replacing_another() {
        let mut a = app();
        a.enter_chat("Ua".into());
        a.replying = Some("01".into());
        let id = failed(&mut a, "//shrug");
        a.open_chat("Ub".into());
        a.edit_unsent(id);
        assert_eq!(a.open.as_deref(), Some("Ua"));
        assert_eq!((a.input.as_str(), a.replying.as_deref()), ("//shrug", Some("01")));
        assert!(a.outbox.is_empty());
        assert_eq!(a.store.get("cache.draft.Ua").unwrap().as_deref(), Some("//shrug"));
        // Something else is being written: the message stays where it is.
        a.input.take();
        a.replying = None;
        let id = failed(&mut a, "first");
        type_text(&mut a, "second");
        a.edit_unsent(id);
        assert_eq!((a.input.as_str(), a.outbox.len()), ("second", 1));
    }

    #[tokio::test]
    async fn discarding_asks_first() {
        let mut a = app();
        let id = failed(&mut a, "never mind");
        a.unsent_item_menu(id);
        choose(&mut a, "Discard");
        assert_eq!(a.outbox.len(), 1);
        key_with_modifiers(&mut a, KeyCode::Char('y'), KeyModifiers::NONE);
        assert!(a.outbox.is_empty());
        assert_eq!(a.store.get(&store_key(id)).unwrap(), None);
    }

    #[tokio::test]
    async fn a_send_that_fails_reports_back() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        // No access token: refused before anything reaches the network.
        let client = test_client(Config::default());
        let mut a = App::new(client, "Ume".into(), tx, Store::open_in_memory().unwrap());
        a.send_outgoing("Ua".into(), OutgoingMessage::text("Ua", "hi"), "hi".into());
        while a.outbox[0].failure().is_none() {
            let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await;
            a.on_event(ev.expect("an answer").unwrap());
        }
        assert!(a.outbox[0].failure().unwrap().refused, "{}", a.status);
        assert!(a.store.get(&store_key(a.outbox[0].id)).unwrap().is_some());
    }

    #[test]
    fn only_an_answer_from_line_is_a_refusal() {
        assert!(NotSent::from_error(&rune::Error::LoginRequired).refused);
        assert!(!NotSent::from_error(&rune::Error::Timeout("offline".into())).refused);
    }
}
