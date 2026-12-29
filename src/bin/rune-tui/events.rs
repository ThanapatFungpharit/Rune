//! The app's own events (`AppEvent`): results of background work posted
//! back to the UI, failed loads and their retries (`retry.rs`), and checked
//! writes to the store (`App::saved`).

use crate::*;

impl App {
    /// Check a write to the local store: a failure is logged and shown on the
    /// status line (see [`App::report_store_failure`]) instead of vanishing.
    pub fn saved<T>(&self, r: rune::Result<T>) -> Option<T> {
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!("local store write failed: {e}");
                *self.store_failure.borrow_mut() = Some(e.to_string());
                None
            }
        }
    }

    pub fn report_store_failure(&mut self) {
        if let Some(e) = self.store_failure.get_mut().take() {
            self.status = format!("could not save to the local store: {e}");
        }
    }

    /// A load succeeded: its retry schedule (only its own) is dropped.
    pub fn loaded(&mut self, job: &Job) {
        if *job == Job::Stream {
            // LINE answers this login (again).
            self.login_expired = false;
            self.ask_login = false;
        }
        if self.retry.succeeded(job) && *job == Job::Stream {
            self.status = "reconnected".into();
        }
    }

    /// Queue a failed load to be tried again (quietly: its view shows the failure).
    pub fn retry_later(&mut self, job: Job) {
        self.retry.failed(job, Instant::now());
    }

    /// A message is still sealed (or failed to decrypt): try its chat's stored
    /// messages again soon. A pass already running is asked to repeat.
    pub fn retry_decryption(&mut self, chat: &str) {
        if self.decrypting.contains(chat) {
            self.decrypt_again.insert(chat.to_owned());
        } else {
            self.retry.ensure(Job::Decrypt(chat.to_owned()), Instant::now());
        }
    }

    /// Something happened in `chat` that may carry the missing key (a live
    /// message opened there): retry its failed messages now if one is waiting.
    pub fn key_maybe_available(&mut self, chat: &str) {
        let job = Job::Decrypt(chat.to_owned());
        if !self.retry.contains(&job) {
            return;
        }
        if self.decrypting.contains(chat) {
            self.decrypt_again.insert(chat.to_owned());
        } else {
            self.retry.hurry(&job, Instant::now());
        }
    }

    /// A background load failed: say so and queue it.
    fn on_failed(&mut self, job: Job, msg: String) {
        if let Job::History(chat) = &job {
            // Still `stale`/`resync`: the next attempt (or opening it again) fetches it.
            self.loading.remove(chat);
        }
        if let Job::Decrypt(chat) = &job {
            // The pass is over (it could not even read the store); let the
            // queued retry start a new one instead of thinking one runs.
            self.decrypting.remove(chat);
        }
        let wait = self.retry.failed(job, Instant::now());
        self.status = if self.login_expired {
            self.login_expired_status()
        } else {
            format!("{msg} — retrying in {}s", wait.as_secs().max(1))
        };
    }

    fn login_expired_status(&self) -> String {
        format!("LINE ended this login — {}", keymap::via_menu("Log in again"))
    }

    /// LINE refused the login itself: say so and offer a new QR login, once
    /// per expiry (retries keep running, in case LINE takes it back).
    fn on_login_expired(&mut self, why: &str) {
        tracing::warn!("LINE does not accept this login any more: {why}");
        if !self.login_expired {
            self.login_expired = true;
            self.ask_login = true;
        }
        self.status = self.login_expired_status();
    }

    /// Ask the waiting "log in again?" once nothing else is open and nothing
    /// is being typed: the letters would answer it.
    fn ask_login_again(&mut self) {
        let typing = match self.focus {
            Focus::Input => !self.input.as_str().is_empty(),
            _ => self.searching,
        };
        if self.ask_login
            && !typing
            && !self.quit
            && self.modal.is_none()
            && self.profile.is_empty()
            && self.viewer.is_none()
        {
            self.run_action(Action::ConfirmRelogin);
        }
    }

    /// Start the queued loads that are due. Per-item loads (avatars,
    /// thumbnails) only drop their failure: whatever still draws them asks
    /// again, and what is no longer on screen is not fetched.
    pub fn run_retries(&mut self) {
        self.run_retries_at(Instant::now());
    }

    pub fn run_retries_at(&mut self, now: Instant) {
        for job in self.retry.take_due(now) {
            match job {
                Job::ChatList => spawn_chat_list(self.client.clone(), self.tx.clone()),
                Job::Invitations => {
                    let (client, tx) = (self.client.clone(), self.tx.clone());
                    guard::spawn(
                        tx.clone(),
                        AppEvent::Failed(Job::Invitations, format!("invitations failed: {}", guard::LOST)),
                        async move { fetch_invitations(&client, &tx).await },
                    );
                }
                Job::Contacts => {
                    spawn_contacts(self.client.clone(), self.tx.clone(), self.store.clone(), true)
                }
                Job::Stream => {
                    let from = self.store.stream_revision().ok().flatten();
                    spawn_stream(self.client.clone(), self.tx.clone(), from);
                }
                Job::History(chat) => {
                    if self.open.as_deref() == Some(chat.as_str()) && self.loading.insert(chat.clone()) {
                        spawn_history(self.client.clone(), self.tx.clone(), self.store.clone(), chat);
                    } else if !self.loading.contains(&chat) {
                        // Not open any more: opening it fetches it.
                        self.retry.forget(&Job::History(chat));
                    }
                }
                Job::Avatar(mid) => {
                    if matches!(self.avatars.get(&mid), Some(Load::Failed(_))) {
                        self.avatars.remove(&mid);
                    } else {
                        self.retry.forget(&Job::Avatar(mid));
                    }
                }
                Job::Thumb(id) => {
                    if matches!(self.thumbs.get(&id), Some(Load::Failed(_))) {
                        self.thumbs.remove(&id);
                    } else {
                        self.retry.forget(&Job::Thumb(id));
                    }
                }
                Job::Profile(mid) => {
                    if self.profile.last() == Some(&mid)
                        && matches!(self.profiles.get(&mid), Some(Load::Failed(_)))
                    {
                        self.profiles.insert(mid.clone(), Load::Loading);
                        self.fetch_profile(&mid, true);
                    } else {
                        // Opening the page tries a failed load again anyway.
                        self.retry.forget(&Job::Profile(mid));
                    }
                }
                Job::MyProfile => {
                    if matches!(self.my_profile, Some(Load::Failed(_))) {
                        self.my_profile = None;
                    }
                    if matches!(&self.modal, Some(Modal::Settings(s)) if s.tab == settings::Tab::Account) {
                        self.fetch_tab_data(settings::Tab::Account);
                    } else {
                        self.retry.forget(&Job::MyProfile);
                    }
                }
                Job::Receipt(chat) => {
                    if self.receipts.backing_off(&chat) {
                        self.receipts.ready(&chat);
                        self.flush_receipts();
                    } else {
                        self.retry.forget(&Job::Receipt(chat));
                    }
                }
                Job::Decrypt(chat) => {
                    if self.decrypting.insert(chat.clone()) {
                        spawn_decrypt(self.client.clone(), self.tx.clone(), self.store.clone(), chat);
                    } else {
                        // Another pass is running; ask it to look again after.
                        self.decrypt_again.insert(chat);
                    }
                }
                Job::ServerSettings => {
                    if matches!(&self.modal, Some(Modal::Settings(s)) if s.tab == settings::Tab::Notifications)
                    {
                        self.fetch_tab_data(settings::Tab::Notifications);
                    } else {
                        self.retry.forget(&Job::ServerSettings);
                    }
                }
            }
        }
    }

    pub fn on_event(&mut self, ev: AppEvent) {
        self.handle_event(ev);
        self.settle_modal();
    }

    /// A screen opened from another one (`modal_parent`) has closed: the
    /// other one comes back, unless the app went elsewhere meanwhile.
    pub fn settle_modal(&mut self) {
        if self.modal.is_some() {
            return;
        }
        if let Some(parent) = self.modal_parent.take()
            && self.profile.is_empty()
            && !self.quit
        {
            if let Modal::Settings(s) = &*parent {
                // What it shows may have changed meanwhile (e.g. a new display name).
                let tab = s.tab;
                self.fetch_tab_data(tab);
            }
            self.modal = Some(*parent);
        }
        self.ask_login_again();
    }

    pub fn handle_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::Chats(server) => {
                self.loaded(&Job::ChatList);
                self.on_server_chats(server)
            }
            AppEvent::Failed(job, msg) => self.on_failed(job, msg),
            AppEvent::Panicked => {
                self.status = "something failed in the background (run with --log for details)".into();
                // Whatever the failing code wrote to the terminal is painted over.
                self.needs_clear = true;
            }
            AppEvent::PluginLoaded(done) => {
                let fx = self.plugins.loaded(*done);
                self.apply_plugin_effects(fx);
            }
            AppEvent::PluginReplies => {
                let fx = self.plugins.collect();
                self.apply_plugin_effects(fx);
            }
            AppEvent::PluginFiles(ids) => {
                self.refresh_plugins(&ids);
            }
            AppEvent::PluginInstall(ev) => self.on_plugin_install(ev),
            AppEvent::MoreChats(res) => self.on_more_chats(res),
            AppEvent::Names(n) => self.learn_names(n),
            AppEvent::Pictures(p) => self.learn_pictures(p),
            AppEvent::LookedUp(mids) => self.looked_up.extend(mids),
            AppEvent::ProfilePicture(mid, path) => {
                self.looked_up.insert(mid.clone());
                self.learn_pictures_from(HashMap::from([(mid.clone(), path)]), Some(&mid));
            }
            AppEvent::Avatar(mid, img) => self.on_avatar(mid, img),
            AppEvent::History(chat, msgs) => {
                self.loaded(&Job::History(chat.clone()));
                self.loading.remove(&chat);
                self.stale.remove(&chat);
                self.resync.remove(&chat);
                let sealed = msgs.iter().any(|m| m.is_e2ee());
                self.saved(self.store.put_messages(&chat, &msgs, None));
                // The store now has everything (stored + fetched + live), in order;
                // anything shown but not stored (no id yet) stays.
                let keep = self.messages.get(&chat).map_or(0, Vec::len).max(200);
                self.reload_from_store(&chat, keep);
                // The chat-list line follows the history now stored (decrypted,
                // and worded by this rune).
                self.preview_from_store(&chat);
                if sealed {
                    self.retry_decryption(&chat);
                }
                if self.status == "loading…" {
                    self.status.clear();
                }
            }
            AppEvent::Older(chat, msgs, done) => {
                self.older_loading.remove(&chat);
                let sealed = msgs.iter().any(|m| m.is_e2ee());
                self.saved(self.store.put_messages(&chat, &msgs, None));
                let ui: Vec<UiMsg> = msgs.iter().filter_map(|m| to_ui(m, None)).collect();
                let n = self.prepend(&chat, ui);
                if sealed {
                    self.retry_decryption(&chat);
                }
                if done {
                    // Nothing older on the server (the store was read before asking it).
                    self.no_older.insert(chat);
                }
                self.status = if n == 0 && done {
                    "this is the beginning of the conversation".into()
                } else {
                    format!("{n} older messages")
                };
            }
            AppEvent::Decrypted(chat, msgs, more) => {
                self.decrypting.remove(&chat);
                let mut changed = false;
                if !msgs.is_empty() {
                    self.saved(self.store.put_messages(&chat, &msgs, None));
                }
                for m in &msgs {
                    if let Some(ui) = to_ui(m, None) {
                        self.push_message(&chat, ui, false);
                        changed = true;
                    }
                }
                if changed {
                    self.persist_chat(&chat);
                }
                let again = self.decrypt_again.remove(&chat);
                if more || again {
                    self.retry_later(Job::Decrypt(chat));
                } else {
                    self.loaded(&Job::Decrypt(chat));
                }
            }
            AppEvent::Incoming(op) => {
                self.loaded(&Job::Stream);
                self.on_operation(*op)
            }
            AppEvent::Control(name, data) => {
                self.loaded(&Job::Stream);
                if let Some(r) = data.get("nextRevision").and_then(|v| match v {
                    serde_json::Value::String(s) => s.parse().ok(),
                    v => v.as_i64(),
                }) {
                    self.saved(self.store.set_stream_revision(r));
                }
                if name == "fullSync" {
                    // Too much happened while away to replay: re-read the chat list;
                    // chats with unseen messages are fetched when opened.
                    self.status = "catching up…".into();
                    self.resync.extend(self.chats.iter().map(|c| c.mid.clone()));
                    self.messages
                        .retain(|chat, _| self.open.as_deref() == Some(chat.as_str()));
                    if let Some(open) = self.open.clone()
                        && self.loading.insert(open.clone())
                    {
                        spawn_history(self.client.clone(), self.tx.clone(), self.store.clone(), open);
                    }
                    spawn_chat_list(self.client.clone(), self.tx.clone());
                }
            }
            AppEvent::Sent(chat, msg, stored) => {
                if let Some(m) = stored {
                    self.saved(self.store.put_message(&chat, &m, None));
                }
                self.push_message(&chat, *msg, false);
                // With receipts off, only when it hides nothing unread.
                let on = self.read_receipts();
                if let Some(c) = self.chats.iter_mut().find(|c| c.mid == chat)
                    && (on || c.unread == 0)
                {
                    c.unread = 0;
                    c.last_seen = c.last_id.clone();
                }
                self.persist_chat(&chat);
                self.sort_chats(self.selected_mid());
                self.status = "sent".into();
            }
            AppEvent::Status(s) => self.status = s,
            AppEvent::LoginExpired(why) => self.on_login_expired(&why),
            AppEvent::Found(found) => self.on_found(*found),
            AppEvent::CurrentLocation(request, result) => self.on_current_location(request, result),
            AppEvent::Geocoded(request, address) => self.on_geocoded(request, address),
            AppEvent::Terminate => self.quit = true,
            AppEvent::Invitations(chats, full) => {
                if full {
                    self.loaded(&Job::Invitations);
                }
                self.on_invitations(chats, full)
            }
            AppEvent::InviteAnswered(mid, accepted, res) => self.on_invite_answered(mid, accepted, res),
            AppEvent::ReactionFailed(id, before, tried, e) => self.on_reaction_failed(&id, before, tried, e),
            AppEvent::Profile(mid, res) => self.on_profile_loaded(mid, res),
            AppEvent::Members(m) => {
                let selected = self.selected_mid();
                for (chat, (members, invitees)) in m {
                    self.members.insert(chat.clone(), members);
                    self.invitees.insert(chat, invitees);
                }
                self.select_chat_mid(selected.as_deref());
            }
            AppEvent::Mutes(m) => {
                for (mid, muted) in m {
                    if let Some(c) = self.chats.iter_mut().find(|c| c.mid == mid)
                        && c.muted != muted
                    {
                        c.muted = muted;
                        self.persist_chat(&mid);
                    }
                }
                // A muted unread chat stops floating (and an unmuted one starts).
                self.sort_chats(self.selected_mid());
            }
            AppEvent::Contacts(list) => {
                self.loaded(&Job::Contacts);
                self.saved(self.store.upsert_contacts(&list));
                let mut mutes = HashMap::new();
                let mut names = HashMap::new();
                let mut pictures = HashMap::new();
                for c in &list {
                    self.contacts.insert(c.mid.clone(), c.name().to_owned());
                    names.insert(c.mid.clone(), c.name().to_owned());
                    pictures.insert(c.mid.clone(), c.picture());
                    mutes.insert(c.mid.clone(), c.notifications_disabled());
                }
                // Through the same paths as any lookup, so every view picks the changes up.
                self.looked_up.extend(names.keys().cloned());
                self.learn_names(names);
                self.learn_pictures(pictures);
                self.handle_event(AppEvent::Mutes(mutes));
            }
            AppEvent::Unsent(chat, id, res) => match res {
                Ok(()) => {
                    self.saved(self.store.mark_unsent(&id));
                    let op = Operation {
                        r#type: op_type::DESTROY_MESSAGE,
                        param1: Some(chat),
                        param2: Some(id),
                        ..Default::default()
                    };
                    self.on_operation(op);
                    self.status = "message unsent".into();
                }
                Err(e) => self.status = format!("could not unsend: {e}"),
            },
            AppEvent::Left(chat, res) => match res {
                Ok(()) => {
                    self.status = format!("left {}", self.name(&chat));
                    self.remove_chat(&chat);
                }
                Err(e) => self.status = format!("could not leave: {e}"),
            },
            AppEvent::Muted(chat, muted, res) => match res {
                Ok(()) => {
                    if let Some(c) = self.chats.iter_mut().find(|c| c.mid == chat) {
                        c.muted = muted;
                    }
                    self.persist_chat(&chat);
                    self.sort_chats(self.selected_mid());
                    let verb = if muted { "muted" } else { "notifications on for" };
                    self.status = format!("{verb} {}", self.name(&chat));
                }
                Err(e) => self.status = format!("could not change notifications: {e}"),
            },
            AppEvent::GroupCreated(res, invited) => match res {
                Ok(chat) => {
                    let mid = chat.chat_mid.clone();
                    self.names.insert(mid.clone(), chat.chat_name.clone());
                    self.learn_pictures(HashMap::from([(mid.clone(), chat.picture())]));
                    // Prefer what the server says; it may already list members/invitees.
                    let mut members = chat.member_mids();
                    if !members.contains(&self.me) {
                        members.insert(0, self.me.clone());
                    }
                    let invitees = match chat.invitee_mids() {
                        v if v.is_empty() => invited,
                        v => v,
                    };
                    let invitees: Vec<String> =
                        invitees.into_iter().filter(|m| !members.contains(m)).collect();
                    self.members.insert(mid.clone(), members);
                    self.invitees.insert(mid.clone(), invitees);
                    let selected = self.selected_mid();
                    // A stream op or reload may have added it already: never list it twice.
                    if !self.chats.iter().any(|c| c.mid == mid) {
                        self.chats.push(ChatEntry {
                            mid: mid.clone(),
                            preview: "You created the group".into(),
                            last_time: chat.created_time().unwrap_or_else(now_ms),
                            ..Default::default()
                        });
                    }
                    self.sort_chats(selected);
                    self.messages.entry(mid.clone()).or_default();
                    self.persist_chat(&mid);
                    self.status = format!("created {}", chat.chat_name);
                    self.enter_chat(mid);
                }
                Err(e) => self.status = format!("could not create the group: {e}"),
            },
            AppEvent::Invited(chat, mids, res) => match res {
                Ok(()) => {
                    let n = mids.len();
                    self.invitees.entry(chat.clone()).or_default().extend(mids);
                    self.status = format!("invited {n} to {}", self.name(&chat));
                }
                Err(e) => self.status = format!("could not invite: {e}"),
            },
            AppEvent::Renamed(chat, name, res) => match res {
                Ok(()) => {
                    self.names.insert(chat.clone(), name.clone());
                    self.persist_chat(&chat);
                    self.status = format!("renamed to {name}");
                }
                Err(e) => self.status = format!("could not rename: {e}"),
            },
            AppEvent::StickerPackages(res) => self.on_sticker_packages(res),
            AppEvent::EmojiPackages(res) => self.on_emoji_packages(res),
            AppEvent::StickerPic(id, res) => {
                let slot = match res {
                    Ok(img) => Load::Ready(Picture::new(img, self.picker.as_ref())),
                    Err(e) => Load::Failed(e),
                };
                self.sticker_pics.insert(id, slot);
            }
            AppEvent::FilePreview(path, res) => {
                let slot = match res {
                    Ok(img) => Load::Ready(Picture::new(img, self.picker.as_ref())),
                    Err(e) => Load::Failed(e),
                };
                self.file_previews.insert(path, slot);
            }
            AppEvent::UploadProgress(id, sent, total) => {
                if let Some(u) = self.uploads.iter_mut().find(|u| u.id == id) {
                    u.progress = Some((sent, total));
                    let what = u.name.clone();
                    self.note_upload(&what, sent, total);
                }
            }
            AppEvent::CoverProgress(sent, total) => self.note_upload(attach::COVER, sent, total),
            AppEvent::SendDone(id, failed) => self.on_send_done(id, failed),
            AppEvent::UploadDone(id, failed) => match failed {
                None => self.uploads.retain(|u| u.id != id),
                Some(f) => {
                    if let Some(u) = self.uploads.iter_mut().find(|u| u.id == id) {
                        self.status = outbox::not_sent_status(&f);
                        u.failed = Some(f);
                    }
                }
            },
            AppEvent::ServerSettings(res) => {
                self.server_settings = Some(match res {
                    Ok(v) => {
                        self.loaded(&Job::ServerSettings);
                        Load::Ready(v)
                    }
                    Err(e) => {
                        self.retry_later(Job::ServerSettings);
                        Load::Failed(e)
                    }
                });
            }
            AppEvent::ServerSettingSaved(field, value, res) => match res {
                Ok(()) => self.status = "saved to your LINE account".into(),
                Err(e) => {
                    if let Some(Load::Ready(v)) = self.server_settings.as_mut() {
                        v[field] = serde_json::Value::Bool(!value);
                    }
                    self.status = format!("LINE refused the change: {e}");
                }
            },
            AppEvent::MyProfile(res) => {
                self.my_profile = Some(match res {
                    Ok(p) => {
                        self.loaded(&Job::MyProfile);
                        Load::Ready((p.display_name, p.status_message))
                    }
                    Err(e) => {
                        self.retry_later(Job::MyProfile);
                        Load::Failed(e)
                    }
                });
            }
            AppEvent::CoverSet(res) => match res {
                Ok(()) => {
                    self.status = "profile cover updated".into();
                    let me = self.me.clone();
                    self.reload_profile(&me);
                }
                Err(e) => self.status = format!("could not change the cover: {e}"),
            },
            AppEvent::ProfileChanged => {
                self.my_profile = None;
                self.profiles.remove(&self.me);
                if matches!(&self.modal, Some(Modal::Settings(s)) if s.tab == settings::Tab::Account) {
                    self.fetch_tab_data(settings::Tab::Account);
                }
            }
            AppEvent::Receipt(s, outcome) => self.on_receipt(s, outcome),
            AppEvent::Tick => {
                let now = std::time::Instant::now();
                self.typing.retain(|_, (_, until)| *until > now);
            }
            AppEvent::Thumb(id, res) => {
                self.media.done(&MediaKey::Thumb(id.clone()));
                let slot = match res {
                    Ok((img, qr)) => {
                        if !qr.is_empty() {
                            self.qr.insert(id.clone(), qr);
                        }
                        self.loaded(&Job::Thumb(id.clone()));
                        Load::Ready(Picture::new(img, self.picker.as_ref()))
                    }
                    Err(e) => {
                        self.retry_later(Job::Thumb(id.clone()));
                        Load::Failed(e)
                    }
                };
                self.thumbs.insert(id, slot);
            }
            AppEvent::AnimFrame(id) => {
                let frame = self
                    .anim
                    .as_ref()
                    .filter(|p| p.id == id)
                    .and_then(anim::Player::take_frame);
                if let (Some(img), Some(Load::Ready(media))) = (frame, self.full.get_mut(&id)) {
                    // Replace the picture on screen with the new frame.
                    media.picture = Some(Picture::new(img, self.picker.as_ref()));
                }
            }
            AppEvent::Full(id, res) => match res {
                Ok(Downloaded {
                    data,
                    file_name,
                    picture,
                    note,
                    qr,
                }) => {
                    // The original may show a code the smaller picture missed.
                    if !qr.is_empty() {
                        self.qr.insert(id.clone(), qr);
                    }
                    let picture = picture.map(|p| Picture::new(p, self.picker.as_ref()));
                    if let Some(n) = &note {
                        self.status = n.clone();
                    }
                    self.remember_full(
                        id.clone(),
                        FullMedia {
                            data,
                            file_name,
                            picture,
                            note,
                        },
                    );
                    if self.status == "downloading…" {
                        self.status.clear();
                    }
                    if let Some(after) = self.pending.remove(&id) {
                        self.finish(&id, after);
                    }
                }
                Err(e) => {
                    self.pending.remove(&id);
                    self.status = format!("download failed: {e}");
                    self.full.insert(id, Load::Failed(e));
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    fn asks_to_log_in(a: &App) -> bool {
        matches!(&a.modal, Some(Modal::Confirm(c)) if c.action == Action::Relogin && !c.yes)
    }

    #[test]
    fn an_ended_login_offers_a_new_one_once() {
        let mut a = app();
        a.login_failure = Some("timed out".into());
        a.on_event(AppEvent::LoginExpired("kicked".into()));
        assert!(asks_to_log_in(&a));
        let shown = screen(&mut a);
        assert!(
            shown.contains("LINE ended this login") && shown.contains("timed out"),
            "{shown}"
        );
        key(&mut a, KeyCode::Char('n'));
        assert!(a.modal.is_none() && !a.quit);

        // The stream's retries fail the same way: said, not asked again.
        a.on_event(AppEvent::LoginExpired("kicked".into()));
        a.on_event(AppEvent::Failed(Job::Stream, "event stream stopped".into()));
        assert!(a.modal.is_none());
        assert!(a.status.contains("Log in again"), "{}", a.status);

        // Still there in the main menu.
        ctrl_x(&mut a);
        choose(&mut a, "Log in again");
        assert!(asks_to_log_in(&a));
        key(&mut a, KeyCode::Char('y'));
        assert!(a.relogin && a.quit);
    }

    #[test]
    fn the_login_question_waits_for_typing_and_open_screens() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.focus = Focus::Input;
        type_text(&mut a, "ma");
        a.on_event(AppEvent::LoginExpired("kicked".into()));
        type_text(&mut a, "y");
        assert_eq!(a.input.as_str(), "may");
        assert!(a.modal.is_none() && !a.quit);
        a.input = TextInput::default();
        a.main_menu();
        a.on_event(AppEvent::Tick);
        assert!(matches!(a.modal, Some(Modal::Menu(_))));
        a.modal = None;
        a.on_event(AppEvent::Tick);
        assert!(asks_to_log_in(&a));
    }

    #[test]
    fn a_login_line_answers_again_is_not_expired() {
        let mut a = app();
        a.on_event(AppEvent::LoginExpired("kicked".into()));
        key(&mut a, KeyCode::Esc);
        a.on_event(AppEvent::Control(
            "start".into(),
            serde_json::json!({ "nextRevision": 1 }),
        ));
        assert!(!a.login_expired);
        ctrl_x(&mut a);
        assert!(
            matches!(&a.modal, Some(Modal::Menu(m)) if !m.items.iter().any(|(l, _)| l.contains("Log in again")))
        );
        a.on_event(AppEvent::LoginExpired("kicked".into()));
        assert!(a.login_expired && a.ask_login);
    }

    #[test]
    fn failed_history_stays_stale_and_is_queued() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.stale.insert("Ua".into());
        a.loading.insert("Ua".into());
        a.on_event(AppEvent::Failed(
            Job::History("Ua".into()),
            "history failed: offline".into(),
        ));
        assert!(!a.loading.contains("Ua"));
        // Still marked: the retry (or opening it again) fetches it.
        assert!(a.stale.contains("Ua"));
        assert!(a.retry.contains(&Job::History("Ua".into())));
        assert_eq!(a.status, "history failed: offline — retrying in 2s");
        // Messages already shown stay.
        assert_eq!(a.messages["Ua"].len(), 3);
    }

    #[test]
    fn a_failed_decryption_is_retried_and_replaced() {
        let mut a = app();
        let mut sealed = sent("10", "Ua", "Ume", "");
        sealed.text = None;
        sealed.chunks = Some(vec!["AAAA".into(); 5]);
        sealed.content_metadata.insert("e2eeVersion".into(), "2".into());
        let mut failed = op(serde_json::json!({"revision": 1, "type": 26, "message": sealed}));
        failed.e2ee_error = Some(rune::E2eeFailure {
            kind: rune::E2eeErrorKind::PeerKeyUnavailable {
                mid: "Ua".into(),
                key_id: 7,
            },
            detail: "no key yet".into(),
        });
        a.on_operation(failed);
        // Temporary failure: shown as such and kept for another pass, not
        // written over the sealed original.
        assert_eq!(
            a.messages["Ua"].last().unwrap().text,
            "🔒 [cannot decrypt: no key yet]"
        );
        assert!(a.retry.contains(&Job::Decrypt("Ua".into())));
        let stored = a.store.message("10").unwrap().unwrap();
        assert!(stored.message.is_e2ee());
        assert_eq!(stored.e2ee_error.as_deref(), Some("no key yet"));

        // The key arrives: the retry opens it and replaces the error everywhere.
        let mut opened = sent("10", "Ua", "Ume", "hello");
        opened.created_time = stored.message.created_time;
        a.on_event(AppEvent::Decrypted("Ua".into(), vec![opened], false));
        let shown: Vec<&UiMsg> = a.messages["Ua"].iter().filter(|m| m.id == "10").collect();
        assert_eq!(shown.len(), 1, "no duplicate row");
        assert_eq!(shown[0].text, "hello");
        assert_eq!(a.chats.iter().find(|c| c.mid == "Ua").unwrap().preview, "hello");
        let stored = a.store.message("10").unwrap().unwrap();
        assert_eq!(stored.message.text.as_deref(), Some("hello"));
        assert_eq!(stored.e2ee_error, None);
        assert!(!a.retry.contains(&Job::Decrypt("Ua".into())));
    }

    #[test]
    fn a_failed_replay_never_hides_a_decrypted_message() {
        let mut a = app();
        let plain = sent("10", "Ua", "Ume", "already read");
        a.store.put_message("Ua", &plain, None).unwrap();
        a.messages
            .get_mut("Ua")
            .unwrap()
            .push(to_ui(&plain, None).unwrap());
        // A replayed copy is still sealed and its key cannot be fetched now.
        let mut sealed = plain.clone();
        sealed.text = None;
        sealed.chunks = Some(vec!["AAAA".into(); 5]);
        sealed.content_metadata.insert("e2eeVersion".into(), "2".into());
        let mut replay = op(serde_json::json!({"revision": 2, "type": 26, "message": sealed}));
        replay.e2ee_error = Some(rune::E2eeFailure {
            kind: rune::E2eeErrorKind::PeerKeyUnavailable {
                mid: "Ua".into(),
                key_id: 7,
            },
            detail: "key retired".into(),
        });
        a.on_operation(replay);
        let shown: Vec<&UiMsg> = a.messages["Ua"].iter().filter(|m| m.id == "10").collect();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].text, "already read");
        let stored = a.store.message("10").unwrap().unwrap();
        assert_eq!(stored.message.text.as_deref(), Some("already read"));
        assert_eq!(stored.e2ee_error, None);
    }

    #[test]
    fn restart_retries_messages_left_sealed() {
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_chat(&ChatRow {
                mid: "Ua".into(),
                ..Default::default()
            })
            .unwrap();
        let mut sealed = sent("10", "Ua", "Ume", "");
        sealed.text = None;
        sealed.chunks = Some(vec!["AAAA".into(); 5]);
        store.put_message("Ua", &sealed, Some("no key yet")).unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        let a = App::new(Client::new(Config::default()).unwrap(), "Ume".into(), tx, store);
        assert!(a.retry.contains(&Job::Decrypt("Ua".into())));
    }

    #[test]
    fn a_permanent_decryption_failure_is_not_retried() {
        let mut a = app();
        let mut sealed = sent("10", "Ua", "Ume", "");
        sealed.text = None;
        sealed.chunks = Some(vec!["AAAA".into(); 5]);
        sealed.content_metadata.insert("e2eeVersion".into(), "2".into());
        let mut bad = op(serde_json::json!({"revision": 1, "type": 26, "message": sealed}));
        bad.e2ee_error = Some(rune::E2eeFailure {
            kind: rune::E2eeErrorKind::DecryptionFailed,
            detail: "Ciphertext MAC is invalid".into(),
        });
        a.on_operation(bad);
        // Shown (the user can see it was refused), but a retry could never help.
        assert_eq!(
            a.messages["Ua"].last().unwrap().text,
            "🔒 [cannot decrypt: Ciphertext MAC is invalid]"
        );
        assert!(!a.retry.contains(&Job::Decrypt("Ua".into())));
    }

    #[test]
    fn sealed_history_queues_a_decryption_retry() {
        let mut a = app();
        let mut sealed = sent("10", "Ua", "Ume", "");
        sealed.text = None;
        sealed.chunks = Some(vec!["AAAA".into(); 5]);
        sealed.content_metadata.insert("e2eeVersion".into(), "2".into());
        a.on_event(AppEvent::History("Ua".into(), vec![sealed]));
        assert!(a.retry.contains(&Job::Decrypt("Ua".into())));
        // The sealed original is kept (history decryption failures are silent).
        assert!(a.store.message("10").unwrap().unwrap().message.is_e2ee());
    }

    #[test]
    fn failed_avatars_are_retried_on_their_own_schedule() {
        let mut a = app();
        a.on_avatar("Ua".into(), None);
        assert!(matches!(a.avatars.get("Ua"), Some(Load::Failed(_))));
        a.on_event(AppEvent::Failed(Job::ChatList, "chat list failed".into()));
        // The chat list comes through: that does not move the avatar's retry.
        a.on_event(AppEvent::Chats(Vec::new()));
        assert!(!a.retry.contains(&Job::ChatList));
        a.run_retries();
        assert!(matches!(a.avatars.get("Ua"), Some(Load::Failed(_))));
        assert!(a.retry.contains(&Job::Avatar("Ua".into())));
        // When its own time comes, the failure is dropped and the next draw asks again.
        let due = a.retry.next_due().unwrap();
        assert_eq!(a.retry.take_due(due), vec![Job::Avatar("Ua".into())]);
        a.retry
            .failed(Job::Avatar("Ua".into()), Instant::now() - Duration::from_secs(60));
        a.run_retries();
        assert!(!a.avatars.contains_key("Ua"));
        // It loads: only its own entry goes.
        a.on_avatar("Ua".into(), Some(image::DynamicImage::new_rgba8(4, 4)));
        assert!(!a.retry.contains(&Job::Avatar("Ua".into())));
    }

    #[test]
    fn failed_store_writes_reach_the_status_line() {
        let mut a = app();
        assert_eq!(a.saved(Ok::<_, rune::Error>(1)), Some(1));
        a.report_store_failure();
        assert!(!a.status.contains("local store"));
        assert_eq!(
            a.saved::<()>(Err(rune::Error::Protocol("store: disk is full".into()))),
            None
        );
        a.report_store_failure();
        assert!(a.status.contains("could not save to the local store") && a.status.contains("disk is full"));
        // Reported once.
        a.status.clear();
        a.report_store_failure();
        assert!(a.status.is_empty());
    }
}
