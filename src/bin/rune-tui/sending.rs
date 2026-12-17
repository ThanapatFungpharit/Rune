//! Sending: the message line's `submit` (text, replies and the `/` commands
//! that act on the open chat; `keymap::COMMANDS` lists them) and
//! `send_outgoing`, which shows a message once LINE accepted it.

use crate::*;

/// Complete LINE's copy of a message we sent (which may still be sealed)
/// from what we sent, so it can be shown and stored in plain form.
fn fill_from_outgoing(m: &mut Message, out: &OutgoingMessage, me: &str) {
    if m.from.is_empty() {
        m.from = me.to_owned();
    }
    if m.to.is_empty() {
        m.to = out.to.clone();
    }
    m.to_type = MidType::of(&out.to) as i64;
    m.content_type = out.content_type;
    let empty = m.text.as_deref().is_none_or(str::is_empty);
    if m.is_e2ee() || empty {
        m.text = out.text.clone();
    }
    m.chunks = None;
    for (k, v) in &out.content_metadata {
        m.content_metadata.entry(k.clone()).or_insert_with(|| v.clone());
    }
    for (k, v) in &out.extra {
        if k != "hasContent" {
            m.extra.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    if m.created_time.is_none() {
        m.created_time = Some(now_ms());
    }
}

/// Whether `word` looks like a `/command` (`/` and a name), not text such as a path.
fn is_command_word(word: &str) -> bool {
    word.strip_prefix('/').is_some_and(|name| {
        name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    })
}

impl App {
    /// Send any message, showing it once LINE accepted it.
    pub fn send_outgoing(&mut self, chat: String, out: OutgoingMessage, label: String) {
        self.status = "sending…".into();
        // What we send shows at the bottom: go there, as if scrolled back down.
        if self.open.as_deref() == Some(chat.as_str()) {
            self.scroll = 0;
        }
        let (client, tx, me) = (self.client.clone(), self.tx.clone(), self.me.clone());
        tokio::spawn(async move {
            match client.send_message(&out).await {
                Ok(m) => {
                    let mut m = client.decrypt_message(&m).await.unwrap_or(m);
                    fill_from_outgoing(&mut m, &out, &me);
                    let mut ui = to_ui(&m, None).unwrap_or_else(|| UiMsg {
                        id: m.id.clone(),
                        from: me.clone(),
                        time: m.created_time.unwrap_or_else(now_ms),
                        text: label,
                        raw: None,
                        reply_to: None,
                        forwarded: false,
                        reactions: Vec::new(),
                        unsent: false,
                        delivered: 0,
                        written: true,
                        plain: false,
                    });
                    ui.from = me;
                    let _ = tx.send(AppEvent::Sent(chat, Box::new(ui), Some(Box::new(m))));
                }
                Err(e) => drop(tx.send(AppEvent::Status(format!("send failed: {e}")))),
            }
        });
    }

    pub fn submit(&mut self) {
        let text = self.input.take();
        let text = text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        if let Some(chat) = &self.open {
            self.saved(self.store.remove(&format!("{DRAFT_KEY}{chat}")));
        }
        // Several lines are a message, never a command.
        let (cmd, arg) = match text.split_once(char::is_whitespace) {
            _ if text.contains('\n') => ("", ""),
            Some((c, a)) => (c, a.trim()),
            None => (text.as_str(), ""),
        };
        // Plugin commands (never one of rune's own: see `keymap::CORE_COMMANDS`).
        if let Some(name) = cmd.strip_prefix('/')
            && !name.is_empty()
            && !name.starts_with('/')
            && self.plugin_command(name, arg)
        {
            return;
        }
        let Some(chat) = self.open.clone() else {
            self.status = "open a chat first".into();
            return;
        };
        let is_group = MidType::of(&chat) != MidType::User;
        match cmd {
            "/save" if arg.is_empty() => {
                self.input.set(text.clone());
                self.status = "usage: /save PATH (or s on a selected message)".into();
                return;
            }
            "/save" => return self.save_latest_media(&chat, arg.to_owned()),
            "/attach" | "/image" | "/file" | "/send" => {
                let path = (!arg.is_empty()).then(|| attach::expand_home(arg));
                return match path {
                    Some(p) if p.is_file() => self.open_attach(Some(p)),
                    Some(p) if p.is_dir() => {
                        self.open_attach(None);
                        if let Some(Modal::Attach(a)) = self.modal.as_mut() {
                            *a = attach::Attach::new(p);
                        }
                    }
                    Some(p) => self.status = format!("no such file: {}", p.display()),
                    None => self.open_attach(None),
                };
            }
            "/sticker" | "/stickers" => return self.open_stickers(),
            "/location" => return self.run_action(Action::Location),
            "/contact" => return self.run_action(Action::ShareContact),
            "/invite" if is_group => return self.run_action(Action::Invite(chat)),
            "/leave" if is_group => return self.run_action(Action::ConfirmLeave(chat)),
            "/rename" if is_group => return self.run_action(Action::Rename(chat)),
            "/albums" | "/album" if is_group => return self.run_action(Action::Albums(chat)),
            "/invite" | "/leave" | "/rename" | "/albums" | "/album" => {
                self.input.set(text.clone());
                self.status = format!("{cmd} is for groups (type //{} to send it as text)", &cmd[1..]);
                return;
            }
            "/mute" => return self.run_action(Action::Mute(chat, true)),
            "/unmute" => return self.run_action(Action::Mute(chat, false)),
            _ => {}
        }
        // "//text" sends "/text"; an unknown command is never sent by accident,
        // whatever follows it (a path such as "/usr/bin …" is text).
        let text = if let Some(rest) = text.strip_prefix("//") {
            format!("/{rest}")
        } else if is_command_word(cmd) {
            self.input.set(text.clone());
            self.status =
                format!("unknown command {cmd} (start with // to send it as text; F1 lists the commands)");
            return;
        } else {
            text
        };
        let out = match self.replying.take() {
            Some(id) => OutgoingMessage::reply(&chat, &text, &id),
            None => OutgoingMessage::text(&chat, &text),
        };
        self.send_outgoing(chat, out, text);
    }

    /// `/save PATH`: the newest media of a chat to a file.
    fn save_latest_media(&mut self, chat: &str, path: String) {
        let media = self
            .messages
            .get(chat)
            .and_then(|l| l.iter().rev().filter(|m| !m.unsent).find_map(|m| m.raw.clone()));
        let Some(m) = media else {
            self.status = "no media in this chat".into();
            return;
        };
        let path = attach::expand_home(&path);
        if std::fs::symlink_metadata(&path).is_ok() {
            self.status = format!("{} already exists; choose another name", path.display());
            return;
        }
        let (client, tx) = (self.client.clone(), self.tx.clone());
        self.status = "downloading…".into();
        tokio::spawn(async move {
            let s = match client.download_media(&m, false).await {
                Ok(data) => {
                    let len = data.len();
                    let p = path.clone();
                    // A file created there meanwhile is still never replaced.
                    let written = tokio::task::spawn_blocking(move || write_new(&p, &data))
                        .await
                        .map_err(std::io::Error::other)
                        .and_then(|r| r);
                    match written {
                        Ok(()) => format!("saved {len} bytes to {}", path.display()),
                        Err(e) => format!("write failed: {e}"),
                    }
                }
                Err(e) => format!("download failed: {e}"),
            };
            let _ = tx.send(AppEvent::Status(s));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[tokio::test]
    async fn screens_are_not_commands_and_unknown_commands_are_never_sent() {
        let mut a = app();
        a.open_chat("Ua".into());
        a.focus = Focus::Input;
        // The screens are in the menus; their old names are unknown commands.
        for typed in [
            "/settings",
            "/plugins",
            "/help",
            "/quit",
            "/group",
            "/newgroup",
            "/menu",
            "/join",
            "/flex",
        ] {
            submit(&mut a, typed);
            assert!(
                a.status.contains(&format!("unknown command {typed}")),
                "{typed}: {}",
                a.status
            );
            assert_eq!(a.input.as_str(), typed, "never sent");
            assert!(a.modal.is_none() && !a.quit, "{typed}");
            a.input.take();
        }
        // Unknown commands stay in the line, whatever follows them.
        submit(&mut a, "/shrug that is a long sentence after a typo");
        assert!(a.status.contains("unknown command /shrug"), "{}", a.status);
        assert_eq!(a.input.as_str(), "/shrug that is a long sentence after a typo");
        a.input.take();
        // Group commands in a 1:1 chat say so instead of sending.
        submit(&mut a, "/invite");
        assert!(a.status.contains("for groups"), "{}", a.status);
        assert_eq!(a.input.as_str(), "/invite");
        a.input.take();
        submit(&mut a, "/save");
        assert!(a.status.contains("usage: /save PATH"), "{}", a.status);
        a.input.take();
        // Paths and `//` are text.
        submit(&mut a, "/usr/bin is where it is");
        assert_eq!(a.input.as_str(), "");
        submit(&mut a, "//settings");
        assert_eq!(a.input.as_str(), "");
        assert!(is_command_word("/mute") && !is_command_word("/usr/bin") && !is_command_word("/"));
    }

    #[tokio::test]
    async fn a_refused_reaction_gives_way_to_the_previous_one() {
        use rune::Reaction;
        let mut a = app();
        let id = "00".to_owned(); // a message of chat Ua
        let mine = |a: &App| {
            a.find_msg(&id).and_then(|m| {
                m.reactions
                    .iter()
                    .find(|r| r.from == "Ume")
                    .map(|r| r.kind.clone())
            })
        };
        let nice = Some(ReactionKind::Predefined(Reaction::Nice as i64));
        let love = Some(ReactionKind::Predefined(Reaction::Love as i64));
        a.react(&id, Some(modal::NewReaction::Builtin(Reaction::Nice)));
        a.react(&id, Some(modal::NewReaction::Builtin(Reaction::Love)));
        assert_eq!(mine(&a), love, "shown at once");
        // LINE refuses ❤️: 👍 is back, on screen and in the store.
        a.on_reaction_failed(&id, nice.clone(), love.clone(), "refused".into());
        assert_eq!(mine(&a), nice);
        assert!(a.status.contains("reaction failed"));
        // A refusal for a reaction that was replaced meanwhile changes nothing.
        a.on_reaction_failed(&id, None, love, "late".into());
        assert_eq!(mine(&a), nice);
    }

    #[tokio::test]
    async fn sending_scrolls_back_to_the_newest_message() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.focus = Focus::Input;
        a.scroll = 10;
        type_text(&mut a, "hi");
        key(&mut a, KeyCode::Enter);
        assert_eq!(a.scroll, 0);
    }

    #[test]
    fn the_message_line_help_lists_its_commands() {
        let lines = keymap::help_lines(keymap::Ctx::Compose);
        assert!(lines.iter().any(|(k, _)| k == "/attach [PATH]"));
        // The messages have the `/` key (search), not the `/commands`.
        let messages = keymap::help_lines(keymap::Ctx::Messages);
        assert!(
            !messages
                .iter()
                .any(|(k, _)| is_command_word(k.split(' ').next().unwrap_or("")))
        );
        assert!(messages.contains(&("/".into(), "search this chat's messages")));
    }

    #[tokio::test]
    async fn the_message_line_takes_several_lines_and_sends_them_as_one() {
        let mut a = app();
        a.enter_chat("Ua".into());
        type_text(&mut a, "hi");
        key_with_modifiers(&mut a, KeyCode::Enter, KeyModifiers::SHIFT);
        type_text(&mut a, "there");
        key_with_modifiers(&mut a, KeyCode::Enter, KeyModifiers::ALT);
        key_with_modifiers(&mut a, KeyCode::Char('j'), KeyModifiers::CONTROL);
        type_text(&mut a, "/mute");
        assert_eq!(a.input, "hi\nthere\n\n/mute");
        let shown = screen(&mut a);
        assert!(shown.contains("Message · 4 lines"), "{shown}");
        assert!(shown.contains("│there "), "the composer grew: {shown}");
        // ↑ walks up the lines, and only above the first selects messages.
        for _ in 0..3 {
            key(&mut a, KeyCode::Up);
            assert_eq!((a.focus, a.sel), (Focus::Input, None));
        }
        key(&mut a, KeyCode::Down);
        type_text(&mut a, "!");
        assert_eq!(a.input, "hi\nthere!\n\n/mute");
        key(&mut a, KeyCode::Up);
        key(&mut a, KeyCode::Up);
        assert_eq!(a.focus, Focus::Messages);
        key(&mut a, KeyCode::Esc);
        // Several lines are a message even when one looks like a command.
        key(&mut a, KeyCode::Enter);
        assert_eq!((a.input.as_str(), a.status.as_str()), ("", "sending…"));
    }
}
