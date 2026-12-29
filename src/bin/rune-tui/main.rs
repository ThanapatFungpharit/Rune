//! `rune-tui` — a terminal chat client built on the `rune` library.
//!
//! ```sh
//! cargo run --release --features tui --bin rune-tui [SESSION]
//! ```
//!
//! Options (`--help` lists them; see `cli.rs`, which refuses unknown ones):
//! `--no-read-receipts` (don't mark chats as read when opened),
//! `--no-graphics` (draw pictures with text instead of the terminal's image protocol),
//! `--cells MODE`, `--no-mouse` (leave the mouse to the terminal, e.g. for text selection),
//! `--db PATH` (local message store; default: the session path with `.db`),
//! `--no-store` (keep nothing on disk: an in-memory store), `--log PATH`
//! (diagnostics to a 0600 file; `RUST_LOG` sets the level), `--plugins DIR`,
//! `--no-plugins`.
//!
//! Chats, messages (decrypted), contacts, read marks and the event-stream
//! position live in a local SQLite store, so start-up shows the chat list at
//! once and catches up on what happened while rune was closed.
//!
//! Keys are context-aware and listed in full by `?` (or `F1`, which also
//! works while typing); the status line hints at the common ones. Arrows
//! navigate (`j`/`k` are aliases in lists), `Enter` confirms or opens, `Esc`
//! goes back and `m` opens the selected item's menu, which lists everything
//! that can be done with it. `Ctrl-x` opens the main menu (everything not
//! about one chat or message, each entry with its shortcut), `Ctrl-c` quits,
//! `Ctrl-s` opens settings, `Ctrl-r` turns read receipts on or off; with a
//! chat open, `Ctrl-o` sends a photo/file/sticker/location/contact, `Ctrl-g`
//! opens the chat's menu and `Ctrl-p` its profile — these work while typing.
//! Screens opened from Settings come back to it when they close
//! (`App::modal_parent`).
//!
//! In a chat you type straight away (the line edits at a cursor: `←` `→`
//! `Home` `End` `Delete`); `↑` steps up into the messages, `↓` past the
//! newest one returns to typing (so does any letter that is not a message
//! key). On a selected message: `Enter` views media (videos, audio and media
//! files play in mpv) or opens its link, `r` reply (`Esc` cancels), `e`
//! react, `s` save media to `~/Downloads/rune`, `o` open it with the system
//! viewer (from `~/.cache/rune/view`, so Downloads only holds what you
//! saved), `p` the sender's profile, `x` unsend (yours, asks first). In the
//! viewer: `←/→` previous/next media, `Space` play/pause, `s`, `o`, `u` (QR
//! link), `Esc`. `Tab` goes chat list → message line → messages and round again
//! (`Shift-Tab` the other way).
//!
//! The chat list starts with the active chats; moving to the last one loads
//! older and hidden chats, a page at a time. Group invitations are listed
//! first, in yellow: `Enter` on one asks whether to join or decline. Pins are
//! kept in order per pin list (`K`/`J` move the selected pin); unread pins
//! sit at the top of the pinned section until read, and other unread chats
//! (not muted ones) sit right under the pins until read. Unread chats out
//! of view are counted on the list's header and footer (`▲ n unread` / `▼ n unread`,
//! click to go there); `u` selects the nearest unread chat. In the chat
//! list `/` (or `Ctrl-f` anywhere) searches chats and friends, `m` opens the chat's menu (profile,
//! albums, mute, pin, invite, rename, leave), `n` creates a group and `p`
//! shows the chat's profile. Pin lists are in the main menu and Settings › Chats.
//!
//! Mouse: click a reaction line to see who reacted; click a chat to open it,
//! click a picture to view it, wheel to
//! scroll; in the viewer the wheel steps through media and a click outside
//! (or right-click) closes it. Shift-drag still selects text in most terminals.
//! Links are underlined; click one to open it in the browser. Pictures are
//! scanned for QR codes, shown under the picture and in the viewer (`u`
//! or a click opens a QR link).
//!
//! Profiles: `p` on a chat or message, `Ctrl-p` for the open chat, your own
//! from the main menu or Settings › Account, or click the chat title or a sender's name. The
//! page shows the picture, name, status message, buttons (`←`/`→` and
//! `Enter`, or click) and, for groups, members; a member opens their profile,
//! `Esc` goes back.
//!
//! Commands in the input line act on the open chat: `/attach [PATH]` (also
//! `/image`, `/file`), `/sticker`, `/location`, `/contact`, `/invite`,
//! `/rename`, `/albums`, `/leave`, `/mute`, `/unmute`, `/save PATH` (latest
//! media in this chat) (the message line's help screen lists them all, from
//! `keymap::COMMANDS`). Screens are opened with keys and menus, never
//! typed; an unknown `/word` is never sent.
//! Pasting (or dropping) a file path into the input line offers to send it.
//!
//! Plugins (`plugins/`, `docs/PLUGINS.md`): sandboxed WebAssembly modules
//! that add `/commands`, `Alt-<letter>` keys, views, forms and settings;
//! Settings › Plugins (also `Ctrl-x` › Plugins) installs them from Git,
//! enables, configures, updates and uninstalls them; changed files reload
//! while rune runs.
//!
//! GIFs, animated stickers (APNG) and animated WebPs play, looping, in the
//! viewer itself: frames are decoded one at a time and replace the picture
//! on a fixed 12 fps tick (`Space` pauses). Videos and audio play in mpv (written to
//! `~/.cache/rune/view` first); without mpv the system app opens them.
//!
//! Pictures (inline and in the viewer) use the terminal's image protocol —
//! Kitty, Sixel or iTerm2, as detected at start-up — at full resolution.
//! Without one, or with `--no-graphics`, they are drawn with coloured block
//! glyphs: quadrants (2×2 pixels per cell) by default, `--cells sextant` for
//! 2×3 in terminals that draw Unicode's legacy-computing sextants, `--cells
//! half` for plain half-blocks.
//!
//! This file holds the shared state (`App`, `AppEvent` and the types they
//! use), `App::new` and `main`. `App`'s methods live by area in `impl App`
//! blocks in sibling modules: `terminal` (run loop, terminal set-up),
//! `login`, `sync` (start-up merge, event stream), `events` (`AppEvent`s),
//! `keys`, `draw`, `chat_list`, `conversation`, `sending`, `outbox`,
//! `reading`,
//! `names`, `media`, `files`, `messages`, `text` and `notice`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange,
    EnableMouseCapture, Event as TermEvent, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
    MouseButton, MouseEvent, MouseEventKind,
};
use futures_util::StreamExt;
use qrcode::QrCode;
use qrcode::render::unicode::Dense1x2;
use ratatui::layout::{Constraint, Flex, Layout, Position, Rect, Size};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};
use ratatui_image::FilterType;
use ratatui_image::picker::Picker;
use ratatui_image::picker::ProtocolType;

