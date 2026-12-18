//! Fixtures shared by the app's tests in every module: `app()`, an `App` on an
//! in-memory store whose client signs with `FakeSigner` (so no test needs
//! `ltsm.wasm` or reaches LINE), drawing it (`screen`), and driving it with keys,
//! clicks, typed text and stream operations.

use crate::*;

/// A client that signs with `FakeSigner`, so the tests need no ltsm.wasm (no test
/// reaches LINE).
pub fn test_client(config: Config) -> Client {
    Client::with_signer(config, rune::Tokens::default(), rune::FakeSigner).unwrap()
}

pub fn app() -> App {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut a = App::new(
        test_client(Config::default()),
        "Ume".into(),
        tx,
        Store::open_in_memory().unwrap(),
    );
    a.no_read_receipts_flag = true;
    a.thumb_size = 0;
    for (i, mid) in ["Ua", "Ub"].iter().enumerate() {
        a.chats.push(ChatEntry {
            mid: (*mid).into(),
            ..Default::default()
        });
        let msgs = (0..3)
            .map(|j| UiMsg {
                id: format!("{i}{j}"),
                from: "Ume".into(),
                time: 0,
                text: format!("m{j}"),
                raw: None,
                reply_to: None,
                forwarded: false,
                reactions: Vec::new(),
                unsent: false,
                delivered: 0,
                written: true,
                plain: true,
            })
            .collect();
        a.messages.insert((*mid).into(), msgs);
    }
    a
}

pub fn unread_app(last_seen: Option<&str>, unread: u32) -> App {
    let mut a = app();
    let chat = a.chats.iter_mut().find(|c| c.mid == "Ua").unwrap();
    chat.last_id = Some("3".into());
    chat.last_seen = last_seen.map(str::to_owned);
    chat.unread = unread;
    a.messages.insert(
        "Ua".into(),
        [
            ("1", "last read message"),
            ("2", "first unread message"),
            ("3", "second unread message"),
        ]
        .into_iter()
        .map(|(id, text)| UiMsg {
            id: id.into(),
            from: "Ub".into(),
            time: 0,
            text: text.into(),
            raw: None,
            reply_to: None,
            forwarded: false,
            reactions: Vec::new(),
            unsent: false,
            delivered: 0,
            written: true,
            plain: true,
        })
        .collect(),
    );
    a.open_chat("Ua".into());
    a
}

pub fn screen(a: &mut App) -> String {
    screen_at(a, 100, 30)
}

pub fn screen_at(a: &mut App, w: u16, h: u16) -> String {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    term.draw(|f| a.draw(f)).unwrap();
    term.backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect()
}

pub fn key(a: &mut App, code: KeyCode) {
    a.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

pub fn key_with_modifiers(a: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    a.on_key(KeyEvent::new(code, modifiers));
}

pub fn type_text(a: &mut App, text: &str) {
    for c in text.chars() {
        key(a, KeyCode::Char(c));
    }
}

/// The main menu's item whose label contains `what`, chosen.
pub fn choose(a: &mut App, what: &str) {
    let Some(Modal::Menu(m)) = &mut a.modal else {
        panic!("a menu, not {:?}", a.key_context())
    };
    m.sel = m
        .items
        .iter()
        .position(|(l, _)| l.contains(what))
        .unwrap_or_else(|| {
            panic!(
                "no {what:?} in {:?}",
                m.items.iter().map(|i| &i.0).collect::<Vec<_>>()
            )
        });
    key(a, KeyCode::Enter);
}

pub fn ctrl_x(a: &mut App) {
    key_with_modifiers(a, KeyCode::Char('x'), KeyModifiers::CONTROL);
}

pub fn click(a: &mut App, x: u16, y: u16) {
    a.on_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
}

pub fn op(v: serde_json::Value) -> Operation {
    serde_json::from_value(v).unwrap()
}

pub fn sent(id: &str, from: &str, to: &str, text: &str) -> Message {
    serde_json::from_value(serde_json::json!({"id": id, "from": from, "to": to,
        "toType": if to.starts_with('C') { 2 } else { 0 }, "contentType": 0, "text": text,
        "createdTime": now_ms().to_string()}))
    .unwrap()
}

/// The app with plugins from `dir`, the enabled ones started.
pub fn plugin_app(dir: &std::path::Path) -> App {
    let mut a = app();
    a.plugins = plugins::Plugins::new(
        a.store.clone(),
        Some(dir.to_owned()),
        false,
        keymap::CORE_COMMANDS,
    );
    for job in a.plugins.scan() {
        let fx = a.plugins.loaded(job.run());
        a.apply_plugin_effects(fx);
    }
    settle_plugins(&mut a);
    a
}

pub fn enable_now(a: &mut App, id: &str) {
    let job = a.plugins.enable(id).unwrap();
    let fx = a.plugins.loaded(job.run());
    a.apply_plugin_effects(fx);
    settle_plugins(a);
}

/// Wait for the plugins to answer what they were sent, as the event
/// loop would collect their replies.
pub fn settle_plugins(a: &mut App) {
    let fx = a.plugins.settle();
    a.apply_plugin_effects(fx);
}

pub fn submit(a: &mut App, text: &str) {
    type_text(a, text);
    key(a, KeyCode::Enter);
}

pub fn ctrl(a: &mut App, c: char) {
    key_with_modifiers(a, KeyCode::Char(c), KeyModifiers::CONTROL);
}
