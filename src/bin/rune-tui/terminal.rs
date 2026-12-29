//! Start-up and the run loop: terminal modes (kitty keyboard protocol,
//! modifyOtherKeys, mouse), logging, the `tokio::select!` loop over terminal
//! events and `AppEvent`s with paste-burst detection, and SIGTERM/SIGHUP.

use crate::*;

async fn run(
    mut terminal: DefaultTerminal,
    mut app: App,
    mut rx: mpsc::UnboundedReceiver<AppEvent>,
) -> std::io::Result<RunExit> {
    let mut keys = EventStream::new();
    let mut last_burst: Option<Instant> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    let mut had_overlay = (false, false, false);
    // A terminal error (it hung up) ends the loop like quitting, so the
    // draft is still saved and plugins still shut down.
    let mut failure = None;
    while !app.quit {
        // Pictures under an overlay are drawn as text cells (see
        // `picture::compose`), but terminals differ in whether text written
        // over Sixel pixels erases them: repaint everything when an overlay
        // opens, closes or gives way to another.
        let overlay = (app.modal.is_some(), !app.profile.is_empty(), app.viewer.is_some());
        if overlay != had_overlay {
            had_overlay = overlay;
            if app.picker.is_some() {
                app.needs_clear = true;
            }
        }
        if app.needs_clear {
            // Wipe graphics (Sixel/Kitty) left behind by a closed viewer or overlay.
            // Not `Terminal::clear`: it saves and restores the cursor by asking
            // the terminal where it is (`ESC[6n`), and a terminal busy drawing
            // pictures may not answer within crossterm's 2 s, which ended the
            // app. `resize` to the same size clears the whole screen and
            // forces a full redraw without asking; every frame places the
            // cursor itself anyway.
            if let Err(e) = terminal.size().and_then(|size| terminal.resize(size.into())) {
                failure = Some(e);
                break;
            }
            app.needs_clear = false;
        }
        app.report_store_failure();
        app.run_retries();
        app.run_plugin_timers();
        app.flush_receipts();
        app.sync_anim();
        app.maybe_more_chats();
        app.note_status();
        if let Err(e) = terminal.draw(|f| app.draw(f)) {
            failure = Some(e);
            break;
        }
        app.start_media();
        app.request_missing_names();
        let next_retry = app.retry.next_due();
        let next_plugin_timer = app.plugins.next_timer();
        tokio::select! {
            ev = keys.next() => {
                // Everything the terminal has already sent is handled together,
                // so a paste typed out as keys can be told from typing. `poll!`
                // polls with this task's waker: crossterm's `EventStream` keeps
                // the waker of the first poll that found nothing (until it fires),
                // so a throwaway waker (`now_or_never`) would leave `select!`
                // never woken for later keys.
                let mut batch = vec![ev];
                while batch.len() < MAX_BATCH && matches!(batch.last(), Some(Some(_))) {
                    match futures_util::poll!(keys.next()) {
                        std::task::Poll::Ready(ev) => batch.push(ev),
                        std::task::Poll::Pending => break,
                    }
                }
                let continued = last_burst.is_some_and(|t| t.elapsed() < BURST_GAP);
                let pasting = is_paste_burst(&batch, continued);
                if pasting {
                    last_burst = Some(Instant::now());
                }
                for ev in batch {
                    if app.quit {
                        break;
                    }
                    app.pasting = pasting;
                    match ev {
                        Some(Ok(TermEvent::Key(k))) => app.on_key(k),
                        Some(Ok(TermEvent::Mouse(m))) => app.on_mouse(m),
                        Some(Ok(TermEvent::Paste(text))) => app.on_paste(&text),
                        Some(Ok(TermEvent::FocusGained)) => app.on_focus(true),
                        Some(Ok(TermEvent::FocusLost)) => app.on_focus(false),
                        // A resize just redraws.
                        Some(Ok(_)) => {}
                        Some(Err(e)) => app.status = format!("terminal input error: {e}"),
                        // The terminal went away: nothing can reach the app any more.
                        None => app.quit = true,
                    }
                }
                app.pasting = false;
            },
            Some(ev) = rx.recv() => {
                app.on_event(ev);
                // Fold in whatever else is already queued (thumbnails,
                // avatars, history pages arrive in bursts) so the whole
                // burst costs one frame, not one per event. Bounded in number
                // and time so a flood cannot starve keys.
                let started = Instant::now();
                for _ in 0..MAX_EVENT_BATCH {
                    if app.quit || started.elapsed() >= MAX_EVENT_TIME {
                        break;
                    }
                    match rx.try_recv() {
                        Ok(ev) => app.on_event(ev),
                        Err(_) => break,
                    }
                }
            }
            _ = tick.tick() => {} // refresh relative timestamps
            // A queued retry is due (run at the top of the loop).
            _ = async {
                match next_retry {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            } => {}
            // A plugin timer is due (run at the top of the loop).
            _ = async {
                match next_plugin_timer {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            } => {}
        }
    }
    app.save_open_draft();
    app.plugins.shutdown_all();
    if let Some(e) = failure {
        return Err(e);
    }
    Ok(if app.add_account {
        RunExit::AddAccount
    } else if let Some(path) = app.session_path.filter(|_| app.relogin) {
        RunExit::Relogin(path)
    } else if let Some(path) = app.next_session {
        RunExit::Switch(path)
    } else {
        RunExit::Quit
    })
}

/// SIGTERM (`kill`, a system shutdown) and SIGHUP (the terminal window
/// closed) end the app the way quitting does: the draft is saved, plugins
/// shut down and the terminal is restored if it is still there. A second
/// signal ends it at once, in case the event loop is stuck.
fn spawn_signal_watch(tx: mpsc::UnboundedSender<AppEvent>) {
    #[cfg(unix)]
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut hup)) = (signal(SignalKind::terminate()), signal(SignalKind::hangup()))
        else {
            tracing::warn!("cannot watch for SIGTERM/SIGHUP; they end rune-tui without saving the draft");
            return;
        };
        tokio::select! {
            _ = term.recv() => tracing::info!("SIGTERM: quitting"),
            _ = hup.recv() => tracing::info!("SIGHUP: quitting"),
        }
        let _ = tx.send(AppEvent::Terminate);
        tokio::select! {
            _ = term.recv() => {}
            _ = hup.recv() => {}
        }
        tracing::warn!("second signal: exiting at once");
        std::process::exit(1);
    });
    // Windows: the console window closed, the user logging off, a shutdown,
    // or Ctrl-Break (Ctrl-C is a key in raw mode). Windows ends the process
    // a few seconds after a close, logoff or shutdown event, so the draft is
    // saved only if quitting gets that far.
    #[cfg(windows)]
    tokio::spawn(async move {
        use tokio::signal::windows::{ctrl_break, ctrl_close, ctrl_logoff, ctrl_shutdown};
        let (Ok(mut close), Ok(mut logoff), Ok(mut shutdown), Ok(mut brk)) =
            (ctrl_close(), ctrl_logoff(), ctrl_shutdown(), ctrl_break())
        else {
            tracing::warn!(
                "cannot watch for console close/logoff/shutdown; they end rune-tui without saving the draft"
            );
            return;
        };
        let mut first = true;
        loop {
            let why = tokio::select! {
                _ = close.recv() => "console closed",
                _ = logoff.recv() => "logoff",
                _ = shutdown.recv() => "shutdown",
                _ = brk.recv() => "Ctrl-Break",
            };
            if !first {
                tracing::warn!("second {why}: exiting at once");
                std::process::exit(1);
            }
            first = false;
            tracing::info!("{why}: quitting");
            let _ = tx.send(AppEvent::Terminate);
        }
    });
    #[cfg(not(any(unix, windows)))]
    drop(tx);
}