mod chrome;

mod chat_list;
mod cli;
mod clipboard;
mod conversation;
mod draw;
mod events;
mod files;
mod graphics;

mod guard;
mod input;
mod keymap;
mod keys;
mod layout;
mod links;

mod location;
mod login;
mod media;
mod messages;
mod names;
mod notice;
mod outbox;
mod overlays;
mod plugins;
mod reading;
mod receipts;
mod retry;
mod sending;
mod sync;
mod terminal;
#[cfg(test)]
mod test_support;
mod text;
mod theme;
use albums::media_type;
use avatar::{Avatar, HEAD_AVATAR, LIST_AVATAR};
use cells::CellMode;
use chat_list::{Toward, fetch_invitations, find_word, name_rank, spawn_invite_check};
use conversation::{retryable_kind, spawn_decrypt, spawn_history};
use draw::{CHAT_ROW_H, chat_time, frame_hint, hhmm, reaction_glyph, sender_color, status_is_error};
use fetchq::{FetchQueue, MediaKey};
use files::{
    VIEW_CACHE_BYTES, VIEW_CACHE_MAX_AGE, is_motion_file, make_private_dir, open_external, play_media,
    private_view_dir, prune_dir, runs_programs, safe_file_name, sniff_ext, spawn_reaped, store_download,
    store_for_viewing, system_open, view_dir, write_new,
};
use graphics::{anim, avatar, cells, fetchq, piccache, picture};
use input::{Edit, TextInput};
use keys::{COMPOSER_PROMPT_W, composer_text_w, plugin_keys_answer, typed_char};
use login::{
    Kept, LoginHome, RunExit, create_account, find_login, login, make_secret_files_private,
    migrate_legacy_account, protection_notice, relogin, restart_for_add, restart_for_relogin,
    restart_with_session, seal_plain_session, show_missing_wasm, sqlite_companion,
};
use media::{
    Downloaded, MAX_PICTURE, MediaStart, PREVIEW_CACHE_BYTES, STICKER_CACHE_BYTES, THUMB_CACHE_BYTES,
    THUMB_FILTER, THUMB_SIZES, VIEW_FILTER, decode_picture, rows_away,
};
use messages::{UNSENT_TEXT, preview_of, preview_of_stored, stored_to_ui, to_ui};
use modal::{Action, Modal};
use names::{
    IMAGE_CACHE_BYTES, cached_picture, cover_key, lookup_names, picture_key, resolvable, resolve_names,
    spawn_contacts,
};
use overlays::{albums, attach, find, modal, plugin_ui, profile, settings, shortcuts, stickers};
use piccache::PicCache;
use picture::{Layer, Picture};
use profile::{ProfileAction, ProfileData, ProfileLoaded};
use receipts::Receipts;
use retry::{Job, RetryQueue};
use rune::keychain::{Keychain as _, SystemKeychain};
use rune::models::{Operation, content_type as ct, op_type};
use rune::ops::message_id_cmp;
use rune::store::{ChatRow, StoredMessage, UserRow};
use rune::{
    Chat, Client, Config, Contact, MediaUpload, Message, MessageReaction, MidType, OpEvent, OutgoingMessage,
    PictureSize, Profile, Protection, QrLoginEvent, QrLoginOptions, ReactionKind, Session, StickerImage,
    StickerPackage, Store,
};
use settings::{NotifyMode, Prefs};
use sync::{parse_boxes, spawn_chat_list, spawn_stream};
use terminal::{STATUS_ERROR_KEEP, STATUS_KEEP, shift_enter_key, start};
use text::{
    LinkSpan, Look, bubble, bubble_height, cell_safe, ellipsize, joins_previous, letter_start,
    split_spacing_marks, wrap,
};
use tokio::sync::mpsc;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

