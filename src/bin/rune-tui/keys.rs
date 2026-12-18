//! Keys, mouse and paste: what has the keys (`key_context`), each view's
//! key handling through `keymap`, clicks and the wheel (acting through
//! `modal_cmd`, never a synthesized key), held modifiers and the
//! status-line hints (`available`, `hint`).

use crate::*;

/// The modifier a modifier key gives (none for those bindings never use).
fn modifier_of(key: crossterm::event::ModifierKeyCode) -> KeyModifiers {
    use crossterm::event::ModifierKeyCode as M;
    match key {
        M::LeftControl | M::RightControl => KeyModifiers::CONTROL,
        M::LeftAlt | M::RightAlt => KeyModifiers::ALT,
        M::LeftShift | M::RightShift => KeyModifiers::SHIFT,
        _ => KeyModifiers::NONE,
    }
}

/// Where plugins' `Alt-<letter/digit>` keys are dispatched.
pub fn plugin_keys_answer(ctx: keymap::Ctx) -> bool {
    use keymap::Ctx;
    matches!(
        ctx,
        Ctx::ChatList | Ctx::ChatSearch | Ctx::Compose | Ctx::Messages | Ctx::Viewer
    )
}

/// Text columns of a message line `width` columns wide: the prompt before
/// the text and a column after it.
pub fn composer_text_w(width: u16) -> usize {
    width.saturating_sub(COMPOSER_PROMPT_W + 1) as usize
}

/// The message line's prompt (`› `, with the margin before it).
pub const COMPOSER_PROMPT_W: u16 = 3;

pub fn typed_char(k: &KeyEvent) -> Option<char> {
    match k.code {
        KeyCode::Char(c)
            if !c.is_control() && !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            Some(c)
        }
        _ => None,
    }
}

impl App {
    pub fn on_key(&mut self, k: KeyEvent) {
        let Some(k) = self.note_modifiers(k) else {
            return;
        };
        if k.kind == KeyEventKind::Press {
            self.expire_status();
        }
        self.handle_key(k);
        self.settle_modal();
    }

    /// Follow which modifiers are held (the hints show what they reach) and
    /// turn what the full keyboard protocol reports into the presses the rest
    /// of the app expects: a repeat is a press, releases and lone modifiers
    /// are dropped, and Caps Lock changes the case of letters again (the
    /// protocol reports the key, not the text).
    fn note_modifiers(&mut self, mut k: KeyEvent) -> Option<KeyEvent> {
        use crossterm::event::KeyEventState;
        if let KeyCode::Modifier(m) = k.code {
            if modifier_of(m).is_empty() {
                return None;
            }
            if k.kind == KeyEventKind::Release {
                self.held_keys.retain(|&h| h != m);
            } else if !self.held_keys.contains(&m) {
                self.held_keys.push(m);
            }
            self.sync_held();
            return None;
        }
        // Another key's modifiers say which are up again (a release can be
        // lost, say to a window manager's shortcut); they never add one, so a
        // terminal without modifier events never shows held hints. crossterm
        // folds Shift into a character (and drops the flag): there it says nothing.
        let mut down = k.modifiers;
        if matches!(k.code, KeyCode::Char(_) | KeyCode::BackTab) {
            down |= KeyModifiers::SHIFT;
        }
        self.held_keys.retain(|&h| down.contains(modifier_of(h)));
        self.sync_held();
        // Shift-Enter arrived as itself: the terminal tells it from Enter
        // (kitty protocol or modifyOtherKeys), so the hints offer it, from the
        // start next time in this terminal too.
        if k.code == KeyCode::Enter && k.modifiers.contains(KeyModifiers::SHIFT) && !keymap::shift_enter() {
            keymap::set_shift_enter(true);
            let _ = self.store.set(&shift_enter_key(), "1"); // a cache: best effort
        }
        match k.kind {
            KeyEventKind::Release => return None,
            KeyEventKind::Repeat => k.kind = KeyEventKind::Press,
            KeyEventKind::Press => {}
        }
        if k.state.contains(KeyEventState::CAPS_LOCK)
            && !k.modifiers.intersects(keymap::CHORD_MODS)
            && let KeyCode::Char(c) = k.code
            && c.is_alphabetic()
        {
            // Shift undoes Caps Lock (crossterm has already applied Shift).
            let shift = keymap::held().contains(KeyModifiers::SHIFT);
            if c.is_lowercase() != shift {
                let flipped = if shift {
                    c.to_lowercase().next()
                } else {
                    c.to_uppercase().next()
                };
                k.code = KeyCode::Char(flipped.unwrap_or(c));
            }
        }
        Some(k)
    }

    pub fn sync_held(&self) {
        keymap::set_held(
            self.held_keys
                .iter()
                .fold(KeyModifiers::NONE, |m, &h| m | modifier_of(h)),
        );
    }

    /// Remember when the status message changed (called before each frame).
    pub fn note_status(&mut self) {
        if self.status_since.as_ref().is_none_or(|(s, _)| *s != self.status) {
            self.status_since = Some((self.status.clone(), Instant::now()));
        }
    }

    /// Before a key, click or paste is handled: a status message that has
    /// been on screen long enough goes, so old news does not crowd out the
    /// keys. It only goes when someone is there to have read it — never
    /// while the keyboard is idle — and errors stay longer.
    fn expire_status(&mut self) {
        self.note_status();
        if let Some((shown, since)) = &self.status_since
            && !shown.is_empty()
        {
            let keep = if status_is_error(shown) {
                STATUS_ERROR_KEEP
            } else {
                STATUS_KEEP
            };
            if since.elapsed() >= keep {
                self.status.clear();
            }
        }
    }

    fn handle_key(&mut self, k: KeyEvent) {
        use keymap::Cmd;
        if k.kind != KeyEventKind::Press {
            return;
        }
        // Waiting for a new shortcut: whatever is pressed is it.
        if matches!(&self.modal, Some(Modal::Shortcuts(p)) if p.capturing()) {
            return self.modal_key(k);
        }
        let ctx = self.key_context();
        let cmd = keymap::resolve(ctx, &k);
        if cmd == Some(Cmd::Quit) {
            self.quit = true;
            return;
        }
        if matches!(self.modal, Some(Modal::Help { .. })) {
            return self.modal_key(k);
        }
        if cmd == Some(Cmd::Help) {
            return self.open_help(ctx);
        }
        if self.modal.is_some() {
            return self.modal_key(k);
        }
        if cmd == Some(Cmd::Settings) {
            return self.open_settings();
        }
        if cmd == Some(Cmd::MainMenu) {
            return self.main_menu();
        }
        if cmd == Some(Cmd::ReadReceipts) {
            return self.toggle_read_receipts();
        }
        if !self.profile.is_empty() {
            return self.profile_key(k);
        }
        // Chords for the open chat, also while typing.
        match (cmd, self.open.clone()) {
            (Some(Cmd::Search), _) => return self.start_search(),
            (Some(Cmd::ComposeMenu), _) => return self.compose_menu(),
            (Some(Cmd::ChatMenu), Some(mid)) => return self.chat_menu(&mid),
            (Some(Cmd::ChatProfile), Some(mid)) => return self.open_profile(mid),
            (Some(Cmd::ChatMenu | Cmd::ChatProfile), None) => {
                self.status = "open a chat first".into();
                return;
            }
            _ => {}
        }
        // Alt-<letter or digit>: plugin keys (rune binds none of them).
        if cmd.is_none()
            && let Some(c) = keymap::is_plugin_key(&k)
            && plugin_keys_answer(ctx)
            && self.plugin_key(c)
        {
            return;
        }
        match ctx {
            keymap::Ctx::Viewer => self.viewer_key(cmd),
            keymap::Ctx::ChatSearch => self.search_key(cmd, &k),
            keymap::Ctx::ChatList => self.chat_list_key(cmd),
            keymap::Ctx::Compose => self.compose_key(cmd, &k),
            keymap::Ctx::Messages => self.messages_key(cmd, &k),
            _ => {}
        }
        self.left_search();
    }