/// Events read in one go, at most (a long paste takes several reads).
const MAX_BATCH: usize = 4096;

/// App events folded into one frame, at most.
const MAX_EVENT_BATCH: usize = 256;

/// ... and for how long, so slow ones do not hold up the next frame.
const MAX_EVENT_TIME: Duration = Duration::from_millis(8);

/// How long a status message stays at least (see `App::expire_status`).
pub const STATUS_KEEP: Duration = Duration::from_secs(8);

/// ... and one that reports a failure.
pub const STATUS_ERROR_KEEP: Duration = Duration::from_secs(30);

/// This many key presses read in one go are a paste, not typing: a person
/// gets that far ahead of the screen only when it stalls.
const BURST_KEYS: usize = 8;

/// A read this soon after a paste burst is the rest of it (a paste longer
/// than one read), whatever its size.
const BURST_GAP: Duration = Duration::from_millis(15);

/// Whether events read in one go are a paste that a terminal without
/// bracketed paste typed out as keys: then its Enters are line breaks, so
/// pasting text that has (or ends in) a line break never sends a message.
fn is_paste_burst(batch: &[Option<std::io::Result<TermEvent>>], continued: bool) -> bool {
    let presses = batch
        .iter()
        .filter(|ev| {
            matches!(ev, Some(Ok(TermEvent::Key(k)))
                if k.kind != KeyEventKind::Release && !matches!(k.code, KeyCode::Modifier(_)))
        })
        .count();
    presses > 0 && (continued || presses >= BURST_KEYS)
}