// -- model -----------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct ChatEntry {
    mid: String,
    preview: String,
    last_time: i64,
    unread: u32,
    /// A group invitation we have not answered yet.
    invited: bool,
    /// LINE's notification setting for the chat is off.
    muted: bool,
    /// Newest message id (from the server's chat list or live).
    last_id: Option<String>,
    /// Newest message we have read.
    last_seen: Option<String>,
}

impl ChatEntry {
    fn from_row(r: ChatRow) -> Self {
        ChatEntry {
            mid: r.mid,
            preview: r.preview,
            last_time: r.last_time,
            unread: r.unread,
            invited: r.invited,
            muted: r.muted,
            last_id: r.last_message_id,
            last_seen: r.last_seen,
        }
    }

    /// Unread and not muted: floats above the other unpinned chats and is
    /// what the chat list's unread indicators and `u` lead to.
    fn wants_attention(&self) -> bool {
        self.unread > 0 && !self.muted && !self.invited
    }
}

/// Chat-list preview of a pending invitation.
fn invite_preview() -> String {
    format!(
        "Invitation · {}",
        keymap::with_keys(keymap::Ctx::ChatList, keymap::Cmd::Confirm, "to join or decline")
    )
}

impl ChatEntry {
    fn invitation(chat: &Chat) -> Self {
        ChatEntry {
            mid: chat.chat_mid.clone(),
            preview: invite_preview(),
            last_time: chat.created_time().unwrap_or(0),
            unread: 0,
            invited: true,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct UiMsg {
    id: String,
    from: String,
    time: i64,
    text: String,
    /// Kept for media and sticker messages so they can be fetched later.
    raw: Option<Message>,
    /// Id of the message this one quotes.
    reply_to: Option<String>,
    forwarded: bool,
    reactions: Vec<MessageReaction>,
    /// Unsent by its sender.
    unsent: bool,
    /// `deliveredTime`, the cursor for older history.
    delivered: i64,
    /// Composed by its sender (not a call record, album notice or bot card):
    /// sending it means they had the chat open, so they had seen what came before.
    written: bool,
    /// A text message: `text` is what its sender typed (and can be copied).
    plain: bool,
}

/// How we know a member has seen a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeenBy {
    /// Their read receipt covers it.
    Receipt,
    /// They sent a message after it.
    WroteLater,
    /// They reacted to it or to a later message.
    Reacted,
}

/// How far one member is known to have seen a chat (see [`App::read_state`]).
#[derive(Debug, Default)]
struct Seen {
    /// Newest message id their read receipts cover.
    receipt: Option<String>,
    /// Newest message id they wrote or reacted to.
    inferred: Option<(String, SeenBy)>,
}

impl UiMsg {
    fn media_kind(&self) -> Option<i64> {
        if self.unsent {
            return None;
        }
        self.raw
            .as_ref()
            .map(media_type)
            .filter(|t| matches!(*t, ct::IMAGE | ct::VIDEO | ct::AUDIO | ct::FILE | ct::STICKER))
    }

    /// Plays in mpv: video, audio and audio/video files. (Animations play
    /// in the viewer.)
    fn plays(&self) -> bool {
        let Some(raw) = self.raw.as_ref().filter(|_| !self.unsent) else {
            return false;
        };
        match media_type(raw) {
            ct::VIDEO | ct::AUDIO => true,
            ct::FILE => raw
                .content_metadata
                .get("FILE_NAME")
                .is_some_and(|n| is_motion_file(n)),
            _ => false,
        }
    }

    /// Its text is worth copying: what its sender typed, still there.
    fn copyable(&self) -> bool {
        self.plain && !self.unsent && !self.text.is_empty()
    }

    /// Has a picture we can draw (thumbnail / viewer).
    fn is_visual(&self) -> bool {
        matches!(self.media_kind(), Some(ct::IMAGE | ct::VIDEO | ct::STICKER))
    }
}

/// Where paging through older chats stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MoreChats {
    /// More may be there; the next page starts after this chat id.
    Ready(Option<String>),
    Loading(Option<String>),
    /// Every chat is listed.
    Done,
}

/// A row of the chat list: a listed chat (an index into `App::chats`) or,
/// while a search query is typed, a friend who has no chat listed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ListRow {
    Chat(usize),
    Friend(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Chats,
    Messages,
    Input,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Unread {
    After(String),
    Last(u32),
}

/// A loading slot.
enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

/// A downloaded original.
struct FullMedia {
    data: Vec<u8>,
    file_name: String,
    /// Drawn in the viewer (images, stickers; video shows its preview).
    picture: Option<Picture>,
    /// Set when the original is gone from LINE's server and `data` is the preview.
    note: Option<String>,
}

/// What to do once a download finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum After {
    Nothing,
    Save,
    Open,
    /// Open a file of a type that can run programs, the user having agreed
    /// (see [`runs_programs`]).
    OpenAnyway,
    /// Play it in mpv (videos, audio).
    Play,
}
/// Results of background work, delivered to the UI loop.
enum AppEvent {
    /// SIGTERM or SIGHUP: quit as `Ctrl-q` does (see [`spawn_signal_watch`]).
    Terminate,
    Chats(Vec<ChatEntry>),
    /// A page of older (inactive) chats and the cursor for the next page
    /// (`None`: that was the last).
    MoreChats(Result<(Vec<ChatEntry>, Option<String>), String>),
    Names(HashMap<String, String>),
    /// Profile/group picture paths, per mid; `None`: it has no picture.
    Pictures(HashMap<String, Option<String>>),
    /// Mids a name/picture lookup answered for this run.
    LookedUp(Vec<String>),
    /// A profile page fetched this picture path (`None`: no picture); the
    /// page itself follows with `Profile`.
    ProfilePicture(String, Option<String>),
    /// A rounded avatar, or `None` if it could not be fetched.
    Avatar(String, Option<image::DynamicImage>),
    History(String, Vec<Message>),
    /// Older history: chat, messages (oldest first), nothing older left?
    Older(String, Vec<Message>, bool),
    /// Messages decrypted on a retry: chat, the ones that opened, and whether
    /// any still wait for a key (or another batch remains).
    Decrypted(String, Vec<Message>, bool),
    Incoming(Box<Operation>),
    /// A named stream event (`fullSync`, …).
    Control(String, serde_json::Value),
    /// Sent: chat, how to show it, the message to store.
    Sent(String, Box<UiMsg>, Option<Box<Message>>),
    Status(String),
    /// LINE does not accept the login any more (why, for the log).
    LoginExpired(String),
    /// A search in a chat finished (see `find`).
    Found(Box<find::Found>),
    /// A one-shot device-location lookup, identified so stale results are ignored.
    CurrentLocation(u64, Result<location::Coordinates, location::LocationError>),
    /// Reverse-geocode result: request id and the address (if found).
    Geocoded(u64, Option<String>),
    /// Group members and invitees, per chat.
    Members(HashMap<String, (Vec<String>, Vec<String>)>),
    /// LINE's per-chat notification setting, per mid.
    Mutes(HashMap<String, bool>),
    Contacts(Vec<Contact>),
    Unsent(String, String, Result<(), String>),
    Left(String, Result<(), String>),
    Muted(String, bool, Result<(), String>),
    /// A new group, and who was invited.
    GroupCreated(Result<Chat, String>, Vec<String>),
    Invited(String, Vec<String>, Result<(), String>),
    Renamed(String, String, Result<(), String>),
    StickerPackages(Result<Vec<StickerPackage>, String>),
    EmojiPackages(Result<Vec<rune::EmojiPackage>, String>),
    StickerPic(String, Result<image::DynamicImage, String>),
    /// Preview of a local file in the attach dialog.
    FilePreview(String, Result<image::DynamicImage, String>),
    /// How far an upload is: its id, bytes sent, bytes in all.
    UploadProgress(u64, u64, u64),
    /// An upload finished: its id, why it failed.
    UploadDone(u64, Option<outbox::NotSent>),
    /// LINE answered a message (or never will): its outbox id, why it was not sent.
    SendDone(u64, Option<outbox::NotSent>),
    ServerSettings(Result<serde_json::Value, String>),
    ServerSettingSaved(&'static str, bool, Result<(), String>),
    MyProfile(Result<Profile, String>),
    ProfileChanged,
    /// How far the new profile cover's upload is: bytes sent, bytes in all.
    CoverProgress(u64, u64),
    /// The new profile cover was uploaded (or not).
    CoverSet(Result<(), String>),
    /// Re-check timed things (typing indicators).
    Tick,
    /// A read receipt request ended.
    Receipt(receipts::Send, receipts::Outcome),
    /// Inline picture and the QR codes in it.
    Thumb(String, Result<(image::DynamicImage, Vec<String>), String>),
    Full(String, Result<Downloaded, String>),
    /// The viewer's animation decoded a new frame for this message.
    AnimFrame(String),
    Profile(String, Result<Box<ProfileLoaded>, String>),
    /// Pending group invitations (added to the chat list); `true` when it
    /// is the complete list.
    Invitations(Vec<Chat>, bool),
    /// An invitation was answered: chat, accepted?, outcome.
    InviteAnswered(String, bool, Result<(), String>),
    /// LINE refused our reaction: message, the reaction we had before, the
    /// one we tried, and why.
    ReactionFailed(String, Option<ReactionKind>, Option<ReactionKind>, String),
    /// A background load failed: it is queued to be tried again.
    Failed(Job, String),
    /// A plugin was compiled (or not): start it.
    PluginLoaded(Box<plugins::Loaded>),
    /// Plugins answered events (their threads run them): collect the replies.
    PluginReplies,
    /// These plugin directories changed on disk (hot reload).
    PluginFiles(Vec<String>),
    /// A Git install or update made progress or ended.
    PluginInstall(plugin_ui::InstallEvent),
    /// A thread other than this one panicked (see [`guard`]).
    Panicked,
}

struct App {
    client: Client,
    me: String,
    tx: mpsc::UnboundedSender<AppEvent>,
    /// Local message store.
    store: Store,
    prefs: Prefs,
    /// `--no-read-receipts` given: never send them this run.
    no_read_receipts_flag: bool,
    /// The user's shortcuts (Settings › Shortcuts), as stored.
    keys: keymap::Keymap,
    /// `--default-keys` given: keys answer with the defaults this run.
    default_keys: bool,
    /// What in the stored shortcuts could not be used (shown in Settings ›
    /// Shortcuts until they are next changed).
    key_problems: Vec<String>,
    /// The file the shortcuts are also kept in (`keys.json`), if any.
    keys_file: Option<shortcuts::KeysFile>,
    /// The user's own theme (`theme.json`), if there is a place for it.
    theme_file: Option<PathBuf>,
    /// What in it could not be used (shown in Settings › Chats).
    theme_problems: Vec<String>,
    /// The last search in a chat: (chat, query), offered again there.
    last_find: Option<(String, String)>,
    /// The open overlay, if any.
    modal: Option<Modal>,
    /// The screen `modal` was opened from (Settings), shown again once it
    /// closes (`settle_modal`).
    modal_parent: Option<Box<Modal>>,
    /// Friends: mid → name (for pickers).
    contacts: HashMap<String, String>,
    /// Group members / pending invitees, per chat.
    members: HashMap<String, Vec<String>>,
    invitees: HashMap<String, Vec<String>>,
    /// Per chat: reader → newest message id they have read.
    read_marks: HashMap<String, HashMap<String, String>>,
    /// Per chat: who is typing, until when.
    typing: HashMap<String, (String, std::time::Instant)>,
    uploads: Vec<attach::Upload>,
    /// Messages on their way, and those that were not sent (see `outbox`).
    outbox: Vec<outbox::Outgoing>,
    /// The id of the last message or upload sent (`App::next_send_id`).
    last_send: u64,
    /// The sticker and emoji pickers' pictures (see `STICKER_CACHE_BYTES`).
    sticker_pics: PicCache<Picture>,
    /// Owned LINE emoji packages, as last fetched (cached in the store).
    emoji_packs: Vec<rune::EmojiPackage>,
    /// The file browser's previews (see `PREVIEW_CACHE_BYTES`).
    file_previews: PicCache<Picture>,
    server_settings: Option<Load<serde_json::Value>>,
    /// Our name and status message, for the settings page.
    my_profile: Option<Load<(String, String)>>,
    /// Chats whose newest message is not in the store (fetch on open).
    stale: HashSet<String>,
    /// Chats that may have missed messages after a `fullSync` (fetch on open).
    resync: HashSet<String>,
    older_loading: HashSet<String>,
    /// Chats whose whole history is loaded.
    no_older: HashSet<String>,
    /// The conversation is scrolled to its oldest loaded row.
    at_top: bool,
    /// Boundary between read and unread messages in one chat.
    unread_divider: Option<(String, Unread)>,
    /// Scroll the divider into view after the unread chat is opened.
    jump_unread: bool,
    /// The terminal has focus (for notifications and read receipts: what
    /// arrives while you are away is marked read when you come back).
    focused: bool,
    chats: Vec<ChatEntry>,
    /// The chat list is filtering its entries.
    searching: bool,
    /// Name or participant query shown in the chat-list search field.
    chat_query: TextInput,
    /// Chat mids pinned in the active pin list, in display order.
    pinned: Vec<String>,
    /// The active pin list's name, when the account has more than one
    /// (shown on the pinned divider).
    pin_list: Option<String>,
    list: ListState,
    /// Paging through older chats (selecting the last chat loads more).
    more_chats: MoreChats,
    names: HashMap<String, String>,
    /// When a name lookup was last started, per mid (retried after `NAME_RETRY`).
    name_requests: HashMap<String, std::time::Instant>,
    /// Mids drawn without a known name (or, for avatars, not looked up this
    /// run) since the last lookup round.
    name_misses: std::cell::RefCell<HashSet<String>>,
    /// Mids whose name and picture were looked up this run: what the store
    /// remembers of the others may be stale (or missing), so drawing them
    /// asks once.
    looked_up: HashSet<String>,
    /// Picture paths learned with names, per mid.
    picture_paths: HashMap<String, String>,
    /// Avatars beside names, per mid.
    avatars: HashMap<String, Load<Avatar>>,
    /// Pictures (thumbnails, avatars) waiting to download, on-screen first.
    media: FetchQueue<MediaKey, MediaStart>,
    messages: HashMap<String, Vec<UiMsg>>,
    loading: HashSet<String>,
    /// Chats with a decryption retry running (see `Job::Decrypt`).
    decrypting: HashSet<String>,
    /// Chats whose messages needed a retry while that pass was running.
    decrypt_again: HashSet<String>,
    open: Option<String>,
    focus: Focus,
    input: TextInput,
    /// Lines scrolled up from the bottom of the conversation.
    scroll: usize,
    status: String,
    /// The status message as last drawn, and since when (see `expire_status`).
    status_since: Option<(String, Instant)>,
    next_location_request: u64,
    /// Monotonic counter for reverse-geocode requests.
    next_geocode_request: u64,
    quit: bool,
    accounts_dir: Option<PathBuf>,
    session_path: Option<PathBuf>,
    next_session: Option<PathBuf>,
    add_account: bool,
    /// LINE refused the login for good: only a new QR login helps.
    login_expired: bool,
    /// The question whether to log in again waits for a quiet moment.
    ask_login: bool,
    /// Why the login again before this start failed, for that question.
    login_failure: Option<String>,
    /// Quit to log in again by QR code.
    relogin: bool,
    /// Selected message (index into the open chat's messages).
    sel: Option<usize>,
    /// Inline pictures, per message id (see `THUMB_CACHE_BYTES`).
    thumbs: PicCache<Picture>,
    full: HashMap<String, Load<FullMedia>>,
    /// Downloaded originals in `full`, least recently used first (see `FULL_CACHE_BYTES`).
    full_lru: Vec<String>,
    /// Actions waiting for a full download, per message id.
    pending: HashMap<String, After>,
    /// Message id shown in the media viewer.
    viewer: Option<String>,
    /// The animation playing in the viewer.
    anim: Option<anim::Player>,
    /// Profile pages, newest on top (back pops one).
    profile: Vec<String>,
    /// Selected member on the open profile page (`None`: the buttons).
    profile_sel: Option<usize>,
    /// Highlighted button on the open profile page.
    profile_btn: usize,
    profiles: HashMap<String, Load<ProfileData>>,
    /// QR codes found in pictures, per message id.
    qr: HashMap<String, Vec<String>>,
    /// How pictures are drawn with text when there is no image protocol.
    cell_mode: CellMode,
    /// The terminal's image protocol (full resolution), if it has a usable one.
    picker: Option<Picker>,
    /// Ask the terminal loop to fully redraw (clears leftover graphics).
    needs_clear: bool,
    /// Index into `THUMB_SIZES`.
    thumb_size: usize,
    /// Scroll the selected message into view on the next draw.
    follow_sel: bool,
    /// Where things were drawn last frame, for mouse clicks.
    hit: HitAreas,
    /// Message id the next text message replies to.
    replying: Option<String>,
    /// The message lines of chats other than the open one: switching chats
    /// puts the line away with its chat, so a draft never goes to another.
    drafts: HashMap<String, Draft>,
    /// The key being handled came in a burst of keys: a paste typed out by a
    /// terminal without bracketed paste. Its Enters are line breaks, not sends.
    pasting: bool,
    /// The modifier keys down right now, each side on its own (reported only
    /// with the full keyboard protocol): `keymap::held` follows them.
    held_keys: Vec<crossterm::event::ModifierKeyCode>,
    /// Loads that failed, waiting to be tried again.
    retry: RetryQueue,
    /// Read receipts not acknowledged yet (see `receipts.rs`); mirrored in
    /// the store's `pending_receipts`.
    receipts: Receipts,
    /// Read receipt requests in flight, by ticket (aborted when receipts
    /// are turned off).
    receipt_tasks: HashMap<u64, tokio::task::AbortHandle>,
    /// Requests started, instead of sending them (tests).
    #[cfg(test)]
    sent_receipts: Vec<receipts::Send>,
    /// The last write to the local store that failed, for the status line.
    store_failure: std::cell::RefCell<Option<String>>,
    /// Installed plugins (none until `start_plugins`; see `plugins/`).
    plugins: plugins::Plugins,
    /// The Git install or update running (one at a time), as Settings shows it.
    plugin_job: Option<String>,
    /// Newer releases that Git-installed plugins do not follow (pinned or
    /// out of range), by plugin id, from the last check.
    plugin_available: HashMap<String, String>,
}

/// An unsent message line, kept per chat.
struct Draft {
    input: TextInput,
    replying: Option<String>,
}

/// Store key prefix of draft texts (a `cache.` key: wiped with the chats).
const DRAFT_KEY: &str = "cache.draft.";

/// The composer grows with its text up to this many rows (and a third of the screen).
const INPUT_MAX_ROWS: u16 = 10;

/// Screen areas from the last frame.
#[derive(Default)]
struct HitAreas {
    /// Inside the chat list's border.
    chats: Rect,
    /// The chat list's "unread above / below" indicators (click: jump there).
    unread_above: Option<Rect>,
    unread_below: Option<Rect>,
    /// Inside the conversation's border.
    conv: Rect,
    input: Rect,
    viewer: Option<Rect>,
    /// The conversation's title row (click: chat profile).
    conv_title: Rect,
    /// Visible message headers: row and sender (click: their profile).
    heads: Vec<(u16, String)>,
    profile: Option<Rect>,
    profile_buttons: Vec<(Rect, ProfileAction)>,
    /// Visible member rows on a group profile.
    profile_rows: Vec<(u16, usize)>,
    /// Links on screen (conversation or viewer) and where they are.
    links: Vec<(Rect, String)>,
    /// Visible messages: rows `y0..y1` belong to message index `i`.
    msgs: Vec<(u16, u16, usize)>,
    /// Visible reaction lines and the message whose reactions they show.
    reactions: Vec<(u16, String)>,
    /// The open overlay's box.
    modal: Option<Rect>,
    /// Overlay rows: screen row and item index.
    modal_rows: Vec<(u16, usize)>,
    /// A confirmation's buttons: area and whether it is the "yes" one.
    confirm_buttons: Vec<(Rect, bool)>,
}

impl HitAreas {
    /// Forget the chat list's areas (it is not drawn).
    fn clear_list(&mut self) {
        self.chats = Rect::default();
        self.unread_above = None;
        self.unread_below = None;
    }

