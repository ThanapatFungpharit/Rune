//! Keeping up with LINE: start-up merges the server's message boxes
//! (`getMessageBoxes`, `on_server_chats`) into what the store had, and the
//! operation stream (`spawn_stream`, replayed from the stored revision) is
//! folded into the store and the screen one operation at a time
//! (`on_operation`, `push_message`).

use crate::*;

/// A message id in a message box: a string, a number, or (inactive chats)
/// `{"messageId": …, "deliveredTime": …}`.
fn box_message_id(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) if !s.is_empty() && s != "0" => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Object(o) => o.get("messageId").and_then(box_message_id),
        _ => None,
    }
}

/// An int64 that may arrive as a JSON string.
fn json_i64(v: &serde_json::Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

/// Chat list entries from a `getMessageBoxes` page.
pub async fn parse_boxes(client: &Client, boxes: &serde_json::Value) -> Vec<ChatEntry> {
    let mut chats = Vec::new();
    for b in boxes["messageBoxes"].as_array().into_iter().flatten() {
        let Some(mid) = b["id"].as_str() else { continue };
        let last: Option<Message> = b["lastMessages"]
            .get(0)
            .and_then(|m| serde_json::from_value(m.clone()).ok());
        let delivered = &b["lastDeliveredMessageId"];
        let (preview, last_time, last_id) = match &last {
            Some(m) => {
                let m = client.decrypt_message(m).await.unwrap_or_else(|_| m.clone());
                (preview_of(&m), m.created_time.unwrap_or(0), Some(m.id.clone()))
            }
            // Inactive chats carry no message, only when the last one arrived.
            None => (
                String::new(),
                json_i64(&delivered["deliveredTime"]).unwrap_or(0),
                None,
            ),
        };
        let unread = json_i64(&b["unreadCount"])
            .unwrap_or(0)
            .clamp(0, i64::from(u32::MAX)) as u32;
        chats.push(ChatEntry {
            mid: mid.to_owned(),
            preview,
            last_time,
            unread,
            invited: false,
            muted: false,
            last_id: last_id.or_else(|| box_message_id(delivered)),
            last_seen: box_message_id(&b["lastSeenMessageId"]),
        });
    }
    chats
}

/// Fetch the chat list (`getMessageBoxes`): unread counts and newest
/// messages, then invitations and names.
pub fn spawn_chat_list(client: Client, tx: mpsc::UnboundedSender<AppEvent>) {
    let (report, lost) = (
        tx.clone(),
        AppEvent::Failed(Job::ChatList, format!("chat list failed: {}", guard::LOST)),
    );
    guard::spawn(report, lost, async move {
        let boxes = match client.message_boxes(100).await {
            Ok(v) => v,
            Err(e) => {
                if e.needs_login() {
                    let _ = tx.send(AppEvent::LoginExpired(e.to_string()));
                }
                return drop(tx.send(AppEvent::Failed(Job::ChatList, format!("chat list failed: {e}"))));
            }
        };
        let chats = parse_boxes(&client, &boxes).await;
        let mids: Vec<String> = chats.iter().map(|c| c.mid.clone()).collect();
        let _ = tx.send(AppEvent::Chats(chats));
        fetch_invitations(&client, &tx).await;
        resolve_names(&client, &tx, mids).await;
    });
}

/// The operation stream, resuming at `from` (the stored position) so events
/// that happened while rune was closed are replayed first.
pub fn spawn_stream(client: Client, tx: mpsc::UnboundedSender<AppEvent>, from: Option<i64>) {
    let (report, lost) = (
        tx.clone(),
        AppEvent::Failed(Job::Stream, format!("event stream stopped: {}", guard::LOST)),
    );
    guard::spawn(report, lost, async move {
        // First run: start from now, and remember that, so the next start
        // replays whatever happens after this point even if nothing happens now.
        let from = match from {
            Some(r) => Some(r),
            None => match client.last_op_revision().await {
                Ok(r) => {
                    let _ = tx.send(AppEvent::Control(
                        "start".into(),
                        serde_json::json!({ "nextRevision": r }),
                    ));
                    Some(r)
                }
                Err(_) => None,
            },
        };
        let mut ops = client.operations(from);
        loop {
            let ev = match ops.next_event().await {
                Ok(rune::Event::Operation(op)) => AppEvent::Incoming(op),
                Ok(rune::Event::Control { name, data }) => {
                    if !matches!(name.as_str(), "fullSync" | "partialFullSync" | "unparsed") {
                        continue;
                    }
                    AppEvent::Control(name, data)
                }
                Err(e) => {
                    if e.needs_login() {
                        let _ = tx.send(AppEvent::LoginExpired(e.to_string()));
                    }
                    // Too old a client: trying again cannot help.
                    let permanent = e.api().is_some_and(|a| a.is_must_upgrade());
                    let msg = format!("event stream stopped: {e}");
                    let _ = tx.send(if permanent {
                        AppEvent::Status(msg)
                    } else {
                        AppEvent::Failed(Job::Stream, msg)
                    });
                    return;
                }
            };
            if tx.send(ev).is_err() {
                return;
            }
        }
    });
}

impl App {
    /// The calling user of a ringing-call operation.
    pub fn caller_of(op: &Operation) -> Option<String> {
        [&op.param1, &op.param2]
            .into_iter()
            .flatten()
            .find(|p| p.len() > 1 && p.starts_with(['u', 'U']))
            .cloned()
    }

    /// Apply one stream operation to the store and the screen.
    pub fn on_operation(&mut self, op: Operation) {
        // Asked before the op is stored: a message delivered again (a replay,
        // a full sync, or fetched with history first) is not news to notify
        // about or to hand to plugins.
        let fresh = match op.event() {
            OpEvent::Message(m) => m.id.is_empty() || !self.store.has_message(&m.id).unwrap_or(false),
            _ => false,
        };
        self.saved(self.store.apply(&op, &self.me, preview_of));
        match op.event() {
            OpEvent::Message(m) => {
                let chat = m.chat_mid(&self.me).to_owned();
                if self.typing.get(&chat).is_some_and(|(who, _)| *who == m.from) {
                    self.typing.remove(&chat);
                }
                // A re-delivered copy (replay, full sync, fetch) may decrypt now
                // where it could not before: show what just opened, else the
                // store's best copy, never a sealed/error one over a decrypted
                // message.
                let err = op.e2ee_error.as_ref().map(|e| e.detail.as_str());
                let ui = if !fresh && !m.is_e2ee() && err.is_none() {
                    to_ui(m, None)
                } else if fresh {
                    to_ui(m, err)
                } else {
                    self.store
                        .message(&m.id)
                        .ok()
                        .flatten()
                        .and_then(|sm| stored_to_ui(&sm))
                        .or_else(|| to_ui(m, err))
                };
                if let Some(ui) = ui {
                    let mine = m.from == self.me;
                    let new = self
                        .messages
                        .get(&chat)
                        .is_none_or(|list| !list.iter().any(|x| x.id == m.id));
                    self.push_message(&chat, ui, !mine);
                    if new && fresh {
                        self.plugins_hear(&chat, m);
                    }
                    // A count-placed divider counts from the newest message:
                    // keep it on the same message as others arrive.
                    if new
                        && !mine
                        && let Some((divider_chat, Unread::Last(n))) = self.unread_divider.as_mut()
                        && *divider_chat == chat
                    {
                        *n += 1;
                    }
                    if mine {
                        // With receipts off, only when it hides nothing unread.
                        let on = self.read_receipts();
                        if let Some(c) = self.chats.iter_mut().find(|c| c.mid == chat)
                            && (on || c.unread == 0)
                        {
                            c.unread = 0;
                            c.last_seen = Some(m.id.clone());
                        }
                        self.sort_chats(self.selected_mid());
                    } else {
                        if fresh {
                            self.maybe_notify(&chat, m, op.e2ee_error.as_ref().map(|e| e.detail.as_str()));
                        }
                        if self.focused && self.open.as_deref() == Some(chat.as_str()) {
                            if self.read_receipts()
                                && let Some(c) = self.chats.iter_mut().find(|c| c.mid == chat)
                            {
                                c.last_seen = Some(m.id.clone());
                            }
                            self.note_read(&chat, Some(&m.id));
                        }
                    }
                    self.persist_chat(&chat);
                }
                match &op.e2ee_error {
                    // A key that cannot arrive in this run would only be
                    // retried forever; the next start/login tries once more.
                    Some(f) if retryable_kind(Some(&f.kind)) => self.retry_decryption(&chat),
                    Some(_) => {}
                    // This message opened: a key may have arrived for older ones.
                    None => self.key_maybe_available(&chat),
                }
            }
            OpEvent::Read {
                chat,
                reader,
                message_id,
            } => {
                // A chat not loaded yet reads its marks (this one included:
                // the store has applied the op) from the store when opened;
                // starting its map here would hide the stored ones.
                if reader != self.me
                    && let Some(marks) = self.read_marks.get_mut(chat)
                {
                    let newer = marks
                        .get(reader)
                        .is_none_or(|cur| message_id_cmp(message_id, cur).is_gt());
                    if newer {
                        marks.insert(reader.to_owned(), message_id.to_owned());
                    }
                }
            }
            OpEvent::ChatChecked { chat, message_id } => {
                // Read this far (by our request or on another device): the
                // receipts it covers are done.
                if self.receipts.acked(chat, message_id) {
                    self.persist_receipt(chat);
                }
                // The unread divider stays where it was put until another
                // chat is opened, however far the chat is read meanwhile.
                if let Some(c) = self.chats.iter_mut().find(|c| c.mid == chat) {
                    if c.last_id
                        .as_deref()
                        .is_none_or(|l| message_id_cmp(message_id, l).is_ge())
                    {
                        c.unread = 0;
                    }
                    c.last_seen = Some(message_id.to_owned());
                }
                self.persist_chat(chat);
                self.sort_chats(self.selected_mid());
            }
            OpEvent::Unsent { chat, message_id, .. } => {
                let (approved, held) = self.receipts.row(chat);
                if [approved, held].contains(&Some(message_id)) {
                    let fallback = self.read_before(chat, message_id);
                    if self.receipts.unsent(chat, message_id, fallback.as_deref()) {
                        self.persist_receipt(chat);
                    }
                }
                let mut was_last = false;
                if let Some(m) = self.find_msg_mut(message_id) {
                    m.unsent = true;
                    m.text = UNSENT_TEXT.into();
                    m.raw = None;
                }
                // The sender took it back: stop showing (and holding) its media.
                self.thumbs.remove(message_id);
                self.full.remove(message_id);
                self.full_lru.retain(|id| id != message_id);
                self.pending.remove(message_id);
                self.qr.remove(message_id);
                if self.viewer.as_deref() == Some(message_id) {
                    self.close_viewer();
                    self.status = "the message was unsent".into();
                }
                if let Some(c) = self.chats.iter_mut().find(|c| c.mid == chat)
                    && c.last_id.as_deref() == Some(message_id)
                {
                    c.preview = UNSENT_TEXT.into();
                    was_last = true;
                }
                if was_last {
                    self.persist_chat(chat);
                }
            }
            OpEvent::Reaction {
                message_id,
                from,
                reaction,
                ..
            } => {
                if let Some(m) = self.find_msg_mut(message_id) {
                    rune::models::apply_reaction(&mut m.reactions, from, reaction, now_ms());
                }
            }
            OpEvent::Typing { chat, from } => {
                if from != self.me {
                    let until = std::time::Instant::now() + Duration::from_secs(6);
                    self.typing.insert(chat.to_owned(), (from.to_owned(), until));
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(6100)).await;
                        let _ = tx.send(AppEvent::Tick);
                    });
                }
            }
            OpEvent::ChatUpdated { chat, .. } => {
                let (client, tx, mids) = (self.client.clone(), self.tx.clone(), vec![chat.to_owned()]);
                tokio::spawn(async move { resolve_names(&client, &tx, mids).await });
            }
            OpEvent::MemberJoined { chat, member } => {
                let m = self.members.entry(chat.to_owned()).or_default();
                if !m.iter().any(|x| x == member) {
                    m.push(member.to_owned());
                }
                if let Some(inv) = self.invitees.get_mut(chat) {
                    inv.retain(|x| x != member);
                }
            }
            OpEvent::MemberLeft { chat, member } => {
                if member == self.me {
                    self.remove_chat(chat);
                } else if let Some(m) = self.members.get_mut(chat) {
                    m.retain(|x| x != member);
                }
            }
            OpEvent::LeftChat { chat } => self.remove_chat(chat),
            OpEvent::Invited { chat } => {
                spawn_invite_check(
                    self.client.clone(),
                    self.tx.clone(),
                    chat.to_owned(),
                    self.me.clone(),
                );
            }
            OpEvent::InvitationAnswered { chat, accepted } => {
                if accepted {
                    if let Some(c) = self.chats.iter_mut().find(|c| c.mid == chat) {
                        c.invited = false;
                    }
                    self.persist_chat(chat);
                } else {
                    self.remove_chat(chat);
                }
            }
            OpEvent::ProfileUpdated { mid } => {
                if self.names.contains_key(mid) {
                    let (client, tx, mids) = (self.client.clone(), self.tx.clone(), vec![mid.to_owned()]);
                    self.avatars.remove(mid);
                    tokio::spawn(async move { resolve_names(&client, &tx, mids).await });
                }
            }
            OpEvent::Other => {
                if let Some(s) = self.call_notice(&op) {
                    self.notify_ringing(&op);
                    self.status = s;
                }
            }
        }
    }

    /// Insert a message into a chat (deduplicated by id) and bump the chat.
    /// A chat whose messages are not loaded only has its entry bumped: the
    /// message is in the store already and shows, after the stored history,
    /// once the chat is opened.
    pub fn push_message(&mut self, chat: &str, msg: UiMsg, unread: bool) {
        let preview = msg.text.clone();
        let time = msg.time;
        let id = (!msg.id.is_empty()).then(|| msg.id.clone());
        // A copy delivered again replaces the one shown in place (a later
        // decryption, fresher reactions), never adding a second row or a
        // second unread count. Pictures fetched for the old copy are dropped
        // when its media changed (a sealed image that opened).
        let mut fresh = true;
        let mut update_chat = true;
        let mut drop_media = None;
        match self.messages.get_mut(chat) {
            Some(list) => match list.iter().position(|m| !msg.id.is_empty() && m.id == msg.id) {
                Some(pos) => {
                    // Nothing new (a replay of a stored message): no repaint,
                    // no chat-list sort.
                    if list[pos] == msg {
                        return;
                    }
                    if list[pos].raw != msg.raw {
                        drop_media = id.clone();
                    }
                    list[pos] = msg;
                    fresh = false;
                }
                None => list.push(msg),
            },
            None => {
                // No list to deduplicate against: a message no newer than the
                // chat's newest is not news (e.g. replayed). If it is that
                // newest message, it may still replace a stale preview.
                let known = self
                    .chats
                    .iter()
                    .find(|c| c.mid == chat)
                    .and_then(|c| c.last_id.clone());
                if let (Some(id), Some(newest)) = (id.as_deref(), known.as_deref())
                    && message_id_cmp(id, newest).is_le()
                {
                    fresh = false;
                    update_chat = id == newest;
                }
                // The open chat is fetching its history (nothing was stored):
                // show the message now, the history merges in when it lands.
                if update_chat && self.open.as_deref() == Some(chat) {
                    self.messages.insert(chat.to_owned(), vec![msg]);
                }
            }
        }
        if let Some(id) = drop_media {
            self.thumbs.remove(&id);
            self.full.remove(&id);
            self.full_lru.retain(|x| x != &id);
            self.pending.remove(&id);
            self.qr.remove(&id);
        }
        if !update_chat {
            return;
        }
        let selected = self.selected_mid();
        // The open chat counts too while receipts are off: nothing there is marked read.
        let counted = fresh && unread && (self.open.as_deref() != Some(chat) || !self.read_receipts());
        match self.chats.iter_mut().find(|c| c.mid == chat) {
            Some(c) => {
                let newest = id
                    .as_deref()
                    .is_none_or(|id| c.last_id.as_deref().is_none_or(|l| message_id_cmp(id, l).is_ge()));
                if time > c.last_time || (time == c.last_time && newest) {
                    c.preview = preview;
                    c.last_time = time;
                    c.last_id = id.or(c.last_id.take());
                }
                if counted {
                    c.unread = c.unread.saturating_add(1);
                }
            }
            None => {
                self.chats.push(ChatEntry {
                    mid: chat.to_owned(),
                    preview,
                    last_time: time,
                    unread: u32::from(counted),
                    last_id: id,
                    ..Default::default()
                });
                self.want_names([chat.to_owned()]);
            }
        }
        self.sort_chats(selected);
    }

    /// Status line for the (legacy, never observed live) ringing-call
    /// operations; rune cannot take calls, so it points at the phone.
    fn call_notice(&self, op: &Operation) -> Option<String> {
        let caller = Self::caller_of(op).map(|mid| self.name(&mid));
        match op.r#type {
            op_type::NOTIFIED_RECEIVED_CALL => Some(match caller {
                Some(who) => format!("📞 {who} is calling — answer on your phone"),
                None => "📞 incoming call — answer on your phone".into(),
            }),
            op_type::CANCEL_CALL => Some(match caller {
                Some(who) => format!("📞 call from {who} ended"),
                None => "📞 call ended".into(),
            }),
            _ => None,
        }
    }

    /// The server's chat list arrived: merge it with what the store had.
    pub fn on_server_chats(&mut self, server: Vec<ChatEntry>) {
        let selected = self.selected_mid();
        for mut s in server {
            let stale = s
                .last_id
                .as_ref()
                .is_some_and(|id| !self.store.has_message(id).unwrap_or(false));
            if stale {
                self.stale.insert(s.mid.clone());
            } else {
                self.stale.remove(&s.mid);
            }
            if self.read_receipts() && self.open.as_deref() == Some(s.mid.as_str()) {
                s.unread = 0;
            }
            match self.chats.iter_mut().find(|c| c.mid == s.mid) {
                Some(c) => {
                    s.muted = c.muted;
                    // A message that arrived live after the list was fetched wins.
                    if c.last_time > s.last_time {
                        s.preview = c.preview.clone();
                        s.last_time = c.last_time;
                        s.last_id = c.last_id.clone();
                    }
                    *c = s.clone();
                }
                None => self.chats.push(s.clone()),
            }
            self.persist_chat(&s.mid);
        }
        // The merge replaces stored rows with the server's last messages;
        // history already here is the better summary of the same message.
        self.previews_from_store();
        self.sort_chats(selected);
        let visible_len = self.list_rows().len();
        if self.list.selected().is_none() && visible_len > 0 {
            self.list.select(Some(0));
        }
        self.status = format!("{} chats · live", self.chats.len());
        // The open chat shows what arrived without being opened again.
        if let Some(open) = self.open.clone()
            && (self.stale.contains(&open) || self.resync.contains(&open))
            && self.loading.insert(open.clone())
        {
            spawn_history(self.client.clone(), self.tx.clone(), self.store.clone(), open);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[tokio::test]
    async fn starts_from_the_store_and_resumes() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_chat(&ChatRow {
                mid: "Cg".into(),
                name: "Friends".into(),
                preview: "see you".into(),
                last_time: 5,
                unread: 2,
                muted: true,
                ..Default::default()
            })
            .unwrap();
        store
            .put_message("Cg", &sent("100", "Ua", "Cg", "see you"), None)
            .unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut a = App::new(test_client(Config::default()), "Ume".into(), tx, store.clone());
        a.no_read_receipts_flag = true;
        assert_eq!(a.chats.len(), 1, "chat list shown before any request");
        assert_eq!(
            (a.name("Cg"), a.chats[0].unread, a.chats[0].muted),
            ("Friends".into(), 2, true)
        );
        a.open_chat("Cg".into());
        assert_eq!(a.open_messages().len(), 1, "history from the store");
        assert!(a.loading.is_empty(), "no server request for a fresh chat");
        assert_eq!(
            store.chat("Cg").unwrap().unwrap().unread,
            2,
            "read receipts off: still unread"
        );

        // The server's list says there is a newer message we do not have.
        a.on_event(AppEvent::Chats(vec![ChatEntry {
            mid: "Cg".into(),
            last_id: Some("101".into()),
            last_time: 9,
            preview: "new".into(),
            unread: 1,
            ..Default::default()
        }]));
        assert!(a.stale.contains("Cg"));
        assert!(a.loading.contains("Cg"), "the open stale chat is refetched");
        assert!(a.chats[0].muted, "mute survives the merge");
        assert_eq!(a.chats[0].unread, 1, "receipts off: the server's count stands");
    }

    #[tokio::test]
    async fn a_live_message_in_an_unopened_chat_keeps_its_stored_history() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_chat(&ChatRow {
                mid: "Ua".into(),
                last_message_id: Some("102".into()),
                last_time: 3,
                ..Default::default()
            })
            .unwrap();
        let history: Vec<Message> = (100..103)
            .map(|id| sent(&id.to_string(), "Ua", "Ume", "old"))
            .collect();
        store.put_messages("Ua", &history, None).unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut a = App::new(test_client(Config::default()), "Ume".into(), tx, store);
        a.no_read_receipts_flag = true;
        // A message arrives while another chat (or none) is open.
        a.on_operation(op(serde_json::json!({"revision": 5, "type": 26,
            "message": sent("103", "Ua", "Ume", "new")})));
        assert_eq!(a.chats[0].unread, 1);
        assert_eq!(a.chats[0].preview, "new");
        // The replayed copy of the same message is not counted twice.
        a.on_operation(op(serde_json::json!({"revision": 6, "type": 26,
            "message": sent("103", "Ua", "Ume", "new")})));
        assert_eq!(a.chats[0].unread, 1);
        a.open_chat("Ua".into());
        let texts: Vec<&str> = a.open_messages().iter().map(|m| m.text.as_str()).collect();
        assert_eq!(
            texts,
            ["old", "old", "old", "new"],
            "the stored history is shown too"
        );
    }

    #[tokio::test]
    async fn inactive_message_boxes_parse() {
        // Shape of an inactive box (live): no lastMessages, ids as an object, counts as strings.
        let page = serde_json::json!({"hasNext": false, "messageBoxes": [{
            "id": "Cold", "midType": 2, "lastMessages": [], "unreadCount": "3",
            "lastDeliveredMessageId": {"deliveredTime": "1768177972896", "messageId": "596172781734330507"},
            "lastSeenMessageId": "596172781734330500"}]});
        let c = parse_boxes(&test_client(Config::default()), &page).await;
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].last_time, 1_768_177_972_896);
        assert_eq!(c[0].last_id.as_deref(), Some("596172781734330507"));
        assert_eq!(c[0].last_seen.as_deref(), Some("596172781734330500"));
        assert_eq!(c[0].unread, 3, "string counts are read");
        assert_eq!(box_message_id(&serde_json::json!("0")), None);
        assert_eq!(box_message_id(&serde_json::json!(5)).as_deref(), Some("5"));
    }

    #[tokio::test]
    async fn operations_update_reads_reactions_and_unsend() {
        let mut a = app();
        a.open_chat("Cg".into());
        a.messages.insert("Cg".into(), Vec::new());
        a.on_event(AppEvent::Incoming(Box::new(op(serde_json::json!({
            "revision": 7, "type": 25, "message": sent("500", "Ume", "Cg", "hello all")})))));
        assert_eq!(a.open_messages().len(), 1);
        assert_eq!(a.store.stream_revision().unwrap(), Some(7), "position saved");
        for (rev, reader) in [(8, "Ua"), (9, "Ub")] {
            a.on_event(AppEvent::Incoming(Box::new(op(serde_json::json!({
                "revision": rev, "type": 55, "param1": "Cg", "param2": reader, "param3": "500"})))));
        }
        assert_eq!(
            a.readers("Cg", "500"),
            [
                ("Ua".to_owned(), SeenBy::Receipt),
                ("Ub".to_owned(), SeenBy::Receipt)
            ]
        );
        assert!(a.readers("Cg", "501").is_empty());
        a.names.insert("Ua".into(), "Alice".into());
        a.names.insert("Ub".into(), "Bob".into());
        a.on_event(AppEvent::Incoming(Box::new(op(serde_json::json!({
            "revision": 10, "type": 140, "param1": "500", "param3": "Ua",
            "param2": "{\"chatMid\":\"Cg\",\"curr\":{\"predefinedReactionType\":2}}"})))));
        assert_eq!(a.open_messages()[0].reactions.len(), 1);
        let line = a.reaction_line(&a.open_messages()[0].reactions, true).to_string();
        assert!(line.contains("👍"), "{line}");

        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        term.draw(|f| a.draw(f)).unwrap();
        let rendered: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("Read by 2"), "group read count shown");

        a.run_action(Action::Reactions("500".into()));
        let rendered = screen(&mut a);
        assert!(
            rendered.contains("Alice") && rendered.contains("👍"),
            "reaction user and emoji shown"
        );
        a.on_event(AppEvent::Incoming(Box::new(op(serde_json::json!({
            "revision": 11, "type": 140, "param1": "500", "param3": "Ub",
            "param2": "{\"chatMid\":\"Cg\",\"curr\":{\"predefinedReactionType\":2}}"})))));
        let rendered = screen(&mut a);
        assert!(
            rendered.contains("Alice") && rendered.contains("Bob"),
            "open reaction list refreshes live"
        );

        a.modal = None;
        screen(&mut a);
        let (row, id) = a
            .hit
            .reactions
            .iter()
            .find(|(_, id)| id == "500")
            .unwrap()
            .clone();
        assert_eq!(id, "500");
        let x = a.hit.conv.x;
        click(&mut a, x, row);
        assert!(matches!(a.modal, Some(Modal::Reactions { ref msg, .. }) if msg == "500"));

        a.on_event(AppEvent::Incoming(Box::new(op(serde_json::json!({
            "revision": 12, "type": 65, "param1": "Cg", "param2": "500", "param3": "0"})))));
        assert!(a.open_messages()[0].unsent);
        assert!(a.store.message("500").unwrap().unwrap().unsent);
        assert_eq!(a.open_messages()[0].media_kind(), None);
        assert_eq!(a.reaction_lines("500").1, ["No reactions"]);

        // Read on the phone clears unread; leaving on the phone removes the chat.
        a.chats.push(ChatEntry {
            mid: "Uz".into(),
            unread: 3,
            last_id: Some("9".into()),
            ..Default::default()
        });
        a.on_event(AppEvent::Incoming(Box::new(op(serde_json::json!({
            "revision": 13, "type": 40, "param1": "Uz", "param2": "9", "param3": "0"})))));
        assert_eq!(a.chats.iter().find(|c| c.mid == "Uz").unwrap().unread, 0);
        a.on_event(AppEvent::Incoming(Box::new(op(
            serde_json::json!({"revision": 14, "type": 127, "param1": "Cg"}),
        ))));
        assert!(a.open.is_none() && a.chats.iter().all(|c| c.mid != "Cg"));
    }
}