pub(crate) async fn start() -> Result<(), Box<dyn std::error::Error>> {
    let opts = match cli::parse(std::env::args().skip(1)) {
        Ok(cli::Command::Run(o)) => o,
        Ok(cli::Command::Help) => {
            print!("{}", cli::USAGE);
            return Ok(());
        }
        Ok(cli::Command::Version) => {
            println!("rune-tui {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    if let Some(log) = &opts.log {
        init_log(log).map_err(|e| format!("cannot open the log file {}: {e}", log.display()))?;
    }
    // rune's data directory (`~/.local/share/rune`): the default session, the
    // message store and plugins live there, and it is where `ltsm.wasm` goes, so it
    // exists from the first start on. It will hold keys and messages: owner-only.
    let data_dir = cli::data_home().map(|h| h.join("rune"));
    let data_dir_error = data_dir.as_deref().and_then(|d| {
        make_private_dir(d)
            .err()
            .map(|e| format!("cannot create {}: {e}", d.display()))
    });
    if let Some(e) = &data_dir_error {
        tracing::warn!("{e}");
    }
    // LINE's secure module is the user's own copy; without it nothing can be signed.
    if let Err(problem) = rune::ltsm::load_wasm() {
        show_missing_wasm(&problem);
        return Err(problem.to_string().into());
    }
    let accounts_dir = data_dir.as_ref().map(|d| d.join("accounts"));
    if let Some(accounts) = &accounts_dir
        && let Err(e) = make_private_dir(accounts)
    {
        return Err(format!("cannot create account directory {}: {e}", accounts.display()).into());
    }
    if opts.add_account {
        let accounts = accounts_dir
            .as_deref()
            .ok_or("account management requires the rune data directory")?;
        let path = create_account(accounts).await?;
        return restart_with_session(&opts, &path);
    }
    let mut session_path = if opts.session.is_none() {
        cli::default_session_path(accounts_dir.as_deref(), cli::data_home())?
    } else {
        cli::session_path(opts.session.as_deref(), cli::data_home())
    };
    // A login from before accounts moves into its account directory first.
    if opts.session.is_none()
        && let Some(accounts) = accounts_dir.as_deref()
        && let Some(moved) = migrate_legacy_account(accounts, &session_path, opts.db.is_none()).await?
    {
        session_path = moved;
    }
    let path = session_path.to_string_lossy().into_owned();
    // What start-up did to protect the files holding secrets (and what it could
    // not use of the user's theme), for the status line.
    let mut start_notes = Vec::new();
    // The local store, next to the session unless told otherwise: the
    // messages and the login, encrypted with a key in the system keychain.
    let (store, store_protection) = if opts.no_store {
        (Store::open_in_memory()?, None)
    } else {
        let db = opts
            .db
            .clone()
            .unwrap_or_else(|| session_path.with_extension("db"));
        if let Some(e) = data_dir_error
            .as_ref()
            .filter(|_| data_dir.as_deref() == db.parent())
        {
            return Err(e.clone().into());
        }
        start_notes.extend(make_secret_files_private(&[
            session_path.clone(),
            db.clone(),
            sqlite_companion(&db, "-wal"),
            sqlite_companion(&db, "-shm"),
        ]));
        let opening = db.clone();
        let opened = tokio::task::spawn_blocking(move || Store::open_protected(&opening, &SystemKeychain))
            .await
            .map_err(std::io::Error::other)?;
        match opened {
            Ok((store, protection)) => (store, Some(protection)),
            Err(e @ rune::Error::Keychain(_)) => {
                return Err(format!(
                    "cannot open the message store: {e}\n\
                     Unlock the keychain and start again; to start over instead, \
                     remove {} (you log in again by QR code).",
                    db.display()
                )
                .into());
            }
            Err(e) => return Err(format!("cannot open the message store {}: {e}", db.display()).into()),
        }
    };
    let store_sealed = store_protection.as_ref().map(|p| p.protection.is_sealed());
    let (finding_store, finding_path) = (store.clone(), path.clone());
    let found = tokio::task::spawn_blocking(move || {
        find_login(
            &finding_store,
            store_sealed,
            &finding_path,
            rune::SessionKeys::system(),
        )
    })
    .await
    .map_err(std::io::Error::other)??;
    let (mut session, home, moved_into_store, file_protection) = match found {
        Some(found) => (
            found.session,
            found.home,
            found.moved_into_store,
            found.file_protection,
        ),
        None => {
            let session = login().await?;
            if store_sealed.is_some() {
                let home = LoginHome::Store(store.clone());
                home.save(session.clone()).await?;
                (session, home, false, Protection::Plain { why: None })
            } else {
                let protection = session.save_async(&path).await?;
                (session, LoginHome::File(path.clone()), false, protection)
            }
        }
    };
    let mut login_failure = None;
    if opts.relogin {
        let owner = store.get("owner")?;
        match relogin(session.clone(), owner).await {
            Ok(new) => {
                home.save(new.clone()).await?;
                session = new;
            }
            // Back to the chats already here; the question comes again there.
            Err(e) => {
                tracing::warn!("logging in again failed: {e}");
                start_notes.push(format!("could not log in again: {e}"));
                login_failure = Some(e.to_string());
            }
        }
    }
    // How the login is kept now, for the status line.
    let notice = match (&home, &store_protection) {
        (LoginHome::Store(_), Some(opened)) => (
            opened.protection.clone(),
            opened.encrypted_now || (moved_into_store && opened.protection.is_sealed()),
            Kept::Store,
            home.describe(),
        ),
        _ => {
            let (protection, sealed_now) = seal_plain_session(&session, &path, file_protection).await;
            (protection, sealed_now, Kept::LoginFile, path.clone())
        }
    };
    let client = session.into_client(Config::default())?;
    if let Some(accounts) = accounts_dir.as_deref()
        && session_path.parent().and_then(Path::parent) == Some(accounts)
    {
        cli::save_active_account(accounts, &session_path)?;
    }
    let (tx, rx) = mpsc::unbounded_channel();
    spawn_signal_watch(tx.clone());
    // Persist refreshed tokens; a failure is shown, since the next start
    // would otherwise begin with a token LINE has already replaced.
    let (saver, save_home, save_tx) = (client.clone(), home.clone(), tx.clone());
    let mut token_rx = client.subscribe_tokens();
    let token_saver = tokio::spawn(async move {
        while token_rx.changed().await.is_ok() {
            if let Err(e) = save_home.save(Session::from_client(&saver)).await {
                let place = save_home.describe();
                tracing::error!("saving the renewed login to {place} failed: {e}");
                let _ = save_tx.send(AppEvent::Status(format!(
                    "could not save the renewed login to {place}: {e}"
                )));
            }
        }
    });
    let me = match client.my_mid() {
        Some(m) => m,
        None => match client.profile().await {
            // Once only: a QR login that just failed ends the start instead.
            Err(e) if e.needs_login() && !opts.relogin => {
                token_saver.abort();
                return restart_for_relogin(&opts, &session_path);
            }
            profile => profile?.mid,
        },
    };

    if store.bind_account(&me)? {
        eprintln!("The message store belonged to another account; it was cleared.");
    }
    // Names used to be kept here before the store had a user table.
    let _ = store.remove("cache.user_names");
    let _ = store.prune_images(IMAGE_CACHE_BYTES);
    // Files written for the system viewer and mpv; they are copies of (decrypted) media.
    let pruned = tokio::task::spawn_blocking(|| {
        prune_dir(
            &view_dir(),
            VIEW_CACHE_MAX_AGE,
            VIEW_CACHE_BYTES,
            std::time::SystemTime::now(),
        )
    })
    .await
    .map_err(std::io::Error::other)
    .and_then(|r| r);
    match pruned {
        Ok(n) if n > 0 => tracing::info!("removed {n} old files from {}", view_dir().display()),
        Ok(_) => {}
        Err(e) => tracing::warn!("pruning {} failed: {e}", view_dir().display()),
    }
    let resume_at = store.stream_revision()?;

    spawn_chat_list(client.clone(), tx.clone());
    spawn_contacts(client.clone(), tx.clone(), store.clone(), false);
    spawn_stream(client.clone(), tx.clone(), resume_at);
    // Renew the token ahead of time (not only when LINE rejects it).
    let (refresher, rtx) = (client.clone(), tx.clone());
    tokio::spawn(async move {
        if let Err(e) = refresher.run_token_refresher().await {
            let _ = rtx.send(AppEvent::LoginExpired(e.to_string()));
        }
    });
    let terminal = ratatui::init();
    // Query the terminal's image protocol (after entering the alternate
    // screen, before reading key events, as ratatui-image requires).
    let picker = if opts.graphics {
        Picker::from_query_stdio()
            .ok()
            .filter(|p| p.protocol_type() != ProtocolType::Halfblocks)
    } else {
        None
    };
    // Failing to turn these on is not worth leaving the terminal in raw mode for.
    let keyboard_enhancement = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false)
        && crossterm::execute!(
            std::io::stdout(),
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                    // Reports Ctrl/Alt pressed and released on their own, for the hints.
                    | crossterm::event::KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
                    | crossterm::event::KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                    | crossterm::event::KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
            )
        )
        .is_ok();
    // Without that protocol, xterm's modifyOtherKeys still tells Shift-Enter from
    // Enter where the terminal has it (WezTerm with `enable_kitty_keyboard` off,
    // xterm, tmux with `extended-keys on`): it arrives as `ESC [27;2;13~`, which
    // the patched crossterm in vendor/ reads. Terminals without it ignore the
    // request. Whether it took is
    // learnt from the first Shift-Enter (`App::note_modifiers`).
    if !keyboard_enhancement {
        set_modify_other_keys(true);
    }
    // modifyOtherKeys gave a Shift-Enter in this terminal before: it will again.
    // On Windows the console API reports Shift with Enter.
    keymap::set_shift_enter(
        keyboard_enhancement || cfg!(windows) || store.get(&shift_enter_key()).ok().flatten().is_some(),
    );
    keymap::set_lone_modifiers(keyboard_enhancement);
    let mouse = opts.mouse && crossterm::execute!(std::io::stdout(), EnableMouseCapture).is_ok();
    let _ = crossterm::execute!(std::io::stdout(), EnableBracketedPaste, EnableFocusChange);
    // A panic must not leave the shell receiving mouse codes.
    guard::install_panic_hook(tx.clone(), move || {
        disable_terminal_modes(keyboard_enhancement, mouse)
    });
    let plugin_dir = opts.plugins.clone().or_else(plugins::default_dir);
    let mut app = App::new(client, me, tx, store.clone());
    app.accounts_dir = accounts_dir.clone();
    app.session_path = Some(session_path);
    app.login_failure = login_failure;
    app.plugins = plugins::Plugins::new(store, plugin_dir, opts.no_plugins, keymap::CORE_COMMANDS);
    app.start_plugins();
    app.no_read_receipts_flag = !opts.read_receipts;
    app.use_default_keys(opts.default_keys);
    if let Some(file) = shortcuts::default_file() {
        app.use_keys_file(file);
    }
    if let Some(file) = theme::default_file() {
        start_notes.extend(app.use_theme_file(file));
    }
    app.cell_mode = opts.cells;
    app.picker = picker;
    app.status = if app.chats.is_empty() {
        "loading chats…".into()
    } else {
        format!("{} chats · syncing…", app.chats.len())
    };
    let (protection, encrypted_now, kept, kept_at) = notice;
    start_notes.extend(protection_notice(
        &protection,
        encrypted_now,
        kept,
        &kept_at,
        &app.store,
    ));
    if !start_notes.is_empty() {
        app.status = start_notes.join(" · ");
    }
    let result = run(terminal, app, rx).await;
    disable_terminal_modes(keyboard_enhancement, mouse);
    ratatui::restore();
    match result? {
        RunExit::Quit => Ok(()),
        RunExit::Switch(path) => restart_with_session(&opts, &path),
        RunExit::AddAccount => restart_for_add(&opts),
        RunExit::Relogin(path) => {
            // Where the restart is a child process, this one lives on: it must
            // not write the old login over the new one.
            token_saver.abort();
            restart_for_relogin(&opts, &path)
        }
    }
}