    fn viewer_key(&mut self, cmd: Option<keymap::Cmd>) {
        use keymap::Cmd;
        match cmd {
            Some(Cmd::Confirm | Cmd::PlayPause) if self.viewer_plays() => self.play_selected(),
            Some(Cmd::PlayPause) if self.viewer_animates() => {
                if let Some(player) = &self.anim {
                    player.toggle_pause();
                    self.status = if player.is_paused() { "paused" } else { "playing" }.into();
                }
            }
            Some(Cmd::PlayPause) => self.status = "nothing to play in this picture".into(),
            Some(Cmd::Back | Cmd::Confirm) => self.close_viewer(),
            Some(Cmd::Left) => self.step_media(false),
            Some(Cmd::Right) => self.step_media(true),
            Some(Cmd::Menu) => self.message_menu(),
            Some(Cmd::Save) => self.act_on_selected(After::Save),
            Some(Cmd::OpenExternal) => self.act_on_selected(After::Open),
            Some(Cmd::OpenLink) if !self.open_selected_link() => {
                self.status = "no link or QR code in this picture".into();
            }
            _ => {}
        }
    }

    fn search_key(&mut self, cmd: Option<keymap::Cmd>, k: &KeyEvent) {
        use keymap::Cmd;
        match cmd {
            Some(Cmd::Back) => self.end_search(),
            Some(Cmd::Confirm) => {
                if let Some(mid) = self.selected_mid() {
                    self.enter_chat(mid);
                }
            }
            Some(Cmd::Up) => self.move_chat_sel(-1),
            Some(Cmd::Down) => {
                let n = self.list_rows().len();
                if self.filtering() && self.list.selected().is_none_or(|i| i + 1 >= n) {
                    self.search_older_chats();
                }
                self.move_chat_sel(1);
            }
            Some(Cmd::PageUp) => self.move_chat_sel(-self.chat_page()),
            Some(Cmd::PageDown) => self.move_chat_sel(self.chat_page()),
            // The query stays for coming back (see `App::left_search`).
            Some(Cmd::SwitchFocus) if self.open.is_some() => self.focus = Focus::Input,
            Some(Cmd::SwitchFocusBack) if self.open.is_some() => self.focus_messages(Focus::Input),
            cmd => {
                let selected = self.selected_mid();
                match self.chat_query.edit(cmd, k) {
                    Edit::Changed => self.chat_query_changed(selected),
                    // Only → past the end leaves; End or Delete there stay in the field.
                    Edit::MovedHitRight if cmd == Some(Cmd::CursorRight) && self.open.is_some() => {
                        self.focus = Focus::Input;
                    }
                    _ => {}
                }
            }
        }
    }

    fn chat_list_key(&mut self, cmd: Option<keymap::Cmd>) {
        use keymap::Cmd;
        let selected = self.selected_mid();
        match cmd {
            Some(Cmd::Up) => self.move_chat_sel(-1),
            Some(Cmd::Down) => self.move_chat_sel(1),
            Some(Cmd::PageUp) => self.move_chat_sel(-self.chat_page()),
            Some(Cmd::PageDown) => self.move_chat_sel(self.chat_page()),
            Some(Cmd::Home) => {
                let first = (!self.list_rows().is_empty()).then_some(0);
                self.list.select(first);
            }
            Some(Cmd::End) => {
                let last = self.list_rows().len().checked_sub(1);
                self.list.select(last);
            }
            Some(Cmd::Confirm) => {
                if let Some(mid) = selected {
                    self.enter_chat(mid);
                }
            }
            Some(Cmd::SwitchFocus) if self.open.is_some() => self.focus = Focus::Input,
            Some(Cmd::SwitchFocusBack) if self.open.is_some() => self.focus_messages(Focus::Input),
            Some(Cmd::Menu) => {
                if let Some(mid) = selected {
                    self.chat_menu(&mid);
                }
            }
            Some(Cmd::Profile) => {
                if let Some(mid) = selected {
                    self.open_profile(mid);
                }
            }
            Some(Cmd::NewGroup) => self.run_action(Action::NewGroup),
            Some(Cmd::NextUnread) => self.jump_to_unread(Toward::Nearest),
            Some(Cmd::PinUp | Cmd::PinDown) => {
                if let Some(mid) = selected {
                    self.move_pin(&mid, if cmd == Some(Cmd::PinUp) { -1 } else { 1 });
                }
            }
            _ => {}
        }
    }

    fn compose_key(&mut self, cmd: Option<keymap::Cmd>, k: &KeyEvent) {
        use keymap::Cmd;
        let width = self.input_width();
        match cmd {
            // A pasted line break is not a request to send half of the paste.
            Some(Cmd::Confirm) if self.pasting => {
                self.input.insert('\n');
                self.status = format!(
                    "pasted text keeps its line breaks — {} it",
                    keymap::with_keys(keymap::Ctx::Compose, Cmd::Confirm, "sends")
                );
            }
            Some(Cmd::Confirm) => self.submit(),
            Some(Cmd::NewLine) => self.input.insert('\n'),
            Some(Cmd::Back) if self.replying.take().is_some() => {
                self.status = "reply cancelled".into();
            }
            Some(Cmd::Back | Cmd::SwitchFocusBack) => self.focus = Focus::Chats,
            Some(Cmd::SwitchFocus) => self.focus_messages(Focus::Chats),
            Some(Cmd::Up) if self.input.move_row(-1, width) => {}
            Some(Cmd::Down) => {
                self.input.move_row(1, width);
            }
            Some(Cmd::Up) => self.select_msg(self.open_messages().len().checked_sub(1)),
            Some(Cmd::PageUp) => self.scroll_by(10),
            Some(Cmd::PageDown) => self.scroll_by(-10),
            cmd => {
                // Only ← past the start leaves; Home, Backspace or Delete there stay in the line.
                if self.input.edit(cmd, k) == Edit::MovedHitLeft && cmd == Some(Cmd::CursorLeft) {
                    self.focus = Focus::Chats;
                }
            }
        }
    }

    /// Tab's stop between the message line and the chat list: the newest
    /// message selected, or the next stop (`otherwise`) when there is none.
    fn focus_messages(&mut self, otherwise: Focus) {
        match self.open_messages().len().checked_sub(1) {
            Some(newest) => self.select_msg(Some(newest)),
            None => self.focus = otherwise,
        }
    }

    /// Text columns of the composer as last drawn (0 before the first frame: no wrapping).
    fn input_width(&self) -> usize {
        if self.hit.input.width == 0 {
            return 0;
        }
        composer_text_w(self.hit.input.width)
    }