    /// Forget the conversation's and the message line's areas (not drawn).
    fn clear_chat(&mut self) {
        self.conv = Rect::default();
        self.conv_title = Rect::default();
        self.input = Rect::default();
        self.msgs.clear();
        self.heads.clear();
        self.links.clear();
        self.reactions.clear();
    }
}

/// One row of the conversation pane.
enum Row {
    Text(Line<'static>),
    Reaction {
        id: String,
        line: Line<'static>,
    },
    /// Top row of an inline thumbnail `h` rows high.
    Image {
        id: String,
        w: u16,
        h: u16,
        right: bool,
    },
    /// Rows covered by a thumbnail.
    Pad,
}

// -- helpers ---------------------------------------------------------------------------

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// -- start-up ----------------------------------------------------------------------------

impl App {
    /// A fresh app showing what the store already knows.
    fn new(client: Client, me: String, tx: mpsc::UnboundedSender<AppEvent>, store: Store) -> App {
        let prefs = Prefs::load(&store);
        theme::apply(prefs.theme);
        let (keys, key_problems) = shortcuts::load(&store);
        for problem in &key_problems {
            tracing::warn!("shortcuts: {problem}");
        }
        keymap::install(keys.clone());
        let store_for_plugins = store.clone();
        let mut app = App {
            client,
            me,
            tx,
            thumb_size: prefs.thumb_size,
            store,
            prefs,
            no_read_receipts_flag: false,
            keys,
            default_keys: false,
            key_problems,
            keys_file: None,
            theme_file: None,
            theme_problems: Vec::new(),
            last_find: None,
            modal: None,
            modal_parent: None,
            contacts: HashMap::new(),
            members: HashMap::new(),
            invitees: HashMap::new(),
            read_marks: HashMap::new(),
            typing: HashMap::new(),
            uploads: Vec::new(),
            outbox: Vec::new(),
            last_send: 0,
            sticker_pics: PicCache::new(STICKER_CACHE_BYTES),
            emoji_packs: Vec::new(),
            file_previews: PicCache::new(PREVIEW_CACHE_BYTES),
            server_settings: None,
            my_profile: None,
            stale: HashSet::new(),
            resync: HashSet::new(),
            older_loading: HashSet::new(),
            no_older: HashSet::new(),
            at_top: false,
            unread_divider: None,
            jump_unread: false,
            focused: true,
            chats: Vec::new(),
            searching: false,
            chat_query: TextInput::default(),
            pinned: Vec::new(),
            pin_list: None,
            list: ListState::default(),
            more_chats: MoreChats::Ready(None),
            names: HashMap::new(),
            name_requests: HashMap::new(),
            name_misses: Default::default(),
            looked_up: HashSet::new(),
            picture_paths: HashMap::new(),
            avatars: HashMap::new(),
            media: FetchQueue::default(),
            messages: HashMap::new(),
            loading: HashSet::new(),
            decrypting: HashSet::new(),
            decrypt_again: HashSet::new(),
            open: None,
            focus: Focus::Chats,
            input: TextInput::default(),
            scroll: 0,
            status: String::new(),
            status_since: None,
            next_location_request: 1,
            next_geocode_request: 1,
            quit: false,
            accounts_dir: None,
            session_path: None,
            next_session: None,
            add_account: false,
            login_expired: false,
            ask_login: false,
            login_failure: None,
            relogin: false,
            sel: None,
            thumbs: PicCache::new(THUMB_CACHE_BYTES),
            full: HashMap::new(),
            full_lru: Vec::new(),
            pending: HashMap::new(),
            viewer: None,
            profile: Vec::new(),
            profile_sel: None,
            profile_btn: 0,
            profiles: HashMap::new(),
            qr: HashMap::new(),
            cell_mode: CellMode::Quadrant,
            picker: None,
            anim: None,
            needs_clear: false,
            follow_sel: false,
            hit: HitAreas::default(),
            replying: None,
            drafts: HashMap::new(),
            pasting: false,
            held_keys: Vec::new(),
            retry: RetryQueue::default(),
            receipts: Receipts::default(),
            receipt_tasks: HashMap::new(),
            #[cfg(test)]
            sent_receipts: Vec::new(),
            store_failure: Default::default(),
            plugins: plugins::Plugins::new(store_for_plugins, None, false, keymap::CORE_COMMANDS),
            plugin_job: None,
            plugin_available: HashMap::new(),
        };
        app.receipts = Receipts::load(app.store.pending_receipts().unwrap_or_default());
        app.reload_pins();
        app.load_emoji_packages();
        app.load_outbox();
        for (key, text) in app.store.values_with_prefix(DRAFT_KEY).unwrap_or_default() {
            let input = TextInput::from(text);
            let mid = key[DRAFT_KEY.len()..].to_owned();
            app.drafts.insert(
                mid,
                Draft {
                    input,
                    replying: None,
                },
            );
        }
        // Chat list, names and friends from the last run, before any request.
        for row in app.store.chats().unwrap_or_default() {
            if !row.name.is_empty() {
                app.names.insert(row.mid.clone(), row.name.clone());
            }
            if let Some(p) = row.picture.clone().filter(|p| !p.is_empty()) {
                app.picture_paths.insert(row.mid.clone(), p);
            }
            app.chats.push(ChatEntry::from_row(row));
        }
        for c in app.store.contacts().unwrap_or_default() {
            app.contacts.insert(c.mid.clone(), c.name().to_owned());
            app.names
                .entry(c.mid.clone())
                .or_insert_with(|| c.name().to_owned());
            if let Some(p) = c.picture() {
                app.picture_paths.entry(c.mid.clone()).or_insert(p);
            }
        }
        // Everyone seen before, friends or not (group members), from earlier runs.
        for u in app.store.users().unwrap_or_default() {
            if !u.name.is_empty() {
                app.names.entry(u.mid.clone()).or_insert(u.name);
            }
            if let Some(p) = u.picture.filter(|p| !p.is_empty()) {
                app.picture_paths.entry(u.mid).or_insert(p);
            }
        }
        // Messages left sealed by an earlier run may open with the keys this
        // session loaded: retry them without waiting for their chat to open.
        for chat in app.store.undecrypted_chats().unwrap_or_default() {
            app.retry_decryption(&chat);
        }
        // Previews from history already in the store, not from the last run's
        // (possibly sealed, or differently worded) chat rows.
        app.previews_from_store();
        app.sort_chats(None);
        if !app.list_rows().is_empty() {
            app.list.select(Some(0));
        }
        app
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match start().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            // Displayed, not debug-printed: these messages tell the user what to do.
            eprintln!("rune-tui: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