/// Send `tracing` output (the library's and ours) to `path`, appending,
/// created owner-only. The level comes from `RUST_LOG` (default `info`).
/// Tokens and message text are never logged, at any level.
fn init_log(path: &std::path::Path) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("rune=info,rune_tui=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(file))
        .try_init()
        .map_err(std::io::Error::other)?;
    tracing::info!("rune-tui {} starting", env!("CARGO_PKG_VERSION"));
    Ok(())
}

/// Undo the terminal modes `main` turned on (on exit and on a panic).
fn disable_terminal_modes(keyboard_enhancement: bool, mouse: bool) {
    let mut out = std::io::stdout();
    let _ = crossterm::execute!(out, DisableBracketedPaste, DisableFocusChange);
    if keyboard_enhancement {
        let _ = crossterm::execute!(out, crossterm::event::PopKeyboardEnhancementFlags);
    } else {
        set_modify_other_keys(false);
    }
    if mouse {
        let _ = crossterm::execute!(out, DisableMouseCapture);
    }
}

/// Where it is remembered that this terminal (`TERM_PROGRAM`, else `TERM`)
/// reports Shift-Enter through modifyOtherKeys.
pub fn shift_enter_key() -> String {
    let term = std::env::var("TERM_PROGRAM")
        .ok()
        .filter(|t| !t.is_empty())
        .or_else(|| std::env::var("TERM").ok())
        .unwrap_or_default();
    format!("cache.shift-enter.{term}")
}