    fn messages_key(&mut self, cmd: Option<keymap::Cmd>, k: &KeyEvent) {
        use keymap::Cmd;
        match cmd {
            Some(Cmd::Up) => {
                if self.sel == Some(0) {
                    self.load_older();
                }
                self.select_msg(Some(self.sel.map_or(0, |i| i.saturating_sub(1))));
            }
            Some(Cmd::Down) => {
                let n = self.open_messages().len();
                match self.sel {
                    Some(i) if i + 1 < n => self.select_msg(Some(i + 1)),
                    _ => self.focus = Focus::Input,
                }
            }
            Some(Cmd::Left | Cmd::SwitchFocus) => self.focus = Focus::Chats,
            Some(Cmd::Right | Cmd::Back | Cmd::SwitchFocusBack) => self.focus = Focus::Input,
            Some(Cmd::PageUp) => self.scroll_by(10),
            Some(Cmd::PageDown) => self.scroll_by(-10),
            Some(Cmd::Home) => self.select_msg((!self.open_messages().is_empty()).then_some(0)),
            Some(Cmd::End) => self.select_msg(self.open_messages().len().checked_sub(1)),
            Some(Cmd::Confirm) if self.selected_msg().is_some_and(UiMsg::plays) => self.play_selected(),
            Some(Cmd::Confirm) => {
                let media = self.selected_msg().is_some_and(|m| m.media_kind().is_some());
                if media || !self.open_selected_link() {
                    self.open_viewer();
                }
            }
            Some(Cmd::Reply) => self.start_reply(),
            Some(Cmd::Menu) => self.message_menu(),
            Some(Cmd::React) => {
                if let Some(id) = self
                    .selected_msg()
                    .filter(|m| !m.id.is_empty())
                    .map(|m| m.id.clone())
                {
                    self.run_action(Action::ReactMenu(id));
                }
            }
            Some(Cmd::Unsend) => match self.selected_msg() {
                Some(m) if self.can_unsend(m) => {
                    let id = m.id.clone();
                    self.run_action(Action::ConfirmUnsend(id));
                }
                Some(_) => self.status = "you can only unsend your own messages".into(),
                None => {}
            },
            Some(Cmd::Profile) => {
                if let Some(from) = self.selected_msg().map(|m| m.from.clone()) {
                    self.open_profile(from);
                }
            }
            Some(Cmd::Save) => self.act_on_selected(After::Save),
            Some(Cmd::OpenExternal) => self.act_on_selected(After::Open),
            Some(Cmd::Copy) => self.copy_selected(),
            Some(Cmd::FindInChat) => {
                if let Some(chat) = self.open.clone() {
                    self.open_find(chat);
                }
            }
            None => {
                if let Some(c) = typed_char(k) {
                    self.focus = Focus::Input;
                    self.input.insert(c);
                }
            }
            _ => {}
        }
    }

    /// Bracketed paste: into the search field or an overlay's text field; a
    /// file path in a chat offers to send the file; other text is typed.
    pub fn on_paste(&mut self, text: &str) {
        self.expire_status();
        self.handle_paste(text);
        self.settle_modal();
    }

    fn handle_paste(&mut self, text: &str) {
        if self.modal.is_some() {
            return self.modal_paste(text);
        }
        // The profile page and the viewer have no text field.
        if !self.profile.is_empty() || self.viewer.is_some() {
            return;
        }
        // One line: newlines would send nothing useful.
        let line = text.trim_end_matches(['\r', '\n']).replace(['\r', '\n'], " ");
        if self.searching && self.focus == Focus::Chats {
            let selected = self.selected_mid();
            self.chat_query.insert_str(&line);
            return self.chat_query_changed(selected);
        }
        if self.open.is_some()
            && self.focus != Focus::Chats
            && let Some(path) = attach::pasted_path(text)
        {
            return self.open_attach(Some(path));
        }
        if self.open.is_some() {
            // The message line keeps line breaks; nothing is sent until Enter.
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            let text = text.trim_end_matches('\n');
            self.focus = Focus::Input;
            self.input.insert_str(text);
            let lines = text.lines().count();
            if lines > 1 {
                self.status = format!(
                    "pasted {lines} lines — {} them as one message",
                    keymap::with_keys(keymap::Ctx::Compose, keymap::Cmd::Confirm, "sends")
                );
            }
        }
    }

    pub fn on_mouse(&mut self, m: MouseEvent) {
        if matches!(
            m.kind,
            MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            self.expire_status();
        }
        self.handle_mouse(m);
        self.settle_modal();
    }

    fn handle_mouse(&mut self, m: MouseEvent) {
        let at = Position::new(m.column, m.row);
        if self.modal.is_some() {
            return self.modal_mouse(m);
        }
        if !self.profile.is_empty() {
            return self.profile_mouse(m);
        }
        if let MouseEventKind::Down(MouseButton::Left) = m.kind
            && let Some(url) = self
                .hit
                .links
                .iter()
                .find(|(r, _)| r.contains(at))
                .map(|l| l.1.clone())
        {
            return self.open_link(&url);
        }
        if let Some(area) = self.hit.viewer {
            match m.kind {
                MouseEventKind::ScrollUp => self.step_media(false),
                MouseEventKind::ScrollDown => self.step_media(true),
                MouseEventKind::Down(MouseButton::Right) => self.close_viewer(),
                MouseEventKind::Down(MouseButton::Left) if !area.contains(at) => self.close_viewer(),
                _ => {}
            }
            return;
        }
        let in_chats = self.hit.chats.contains(at);
        let in_conv = self.hit.conv.contains(at);
        match m.kind {
            MouseEventKind::ScrollUp if in_chats => self.move_chat_sel(-1),
            MouseEventKind::ScrollDown if in_chats => self.move_chat_sel(1),
            MouseEventKind::ScrollUp if in_conv => self.scroll_by(3),
            MouseEventKind::ScrollDown if in_conv => self.scroll_by(-3),
            MouseEventKind::Down(MouseButton::Left)
                if self.hit.unread_above.is_some_and(|r| r.contains(at)) =>
            {
                self.focus = Focus::Chats;
                self.jump_to_unread(Toward::Above);
            }
            MouseEventKind::Down(MouseButton::Left)
                if self.hit.unread_below.is_some_and(|r| r.contains(at)) =>
            {
                self.focus = Focus::Chats;
                self.jump_to_unread(Toward::Below);
            }
            MouseEventKind::Down(MouseButton::Left) if in_chats => {
                let i = self.list.offset() + ((m.row - self.hit.chats.y) / CHAT_ROW_H) as usize;
                if let Some(mid) = self.list_rows().get(i).map(|r| self.row_mid(r).to_owned()) {
                    self.list.select(Some(i));
                    self.enter_chat(mid);
                }
            }
            MouseEventKind::Down(MouseButton::Left)
                if self.hit.conv_title.contains(at) && self.open.is_some() =>
            {
                let mid = self.open.clone().unwrap_or_default();
                self.open_profile(mid);
            }
            MouseEventKind::Down(MouseButton::Left)
                if in_conv
                    && let Some(from) = self
                        .hit
                        .heads
                        .iter()
                        .find(|(y, _)| *y == m.row)
                        .map(|h| h.1.clone()) =>
            {
                self.open_profile(from);
            }
            MouseEventKind::Down(MouseButton::Left)
                if in_conv
                    && let Some(id) = self
                        .hit
                        .reactions
                        .iter()
                        .find(|(y, _)| *y == m.row)
                        .map(|(_, id)| id.clone()) =>
            {
                self.run_action(Action::Reactions(id));
            }
            MouseEventKind::Down(MouseButton::Left) if in_conv => {
                let hit = self
                    .hit
                    .msgs
                    .iter()
                    .find(|(y0, y1, _)| (*y0..*y1).contains(&m.row))
                    .map(|h| h.2);
                if let Some(i) = hit {
                    self.select_msg(Some(i));
                    if self.selected_msg().is_some_and(UiMsg::plays) {
                        self.play_selected();
                    } else if self.selected_msg().is_some_and(|m| m.media_kind().is_some()) {
                        self.open_viewer();
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left) if self.hit.input.contains(at) && self.open.is_some() => {
                self.focus = Focus::Input;
            }
            _ => {}
        }
        self.left_search();
    }

    pub fn key_context(&self) -> keymap::Ctx {
        use keymap::Ctx;
        if let Some(modal) = &self.modal {
            return match modal {
                Modal::Menu(_) => Ctx::Menu,
                Modal::Confirm(_) => Ctx::Confirm,
                Modal::Reactions { .. } | Modal::ReadBy { .. } => Ctx::Info,
                Modal::Help { .. } => Ctx::Help,
                Modal::Form(_) => Ctx::Form,
                Modal::Pick(_) => Ctx::Pick,
                Modal::Attach(a) if a.chosen.is_some() => Ctx::AttachSend,
                Modal::Attach(a) if a.filter.is_empty() => Ctx::AttachBrowse,
                Modal::Attach(_) => Ctx::AttachFilter,
                Modal::Stickers(s) => s.ctx(),
                Modal::Settings(_) => Ctx::Settings,
                Modal::Plugins(_) => Ctx::Plugins,
                Modal::PluginView(_) => Ctx::PluginView,
                Modal::Shortcuts(_) => Ctx::Keys,
                Modal::Find(_) => Ctx::Find,
            };
        }
        if !self.profile.is_empty() {
            return Ctx::Profile;
        }
        if self.viewer.is_some() {
            return Ctx::Viewer;
        }
        match self.focus {
            Focus::Chats if self.searching => Ctx::ChatSearch,
            Focus::Chats => Ctx::ChatList,
            Focus::Input => Ctx::Compose,
            Focus::Messages => Ctx::Messages,
        }
    }

    /// Whether `cmd` can do something right now; hints leave out what cannot.
    /// (The keys still answer, with a word on why nothing happened.)
    pub fn available(&self, cmd: keymap::Cmd) -> bool {
        use keymap::Cmd;
        let chat = self.list.selected().and_then(|i| self.chat_at(i));
        let msg = self.selected_msg();
        let real_msg = msg.filter(|m| !m.id.is_empty());
        match cmd {
            Cmd::ComposeMenu | Cmd::ChatMenu | Cmd::ChatProfile => self.open.is_some(),
            Cmd::Confirm if self.focus == Focus::Chats && self.modal.is_none() => {
                self.selected_mid().is_some()
            }
            Cmd::Menu | Cmd::Profile if self.focus == Focus::Chats => chat.is_some(),
            Cmd::PinUp | Cmd::PinDown => chat.is_some_and(|c| self.is_pinned(&c.mid)),
            Cmd::NextUnread => {
                let selected = self.list.selected();
                self.unread_rows().into_iter().any(|k| Some(k) != selected)
            }
            Cmd::Menu | Cmd::Reply | Cmd::React => real_msg.is_some(),
            Cmd::Profile => msg.is_some(),
            Cmd::Unsend => msg.is_some_and(|m| self.can_unsend(m)),
            Cmd::Save | Cmd::OpenExternal => msg.is_some_and(|m| m.media_kind().is_some()),
            Cmd::Copy => msg.is_some_and(UiMsg::copyable),
            Cmd::FindInChat => self.open.is_some(),
            Cmd::OpenLink => msg.is_some_and(|m| !self.links_of(m).is_empty()),
            Cmd::PlayPause => self.viewer_plays() || self.viewer_animates(),
            Cmd::CurrentLocation => {
                matches!(&self.modal, Some(Modal::Form(form)) if form.kind == modal::FormKind::Location)
            }
            Cmd::ResetKey => matches!(
                &self.modal,
                Some(Modal::Shortcuts(p)) if p.selected().is_some_and(|(t, c)| self.keys.is_custom(t, c))
            ),
            Cmd::AsFile | Cmd::OriginalQuality => match &self.modal {
                Some(Modal::Attach(a)) => {
                    !a.cover
                        && (cmd == Cmd::AsFile
                            || a.chosen
                                .as_ref()
                                .is_some_and(|c| c.kind == rune::MediaKind::Image))
                }
                _ => false,
            },
            _ => true,
        }
    }

    /// The status-line hint for what has the keys now.
    pub fn hint(&self) -> String {
        let ctx = self.key_context();
        let held = keymap::held();
        // Holding Alt also shows the plugins' Alt keys where they answer (see `on_key`).
        if held == KeyModifiers::ALT && plugin_keys_answer(ctx) {
            let mut entries = keymap::held_entries(ctx, held, |cmd| self.available(cmd));
            entries.extend(
                self.plugins
                    .keys_help()
                    .into_iter()
                    .map(|(k, h)| format!("{k} {h}")),
            );
            return keymap::held_text(held, entries);
        }
        keymap::hint(ctx, |cmd| self.available(cmd))
    }

    pub fn open_help(&mut self, ctx: keymap::Ctx) {
        let under = self.modal.take().map(Box::new);
        self.modal = Some(Modal::Help {
            ctx,
            under,
            scroll: 0,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use rune::MediaKind;

    /// A lone modifier as the full keyboard protocol reports it.
    fn modifier(a: &mut App, m: crossterm::event::ModifierKeyCode, held: KeyModifiers, kind: KeyEventKind) {
        a.on_key(KeyEvent::new_with_kind(KeyCode::Modifier(m), held, kind));
    }

    #[test]
    fn a_shift_enter_is_remembered_for_the_terminal() {
        let mut a = unread_app(Some("1"), 2);
        a.focus = Focus::Input;
        keymap::set_shift_enter(false);
        assert!(keymap::hint(keymap::Ctx::Compose, |_| true).contains("Ctrl-j new line"));
        type_text(&mut a, "a");
        key_with_modifiers(&mut a, KeyCode::Enter, KeyModifiers::SHIFT);
        type_text(&mut a, "b");
        assert_eq!(a.input.as_str(), "a\nb");
        assert!(keymap::hint(keymap::Ctx::Compose, |_| true).contains("Shift-Enter new line"));
        assert_eq!(a.store.get(&shift_enter_key()).unwrap().as_deref(), Some("1"));
        keymap::set_shift_enter(false);
    }

    #[test]
    fn help_says_when_held_modifiers_cannot_be_shown() {
        let a = unread_app(Some("1"), 2);
        let has_note = |a: &App| {
            a.help_lines(keymap::Ctx::Compose, None)
                .iter()
                .any(|(_, d)| d.contains("no kitty keyboard protocol"))
        };
        assert!(!has_note(&a), "the terminal reports them");
        keymap::set_lone_modifiers(false);
        let without = has_note(&a);
        keymap::set_lone_modifiers(true);
        assert!(without);
    }

    #[test]
    fn compose_types_shortcut_characters_verbatim() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.focus = Focus::Input;
        for c in "?mjkq".chars() {
            key(&mut a, KeyCode::Char(c));
        }
        assert_eq!(a.input, "?mjkq");
    }

    fn pending_location_form(request: u64) -> modal::Form {
        modal::Form {
            title: " Send a location ".into(),
            kind: modal::FormKind::Location,
            fields: [
                ("Title", ""),
                ("Address", ""),
                ("Latitude", "1"),
                ("Longitude", "2"),
            ]
            .into_iter()
            .map(|(label, value)| modal::Field {
                label: label.into(),
                value: value.into(),
                hint: "".into(),
            })
            .collect(),
            sel: 2,
            error: None,
            location_request: Some(modal::LocationRequest {
                id: request,
                coordinate_edit_revision: 0,
            }),
            coordinate_edit_revision: 0,
            geocode: modal::Geocode::default(),
        }
    }

    #[test]
    fn current_location_fills_editable_coordinates_in_the_open_form() {
        let mut a = app();
        a.modal = Some(Modal::Form(pending_location_form(4)));

        a.handle_event(AppEvent::CurrentLocation(
            4,
            Ok(location::Coordinates {
                latitude: 13.7466,
                longitude: 100.5347,
            }),
        ));

        let Some(Modal::Form(form)) = &a.modal else {
            panic!("location form stays open")
        };
        assert_eq!(form.fields[2].value.as_str(), "13.7466");
        assert_eq!(form.fields[3].value.as_str(), "100.5347");
        assert!(form.location_request.is_none());
        assert!(form.error.is_none());
        a.modal_key(KeyEvent::new(KeyCode::Char('5'), KeyModifiers::NONE));
        let Some(Modal::Form(form)) = &a.modal else {
            panic!("location form stays open")
        };
        assert_eq!(form.fields[2].value.as_str(), "13.74665");
    }

    fn location_form(a: &App) -> &modal::Form {
        match &a.modal {
            Some(Modal::Form(form)) => form,
            _ => panic!("location form stays open"),
        }
    }

    #[test]
    fn address_lookup_is_off_until_turned_on() {
        let mut a = app();
        assert!(!a.prefs.lookup_addresses);
        a.modal = Some(Modal::Form(pending_location_form(1)));
        a.modal_key(KeyEvent::new(KeyCode::Char('5'), KeyModifiers::NONE));
        assert_eq!(
            location_form(&a).geocode.pending,
            None,
            "no coordinates leave unasked"
        );
    }

    #[test]
    fn address_lookup_never_replaces_a_typed_address() {
        let mut a = app();
        a.prefs.lookup_addresses = true;
        a.modal = Some(Modal::Form(pending_location_form(1)));
        a.modal_key(KeyEvent::new(KeyCode::Char('5'), KeyModifiers::NONE));
        let first = location_form(&a).geocode.pending.expect("lookup started");
        assert_eq!((first.lat, first.lon), (15.0, 2.0));
        // A result fills an empty address field.
        a.handle_event(AppEvent::Geocoded(first.id, Some("Old Town".into())));
        assert_eq!(location_form(&a).fields[1].value.as_str(), "Old Town");

        // New coordinates: their lookup replaces the address it filled …
        a.modal_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        let second = location_form(&a).geocode.pending.unwrap();
        assert_eq!((second.lat, second.lon), (1.0, 2.0));
        a.handle_event(AppEvent::Geocoded(second.id, Some("New Town".into())));
        assert_eq!(location_form(&a).fields[1].value.as_str(), "New Town");

        // … but never one the user typed while it ran.
        a.modal_key(KeyEvent::new(KeyCode::Char('7'), KeyModifiers::NONE));
        let third = location_form(&a).geocode.pending.unwrap();
        a.modal_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        a.modal_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        a.handle_event(AppEvent::Geocoded(third.id, Some("Elsewhere".into())));
        assert_eq!(location_form(&a).fields[1].value.as_str(), "New Town!");
    }

    #[test]
    fn coordinates_changed_during_a_lookup_get_their_own() {
        let mut a = app();
        a.prefs.lookup_addresses = true;
        a.modal = Some(Modal::Form(pending_location_form(1)));
        a.modal_key(KeyEvent::new(KeyCode::Char('5'), KeyModifiers::NONE));
        let first = location_form(&a).geocode.pending.unwrap();
        // Typed while the first one runs: no second request yet.
        a.modal_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(location_form(&a).geocode.pending, Some(first));
        // The first one's end starts the lookup of what the fields hold now;
        // a failed lookup leaves the address alone.
        a.handle_event(AppEvent::Geocoded(first.id, None));
        let next = location_form(&a).geocode.pending.expect("follow-up lookup");
        assert_ne!(next.id, first.id);
        assert_eq!((next.lat, next.lon), (1.0, 2.0));
        assert_eq!(location_form(&a).fields[1].value.as_str(), "");
        // A stale answer is ignored.
        a.handle_event(AppEvent::Geocoded(first.id, Some("stale".into())));
        assert_eq!(location_form(&a).fields[1].value.as_str(), "");
    }

    #[test]
    fn current_location_does_not_replace_coordinates_edited_while_pending() {
        let mut a = app();
        a.modal = Some(Modal::Form(pending_location_form(5)));
        a.modal_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        a.modal_paste("4");
        assert!(matches!(
            &a.modal,
            Some(Modal::Form(form)) if form.coordinate_edit_revision == 2
        ));

        a.handle_event(AppEvent::CurrentLocation(
            5,
            Ok(location::Coordinates {
                latitude: 13.7466,
                longitude: 100.5347,
            }),
        ));

        let Some(Modal::Form(form)) = &a.modal else {
            panic!("location form stays open")
        };
        assert_eq!(form.fields[2].value.as_str(), "134");
        assert_eq!(form.fields[3].value.as_str(), "2");
        assert!(form.location_request.is_none());
        assert!(a.status.contains("kept your coordinate edits"));
    }

    #[test]
    fn denied_and_stale_location_results_leave_the_form_usable() {
        let mut a = app();
        a.modal = Some(Modal::Form(pending_location_form(6)));

        a.handle_event(AppEvent::CurrentLocation(
            7,
            Err(location::LocationError::PermissionDenied),
        ));
        assert!(matches!(
            &a.modal,
            Some(Modal::Form(form)) if form.location_request.is_some() && form.error.is_none()
        ));

        a.handle_event(AppEvent::CurrentLocation(
            6,
            Err(location::LocationError::PermissionDenied),
        ));
        let Some(Modal::Form(form)) = &a.modal else {
            panic!("location form stays open")
        };
        assert_eq!(form.fields[2].value.as_str(), "1");
        assert_eq!(form.fields[3].value.as_str(), "2");
        assert!(form.location_request.is_none());
        assert!(form.error.as_deref().unwrap().contains("denied"));

        a.modal = None;
        a.handle_event(AppEvent::CurrentLocation(
            6,
            Ok(location::Coordinates {
                latitude: 13.0,
                longitude: 100.0,
            }),
        ));
        assert!(a.modal.is_none());
    }

    #[test]
    fn invalid_current_location_result_does_not_replace_manual_values() {
        let mut a = app();
        a.modal = Some(Modal::Form(pending_location_form(9)));

        a.handle_event(AppEvent::CurrentLocation(
            9,
            Ok(location::Coordinates {
                latitude: f64::NAN,
                longitude: 100.0,
            }),
        ));

        let Some(Modal::Form(form)) = &a.modal else {
            panic!("location form stays open")
        };
        assert_eq!(form.fields[2].value.as_str(), "1");
        assert_eq!(form.fields[3].value.as_str(), "2");
        assert!(form.error.as_deref().unwrap().contains("invalid coordinates"));
    }

    #[test]
    fn current_location_shortcut_is_available_only_in_location_form() {
        let mut a = app();
        assert!(!a.available(keymap::Cmd::CurrentLocation));
        a.modal = Some(Modal::Form(pending_location_form(8)));
        assert!(a.available(keymap::Cmd::CurrentLocation));
        assert_eq!(
            keymap::resolve(
                keymap::Ctx::Form,
                &KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL)
            ),
            Some(keymap::Cmd::CurrentLocation)
        );
    }

    #[test]
    fn help_opens_from_chat_list_and_f1_works_while_typing() {
        let mut a = app();
        key(&mut a, KeyCode::Char('?'));
        assert!(matches!(
            a.modal,
            Some(Modal::Help {
                ctx: keymap::Ctx::ChatList,
                under: None,
                ..
            })
        ));
        key(&mut a, KeyCode::Esc);
        assert!(a.modal.is_none());

        a.open = Some("Ua".into());
        a.focus = Focus::Input;
        a.input = "draft ?".into();
        key(&mut a, KeyCode::F(1));
        assert!(matches!(
            a.modal,
            Some(Modal::Help {
                ctx: keymap::Ctx::Compose,
                under: None,
                ..
            })
        ));
        assert_eq!(a.input, "draft ?");
        key(&mut a, KeyCode::F(1));
        assert!(a.modal.is_none());
    }

    #[test]
    fn help_restores_the_menu_and_its_selection() {
        let mut a = app();
        a.chat_menu("Ua");
        let Some(Modal::Menu(menu)) = a.modal.as_mut() else {
            panic!("chat menu")
        };
        menu.sel = 1;

        key(&mut a, KeyCode::Char('?'));
        let Some(Modal::Help { ctx, under, .. }) = &a.modal else {
            panic!("contextual help")
        };
        assert_eq!(*ctx, keymap::Ctx::Menu);
        let Some(Modal::Menu(menu)) = under.as_deref() else {
            panic!("menu retained below help")
        };
        assert_eq!(menu.sel, 1);

        key(&mut a, KeyCode::Esc);
        let Some(Modal::Menu(menu)) = &a.modal else {
            panic!("menu restored")
        };
        assert_eq!(menu.sel, 1);
    }

    #[test]
    fn help_closes_with_enter_question_mark_and_f1() {
        for close in [KeyCode::Enter, KeyCode::Char('?'), KeyCode::F(1)] {
            let mut a = app();
            key(&mut a, KeyCode::Char('?'));
            key(&mut a, close);
            assert!(a.modal.is_none(), "help did not close with {close:?}");
        }
    }

    #[test]
    fn help_scrolls_with_arrows_pages_and_home_end() {
        let mut a = app();
        a.open_help(keymap::Ctx::Messages);
        key(&mut a, KeyCode::Down);
        assert!(matches!(a.modal, Some(Modal::Help { scroll: 1, .. })));
        key(&mut a, KeyCode::PageDown);
        assert!(matches!(a.modal, Some(Modal::Help { scroll: 11, .. })));
        key(&mut a, KeyCode::Home);
        assert!(matches!(a.modal, Some(Modal::Help { scroll: 0, .. })));
        key(&mut a, KeyCode::End);
        assert!(matches!(a.modal, Some(Modal::Help { scroll, .. }) if scroll > 0));
    }

    #[test]
    fn ctrl_c_quits_even_with_an_overlay_open() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.modal = Some(Modal::Form(modal::Form {
            title: " Test ".into(),
            kind: modal::FormKind::DisplayName,
            fields: vec![modal::Field {
                label: "Name".into(),
                value: TextInput::default(),
                hint: "".into(),
            }],
            sel: 0,
            error: None,
            location_request: None,
            coordinate_edit_revision: 0,
            geocode: modal::Geocode::default(),
        }));
        key_with_modifiers(&mut a, KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(a.quit);
    }

    #[test]
    fn m_opens_the_menu_for_the_selected_chat_message_and_viewer_message() {
        let mut a = app();
        a.list.select(Some(0));
        key(&mut a, KeyCode::Char('m'));
        assert!(matches!(a.modal, Some(Modal::Menu(_))));

        a.modal = None;
        a.open = Some("Ua".into());
        a.focus = Focus::Messages;
        a.sel = Some(0);
        key(&mut a, KeyCode::Char('m'));
        assert!(matches!(a.modal, Some(Modal::Menu(_))));

        a.modal = None;
        a.viewer = Some("00".into());
        key(&mut a, KeyCode::Char('m'));
        assert!(matches!(a.modal, Some(Modal::Menu(_))));
    }

    #[test]
    fn account_manager_switches_adds_and_removes_inactive_accounts() {
        let root = std::env::temp_dir().join(format!("rune-account-menu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let active = root.join("Alice~U1");
        let other = root.join("Bob~U2");
        std::fs::create_dir_all(&active).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(active.join("session.json"), "{}").unwrap();
        std::fs::write(other.join("session.json"), "{}").unwrap();

        let mut a = app();
        a.accounts_dir = Some(root.clone());
        a.session_path = Some(active.join("session.json"));
        a.run_action(Action::Accounts);
        let Some(Modal::Menu(menu)) = &a.modal else {
            panic!("account manager menu")
        };
        assert!(menu.items.iter().any(|(label, _)| label.contains("Alice")));
        assert!(menu.items.iter().any(|(label, _)| label.contains("Bob")));
        a.run_action(Action::SwitchAccount(other.join("session.json")));
        assert!(a.quit);
        assert_eq!(a.next_session, Some(other.join("session.json")));

        let mut a = app();
        a.accounts_dir = Some(root.clone());
        a.session_path = Some(active.join("session.json"));
        a.run_action(Action::ConfirmDeleteAccount(other.join("session.json")));
        assert!(matches!(a.modal, Some(Modal::Confirm(_))));
        a.run_action(Action::DeleteAccount(other.join("session.json")));
        assert!(!other.exists());
        assert!(active.join("session.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plain_q_does_not_quit_or_close_the_viewer() {
        let mut a = app();
        key(&mut a, KeyCode::Char('q'));
        assert!(!a.quit);

        a.open = Some("Ua".into());
        a.focus = Focus::Messages;
        a.sel = Some(0);
        a.viewer = Some("00".into());
        key(&mut a, KeyCode::Char('q'));
        assert_eq!(a.viewer.as_deref(), Some("00"));
        assert!(!a.quit);
    }

    #[test]
    fn enter_forward_esc_back() {
        let mut a = app();
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Enter);
        assert_eq!((a.open.as_deref(), a.focus), (Some("Ua"), Focus::Input));
        key(&mut a, KeyCode::Up);
        assert_eq!((a.focus, a.sel), (Focus::Messages, Some(2)));
        key(&mut a, KeyCode::Up);
        assert_eq!(a.sel, Some(1));
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Down);
        assert_eq!(a.focus, Focus::Input, "↓ past the newest returns to typing");
        key(&mut a, KeyCode::Up);
        key(&mut a, KeyCode::Char('z'));
        assert_eq!(
            (a.focus, a.input.as_str()),
            (Focus::Input, "z"),
            "typing leaves the list"
        );
        key(&mut a, KeyCode::Esc);
        assert_eq!(a.focus, Focus::Chats);
        key(&mut a, KeyCode::Tab);
        assert_eq!(a.focus, Focus::Input);
    }

    #[tokio::test]
    async fn mouse_clicks_and_wheel() {
        let mut a = app();
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|f| a.draw(f)).unwrap();
        // Second chat: rows 0-2 are the first chat, 3-5 the second.
        let r = a.hit.chats;
        click(&mut a, r.x + 2, r.y + CHAT_ROW_H);
        assert_eq!(a.open.as_deref(), Some("Ub"));
        term.draw(|f| a.draw(f)).unwrap();
        let (y0, _, i) = a.hit.msgs[0];
        let r = a.hit.conv;
        // Our own messages have no name row: the first row is the text.
        click(&mut a, r.x + 3, y0);
        assert_eq!((a.focus, a.sel), (Focus::Messages, Some(i)));
        let r = a.hit.input;
        click(&mut a, r.x + 3, r.y + 1);
        assert_eq!(a.focus, Focus::Input);
        a.on_mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: a.hit.conv.x + 1,
            row: a.hit.conv.y,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(a.scroll, 3);
    }

    #[tokio::test]
    async fn message_keys_and_pasted_files() {
        let mut a = app();
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Enter); // open "Ua"
        key(&mut a, KeyCode::Up); // select our message m2
        key(&mut a, KeyCode::Char('e'));
        let Some(Modal::Menu(m)) = &a.modal else {
            panic!("reaction menu")
        };
        assert_eq!(m.items.len(), 7, "six reactions and the LINE emoji picker");
        key(&mut a, KeyCode::Char('2')); // ❤️
        assert!(a.modal.is_none());
        assert_eq!(
            a.open_messages()[2].reactions[0].kind,
            ReactionKind::Predefined(3)
        );
        key(&mut a, KeyCode::Char('x'));
        assert!(
            matches!(a.modal, Some(Modal::Confirm { .. })),
            "unsend asks first"
        );
        key(&mut a, KeyCode::Esc);

        let dir = std::env::temp_dir().join(format!("rune-paste-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("photo.png");
        std::fs::write(&file, b"png").unwrap();
        a.focus = Focus::Input;
        a.on_paste(&format!("'{}'", file.display()));
        let Some(Modal::Attach(at)) = &a.modal else {
            panic!("attach dialog")
        };
        assert_eq!(at.chosen.as_ref().map(|c| c.path.clone()), Some(file.clone()));
        key(&mut a, KeyCode::Char('o'));
        let Some(Modal::Attach(at)) = &a.modal else {
            panic!("attach dialog remains open")
        };
        assert!(at.chosen.as_ref().is_some_and(|c| c.original));
        key(&mut a, KeyCode::Char('f'));
        let Some(Modal::Attach(at)) = &a.modal else {
            panic!("attach dialog remains open")
        };
        assert!(at.chosen.as_ref().is_some_and(|c| c.kind == MediaKind::File));
        key(&mut a, KeyCode::Char('f'));
        let Some(Modal::Attach(at)) = &a.modal else {
            panic!("attach dialog remains open")
        };
        assert!(at.chosen.as_ref().is_some_and(|c| c.kind == MediaKind::Image));
        a.modal = None;
        a.on_paste("just text");
        assert_eq!(a.input, "just text");
        std::fs::remove_dir_all(&dir).unwrap();

        // Unknown commands are not sent by accident; "//" escapes.
        a.input = "/nope".into();
        a.submit();
        assert!(a.status.contains("unknown command"));
        assert_eq!(a.input, "/nope");
    }

    #[tokio::test]
    async fn holding_a_modifier_shows_what_it_reaches() {
        use crossterm::event::ModifierKeyCode as M;
        let dir = plugins::tests::TempDir::new("held");
        plugins::tests::snippets(&dir.0);
        let mut a = plugin_app(&dir.0);
        enable_now(&mut a, "snippets");
        a.open_chat("Ua".into());
        a.focus = Focus::Input;
        let plain = a.hint();

        modifier(&mut a, M::LeftControl, KeyModifiers::CONTROL, KeyEventKind::Press);
        let ctrl = a.hint();
        assert!(
            ctrl.split(keymap::HINT_SEP).all(|e| e.starts_with("Ctrl-")),
            "{ctrl}"
        );
        assert!(screen(&mut a).contains(&ctrl[..ctrl.find(keymap::HINT_SEP).unwrap_or(ctrl.len())]));
        // Nothing was typed, and the release brings the usual hint back.
        assert!(a.input.as_str().is_empty());
        modifier(
            &mut a,
            M::LeftControl,
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        );
        assert_eq!(a.hint(), plain);

        // Alt also reaches the plugins' keys.
        modifier(&mut a, M::LeftAlt, KeyModifiers::ALT, KeyEventKind::Press);
        assert!(a.hint().contains("Alt-s"), "{}", a.hint());
        assert!(!a.hint().contains("Ctrl-"), "{}", a.hint());
        // Losing focus forgets it (the release goes to another window).
        a.on_focus(false);
        assert_eq!(a.hint(), plain);
        a.on_focus(true);

        // Shift too, and it stays held while a capital is typed (crossterm
        // reports `A` without the Shift flag).
        modifier(&mut a, M::LeftShift, KeyModifiers::SHIFT, KeyEventKind::Press);
        let shift = a.hint();
        assert!(shift.contains("Shift-Enter"), "{shift}");
        key(&mut a, KeyCode::Char('A'));
        assert_eq!(a.input.as_str(), "A");
        assert_eq!(a.hint(), shift);
        // Both Shift keys: letting go of one leaves Shift held.
        modifier(&mut a, M::RightShift, KeyModifiers::SHIFT, KeyEventKind::Press);
        modifier(&mut a, M::LeftShift, KeyModifiers::SHIFT, KeyEventKind::Release);
        assert_eq!(a.hint(), shift);
        // While held, the status line lists only what the modifier reaches.
        let s: Vec<char> = screen(&mut a).chars().collect();
        let last: String = s[s.len() - 100..].iter().collect();
        assert!(last.starts_with("Shift-"), "{last}");
        modifier(&mut a, M::RightShift, KeyModifiers::SHIFT, KeyEventKind::Release);
        assert_eq!(a.hint(), plain);
    }

    #[tokio::test]
    async fn held_hints_never_stick() {
        use crossterm::event::{KeyEventState, ModifierKeyCode as M};
        let mut a = app();
        a.open_chat("Ua".into());
        a.focus = Focus::Input;
        let plain = a.hint();

        // A terminal that reports no modifier keys on their own: a chord
        // alone never switches the hints.
        key_with_modifiers(&mut a, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(a.hint(), plain);

        // A release that never came: the next key without Ctrl says it is up.
        modifier(&mut a, M::LeftControl, KeyModifiers::CONTROL, KeyEventKind::Press);
        assert_ne!(a.hint(), plain);
        key(&mut a, KeyCode::Char('a'));
        assert_eq!(a.hint(), plain);
        assert_eq!(a.input.as_str(), "a");

        // Caps Lock capitalizes, and Shift undoes it.
        let caps = |c| {
            KeyEvent::new_with_kind_and_state(
                KeyCode::Char(c),
                KeyModifiers::NONE,
                KeyEventKind::Press,
                KeyEventState::CAPS_LOCK,
            )
        };
        a.on_key(caps('b'));
        modifier(&mut a, M::LeftShift, KeyModifiers::SHIFT, KeyEventKind::Press);
        a.on_key(caps('C'));
        modifier(&mut a, M::LeftShift, KeyModifiers::SHIFT, KeyEventKind::Release);
        a.on_key(caps('1'));
        assert_eq!(a.input.as_str(), "aBc1");
    }

    #[test]
    fn home_and_end_jump_to_the_first_and_last_chat_and_message() {
        let mut a = app();
        a.focus = Focus::Chats;
        key(&mut a, KeyCode::End);
        assert_eq!(a.list.selected(), Some(1));
        key(&mut a, KeyCode::Home);
        assert_eq!(a.list.selected(), Some(0));
        a.open = Some("Ua".into());
        a.focus = Focus::Messages;
        a.sel = Some(1);
        key(&mut a, KeyCode::Home);
        assert_eq!((a.sel, a.focus), (Some(0), Focus::Messages));
        key(&mut a, KeyCode::End);
        assert_eq!((a.sel, a.focus), (Some(2), Focus::Messages));
    }

    #[test]
    fn the_message_line_deletes_by_word() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.focus = Focus::Input;
        type_text(&mut a, "hello big world");
        key_with_modifiers(&mut a, KeyCode::Char('w'), KeyModifiers::CONTROL);
        assert_eq!(a.input.as_str(), "hello big ");
        key_with_modifiers(&mut a, KeyCode::Left, KeyModifiers::CONTROL);
        key_with_modifiers(&mut a, KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert_eq!(a.input.as_str(), "hello ");
        key_with_modifiers(&mut a, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert!(a.input.is_empty());
        assert_eq!(a.focus, Focus::Input);
    }

    #[test]
    fn the_message_line_edits_at_a_cursor_and_keeps_the_focus() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.focus = Focus::Input;
        type_text(&mut a, "helo");
        key(&mut a, KeyCode::Left);
        type_text(&mut a, "l");
        key(&mut a, KeyCode::Home);
        type_text(&mut a, "> ");
        key(&mut a, KeyCode::Delete);
        assert_eq!(a.input, "> ello");
        assert_eq!(
            a.focus,
            Focus::Input,
            "Home and Delete at the start keep the focus"
        );
        key(&mut a, KeyCode::End);
        key(&mut a, KeyCode::Backspace);
        assert_eq!(a.input, "> ell");
        // A paste lands at the cursor too, line breaks and all.
        key(&mut a, KeyCode::Home);
        a.on_paste("a\nb ");
        assert_eq!(a.input, "a\nb > ell");
        let screen = screen(&mut a);
        assert!(screen.contains("2 lines ─"), "{screen}");
        assert!(
            screen.contains(" › a ") && screen.contains("   b > ell"),
            "{screen}"
        );
        // Home goes to the start of the cursor's line; Backspace there joins lines.
        key(&mut a, KeyCode::Home);
        key(&mut a, KeyCode::Backspace);
        assert_eq!(a.input, "ab > ell");
        assert_eq!(a.focus, Focus::Input);
        // Only ← at the start moves to the chat list.
        key(&mut a, KeyCode::Home);
        key(&mut a, KeyCode::Backspace);
        assert_eq!(a.focus, Focus::Input);
        key(&mut a, KeyCode::Left);
        assert_eq!(a.focus, Focus::Chats);
    }

    #[tokio::test]
    async fn pasted_line_breaks_never_send() {
        let mut a = app();
        a.enter_chat("Ua".into());
        // A terminal without bracketed paste types the paste out, Enters and all.
        a.pasting = true;
        type_text(&mut a, "one");
        key(&mut a, KeyCode::Enter);
        type_text(&mut a, "two");
        key(&mut a, KeyCode::Enter);
        a.pasting = false;
        assert_eq!(a.input, "one\ntwo\n");
        assert!(a.status.contains("Enter sends"), "{}", a.status);
        // A bracketed paste ending in a line break does not send either.
        a.input.clear();
        a.on_paste("three\r\nfour\r\n");
        assert_eq!(a.input, "three\nfour");
        assert_eq!(a.status, "pasted 2 lines — Enter sends them as one message");
        // The person's own Enter sends.
        key(&mut a, KeyCode::Enter);
        assert_eq!((a.input.as_str(), a.status.as_str()), ("", "sending…"));
    }

    #[test]
    fn hints_only_offer_what_the_selection_allows() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.focus = Focus::Messages;
        a.sel = Some(0);
        let text_hint = a.hint();
        assert!(
            text_hint.contains("r reply") && !text_hint.contains("s save"),
            "{text_hint}"
        );
        a.messages.get_mut("Ua").unwrap()[0].raw =
            Some(serde_json::from_value(serde_json::json!({"id": "00", "contentType": 14})).unwrap());
        assert!(a.hint().contains("s save"));
        // No chat open: no chords for it.
        let mut a = app();
        assert!(!a.hint().contains("Ctrl-o"));
        a.list.select(Some(0));
        assert!(a.hint().contains("Enter/→ open"));
        // An overlay lists its keys on its frame, not in the status line too.
        a.chat_menu("Ua");
        let screen = screen(&mut a);
        assert_eq!(screen.matches("Esc close").count(), 1, "{screen}");
        assert_eq!(screen.matches("? help").count(), 1, "{screen}");
    }

    #[test]
    fn help_is_titled_by_context_and_lists_numbered_items_once() {
        let mut a = app();
        a.chat_menu("Ua");
        key(&mut a, KeyCode::Char('?'));
        let screen = screen(&mut a);
        assert!(screen.contains("Menu shortcuts"), "{screen}");
        assert!(screen.contains("1…9"), "{screen}");
    }

    #[test]
    fn shift_tab_switches_focus_as_terminals_send_it() {
        let mut a = app();
        a.open_chat("Ua".into());
        a.focus = Focus::Chats;
        // Shift-Tab goes the other way round: list, messages, message line.
        for (mods, want) in [
            (KeyModifiers::SHIFT, Focus::Messages),
            (KeyModifiers::NONE, Focus::Input),
            (KeyModifiers::SHIFT, Focus::Chats),
        ] {
            key_with_modifiers(&mut a, KeyCode::BackTab, mods);
            assert_eq!(a.focus, want);
        }
        assert_eq!(a.sel, Some(2), "the newest message is selected");
    }

    #[test]
    fn tab_visits_the_list_the_message_line_and_the_messages() {
        let mut a = app();
        a.open_chat("Ua".into());
        a.focus = Focus::Chats;
        for want in [Focus::Input, Focus::Messages, Focus::Chats, Focus::Input] {
            key(&mut a, KeyCode::Tab);
            assert_eq!(a.focus, want);
        }
        // A chat with no messages has no stop between the message line and the list.
        a.messages.insert("Ua".into(), Vec::new());
        key(&mut a, KeyCode::Tab);
        assert_eq!(a.focus, Focus::Chats);
        key(&mut a, KeyCode::BackTab);
        assert_eq!(a.focus, Focus::Input);
    }

    #[test]
    fn old_status_messages_go_with_the_next_key_but_not_by_themselves() {
        let mut a = app();
        let aged = |a: &mut App, text: &str, secs: u64| {
            a.status = text.into();
            a.status_since = Some((text.into(), Instant::now() - Duration::from_secs(secs)));
        };
        // Fresh: kept through keys.
        a.status = "copied 2 characters".into();
        a.note_status();
        key(&mut a, KeyCode::Down);
        assert_eq!(a.status, "copied 2 characters");
        // Old: the next key clears it first.
        aged(&mut a, "copied 2 characters", 9);
        key(&mut a, KeyCode::Down);
        assert_eq!(a.status, "");
        // Failures stay longer.
        aged(&mut a, "send failed: timeout", 9);
        key(&mut a, KeyCode::Down);
        assert_eq!(a.status, "send failed: timeout");
        aged(&mut a, "send failed: timeout", 31);
        key(&mut a, KeyCode::Down);
        assert_eq!(a.status, "");
        // A key that says the same thing again says it afresh.
        a.list.select(Some(0));
        aged(&mut a, "no other unread chat", 9);
        key(&mut a, KeyCode::Char('u'));
        assert_eq!(a.status, "no other unread chat");
        // Clicks and the wheel count; the pointer merely moving does not.
        aged(&mut a, "saved", 9);
        let moved = MouseEvent {
            kind: MouseEventKind::Moved,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        a.on_mouse(moved);
        assert_eq!(a.status, "saved");
        a.on_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            ..moved
        });
        assert_eq!(a.status, "");
    }

    #[tokio::test]
    async fn long_lists_page_by_what_the_screen_shows() {
        let mut a = app();
        a.modal = Some(Modal::Pick(modal::Pick {
            title: String::new(),
            kind: modal::PickKind::ShareContact,
            options: (0..100)
                .map(|i| (format!("U{i}"), format!("Friend {i:02}")))
                .collect(),
            chosen: vec![],
            filter: TextInput::default(),
            sel: 0,
            single: false,
        }));
        screen(&mut a);
        let shown = a.hit.modal_rows.len();
        assert!(shown > 3, "{shown}");
        let sel = |a: &App| match &a.modal {
            Some(Modal::Pick(p)) => p.sel,
            _ => panic!("picker"),
        };
        key(&mut a, KeyCode::PageDown);
        assert_eq!(sel(&a), shown);
        key(&mut a, KeyCode::PageUp);
        assert_eq!(sel(&a), 0);
        // Settings › Shortcuts lists more screens than fit.
        a.open_settings_at(settings::Tab::Shortcuts);
        screen(&mut a);
        let Some(Modal::Settings(s)) = &a.modal else {
            panic!()
        };
        let first = s.sel;
        key(&mut a, KeyCode::PageDown);
        let Some(Modal::Settings(s)) = &a.modal else {
            panic!()
        };
        assert!(s.sel > first + 3, "{} after {first}", s.sel);
        key(&mut a, KeyCode::PageUp);
        let Some(Modal::Settings(s)) = &a.modal else {
            panic!()
        };
        assert_eq!(s.sel, first);
    }
}