/// Turn xterm's modifyOtherKeys on (level 1: only keys that otherwise send the
/// same bytes as another, such as Shift-Enter) or back to the terminal's default.
/// Not on Windows: crossterm reads keys from the console API there, which
/// reports Shift-Enter by itself and would never parse the escape sequences
/// (and a console without VT processing would print the request).
fn set_modify_other_keys(on: bool) {
    use std::io::Write;
    if cfg!(windows) {
        return;
    }
    let mut out = std::io::stdout();
    let _ = out.write_all(if on { b"\x1b[>4;1m" } else { b"\x1b[>4m" });
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn paste_bursts_are_told_from_typing() {
        let press = |c| {
            Some(Ok(TermEvent::Key(KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            ))))
        };
        let typed: Vec<_> = "ok".chars().map(press).collect();
        assert!(!is_paste_burst(&typed, false), "a few keys are typing");
        let pasted: Vec<_> = "a pasted line".chars().map(press).collect();
        assert!(is_paste_burst(&pasted, false));
        assert!(is_paste_burst(&typed, true), "the rest of a long paste");
        assert!(!is_paste_burst(&[Some(Ok(TermEvent::FocusGained))], true));
    }

    #[test]
    fn a_termination_signal_quits_like_the_quit_key() {
        let mut a = app();
        a.on_event(AppEvent::Terminate);
        assert!(a.quit, "run then saves the draft and shuts plugins down");
    }
}
