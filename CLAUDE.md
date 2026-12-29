# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

`rune` is an unofficial Rust client for LINE that speaks the protocol of the
LINE **Chrome extension** (`CHROMEOS` 3.7.2): a library (`src/`), a terminal chat
app (`src/bin/rune-tui/`, feature `tui`) and a dev CLI (`examples/cli.rs`).
The reference implementation is OkLine (Python, github.com/NiceDayZc/OkLine);
`docs/PROTOCOL.md` records every protocol fact with its provenance — keep it
updated, and keep the README's status table honest about what is live-verified
vs. mock-tested.

## Commands

```sh
cargo build                                    # library + CLI example
cargo build --release --features tui --bin rune-tui   # quick to rebuild; shipped builds use the slower `dist` profile
cargo clippy --all-targets --features tui      # kept at zero warnings
cargo fmt                                      # rustfmt.toml: max_width = 110
cargo test --features tui                      # unit, mock-gateway, UI (no network, no ltsm.wasm: FakeSigner)
cargo test --features tui,ltsm-tests          # + the tests that run ltsm.wasm (signing vectors, E2EE, QR login)
cargo test --test client_mock must_refresh     # one integration test by name filter
cargo test --lib media::                       # unit tests of one module
cargo test --features tui plugins::            # plugin host: discovery, lifecycle, sandbox failures
(cd plugin-sdk && cargo test)                  # plugin API crate (not built by the commands above)
(cd plugins/snippets && cargo test)            # the sample plugin's logic, natively
(cd vendor/crossterm && cargo test --lib --features event-stream --target-dir ../../target/vendor modify_other_keys)  # rune's crossterm patch
scripts/plugin.sh build plugins/snippets       # rebuild snippets.wasm (host tests use it; needs wasm32-unknown-unknown)
make install [PREFIX=~/.local] [DESTDIR=]      # `dist` profile (thin LTO, stripped; target/dist): rune-tui + man page + desktop entry + icon (packaging/); make uninstall
make dist                                      # scripts/dist.sh: dist/rune-tui-<target>.tar.gz + .sha256 (stripped)
make check                                     # all of the above checks: fmt, clippy, every crate's tests
./install.sh --archive dist/rune-tui-<target>.tar.gz --prefix /tmp/p   # the prebuilt installer, offline; --uninstall
```

Workflow actions are pinned to full commit SHAs with the version in a comment (`@<sha> # v7.0.1`);
update both together (Dependabot does, `.github/dependabot.yml`, except `dtolnay/rust-toolchain`, which
tracks its `stable` branch). Dependabot also proposes Cargo updates for the three lockfiles (rune,
`plugin-sdk`, `plugins/snippets`; never crossterm, which is vendored). `.github/workflows/advisories.yml`
checks those lockfiles against RustSec with cargo-deny (`deny.toml`) on every PR and push and daily;
an advisory that does not apply goes in `deny.toml`'s `ignore` with its reason. Releases: a pushed tag `vX.Y.Z` (must equal `Cargo.toml`'s version; a `-suffix` makes it a pre-release) runs `.github/workflows/release.yml`:
native builds for x86_64/aarch64 Linux (Ubuntu 22.04: glibc 2.35) and macOS (11.0+), each test-installed
with `install.sh`, published with `SHA256SUMS` and `install.sh`. Archive names carry no version (so
`releases/latest/download/` works); their folder is a prefix tree made by `make install PREFIX= DESTDIR=…`,
so `install.sh` (POSIX sh, also BSD tools — keep it so; `shellcheck -s sh`) and `make install`/`uninstall`
install the same files. `install.sh` checks the checksum, member paths and `--version` before touching
the prefix, renames files into place, and never touches the data dirs (`~/.local/share/rune` is also
`$PREFIX/share/rune` for the default prefix: never install there). Windows (x86_64-pc-windows-msvc,
`+crt-static`) is built on `windows-latest`: `scripts/dist.sh` packs `rune-tui-<target>.zip` (no `make
install` there; `packaging/README-windows.txt` goes in it) and `install.ps1` (Windows PowerShell 5.1, ASCII
only) is its installer — same checks as `install.sh`, prefix `%LOCALAPPDATA%\Programs\rune`, adds `bin` to the
user PATH via `HKCU\Environment`, refuses a prefix inside the data dirs. Windows has no 0600/0700: secret
files rely on the profile folders' ACLs (the user accepted that); `cfg(unix)` permission code stays
Unix-only. Check Windows from Linux with `cargo check --target x86_64-pc-windows-gnu` (a cross C compiler
is needed for aws-lc-sys/SQLite, e.g. `zig cc`; set `AWS_LC_SYS_NO_JITTER_ENTROPY=1` there).

`packaging/rune-tui.1` is the man page: a test (`cli::tests::man_page_lists_every_option`) fails when
an option in `cli::USAGE` is missing from it. The default session is `cli::session_path`:
`rune::dirs::data()/accounts/<serialized-display-name>/session.json`, paired with
`session.db`; `cli::session_path` is only the legacy bootstrap path used when no
account exists. `src/dirs.rs` is the one place that knows per-platform folders —
XDG on Unix, `%LOCALAPPDATA%`/`%APPDATA%` on Windows, an absolute `XDG_*` wins everywhere; never read
`HOME` elsewhere). The data and `accounts` directories are created 0700 at every
start, before the `ltsm.wasm` check. Existing `session.json` files are migrated
into account directories on first use; the active account is remembered under
`accounts/active-account`.

Tests that run `ltsm.wasm` (`tests/ltsm.rs`, `e2ee::key_cache_tests`, QR login in `client_mock`) carry
`#[cfg_attr(not(feature = "ltsm-tests"), ignore = "needs ltsm.wasm")]`: without the feature they are
reported as ignored. Every other test builds its client with `Client::with_signer(…, FakeSigner)` (the
TUI's `test_support::test_client`) and must not need the file; mocks compare `x-hmac` with
`FakeSigner::signature`. CI runs with `ltsm-tests` when it can get the 3.7.2 wasm.

Opt-in (`#[ignore]`) tests need a real logged-in `session.json` (never committed)
because `ltsm.wasm` rejects made-up mids — real-format mids are MAC-protected:

```sh
RUNE_SESSION=session.json cargo test --test e2ee_lifecycle -- --ignored
RUNE_SESSION=session.json cargo test --test media_mock -- --ignored
RUNE_SESSION=session.json RUNE_TEST_GROUP=<group mid> cargo test --test e2ee_mock -- --ignored
OKLINE_LTSM_DIR=<OkLine>/okline/ltsm cargo test --test ltsm v1_interop -- --ignored   # needs node
```

Running things against the real account: `cargo run --release --example cli -- <cmd>`
(`login`, `whoami`, `chats`, `recent`, `watch [REV]`, `call METHOD JSON`, `download`, `cover`, `albums`,
`send-image`, …) and `./target/release/rune-tui [--no-read-receipts] [--log rune.log] session.json`
(`--help` lists the options; unknown ones are refused).
Anything that sends messages, marks chats read (opening a chat in the TUI does,
unless `--no-read-receipts`) or registers group keys is visible to other people.

Dev profile builds all dependencies with `opt-level = 2` because Cranelift compiling
the 2.3 MB wasm unoptimized takes ~15 s per `Ltsm::new()`.

## Architecture

**Signing / crypto via LINE's own wasm.** Every gateway request needs an
`X-Hmac` computed inside LINE's `ltsm.wasm`, which is never shipped: `src/ltsm/locate.rs` finds the
user's own copy at run time (`$RUNE_LTSM`, `~/.local/share/rune/`, `./assets/` — gitignored, the `ltsm-tests` use it —
then installed Chrome-family extensions), accepting only sha256 `58bb4e18…`; `rune-tui` shows `WasmProblem::help` and exits without it.
`src/ltsm/runtime.rs` hosts it in wasmtime by re-implementing the 40 minified
Emscripten imports from `ltsmSandbox.js` (`a.a`…`a.N`): syscall stubs,
`EM_ASM` random snippets (addresses hard-coded), a fake `window.location.origin`,
Embind class/method registration and a small `emval` table. `src/ltsm/mod.rs`
is the typed API (`hmac`, Curve25519 keys, ECDH channels, V1/V2 Letter
Sealing, keychain unwrap/export). The import mapping is specific to this wasm
build — a new `ltsm.wasm` means re-deriving it. Byte-exactness is pinned by
`tests/fixtures/hmac_vectors.json` (from `scripts/gen_hmac_vectors.js`, run
against OkLine's Node bridge). `Ltsm::new` keeps the compiled module in
`~/.cache/rune/ltsm.compiled` (`src/ltsm/cache.rs`): wasmtime runs that code unchecked, so it is loaded only
from a 0600 file of this user whose checksums match the wasm and the code, read into memory first; anything
else is compiled again and replaced. After a trap, `invoke` drops emval handles
created during the call (C++ destructors never run).

**Request path.** `Client` (cheap `Clone`, `Arc<Transport>`) → `Transport::call`:
`POST /api/<ns>/thrift/<Ns>/<Svc>/<method>` with a JSON array of positional args,
signed over the exact bytes sent (`Transport`'s `signer::Signer`: `LtsmSigner` for `Client::new`/`with_tokens`,
any signer for `Client::with_signer`; the client's one `Ltsm` sits in `signer::SharedLtsm`, loaded on first use
for `with_signer` clients, and internal E2EE/login code reaches it through `Client::in_ltsm`), re-signed on every
retry/replay because the key depends on the access token. Retries (5xx, network errors, retryable API
errors; `Config::max_retries`) wait `Config::retry_base_delay`, doubled per retry up to
`MAX_RETRY_DELAY`, each wait randomised to half to all of it. Responses must be `{"message":"OK","data":…}`;
errors carry an outer gateway code wrapping an inner `TalkException` code (`error.rs::parse_error`). TalkException 119 →
`/api/auth/tokenRefresh` → replay
once; token changes are broadcast on a `watch` channel (`subscribe_tokens`) so
callers persist `Session`. int64s often arrive as JSON strings — models use
lenient deserializers and keep unknown fields in `extra`.

**Letter Sealing (`src/e2ee.rs`).** Keys only arrive with the keychain at QR
login (`auth.rs` unwraps and exports them into `Session.e2ee_keys`). 1:1 uses
`negotiateE2EEPublicKey`; groups use a shared key unwrapped per member (and
registered via `registerE2EEGroupKey` if missing). `send_message` sends plain
first; TalkException 82 marks the chat sealed and re-sends sealed. Decrypt
never mutates its input and returns typed `E2eeErrorKind` failures; the event
stream attaches failures to `Operation::e2ee_error` instead of dropping events.
The server stops serving retired public keys, so our own keys' public halves
are served locally.

**Media (`src/media.rs`).** Everything follows the extension code bundled in
`ltsmSandbox.js` (minified names cited in comments). OBS requests use an
encrypted access token (`acquireEncryptedAccessToken(2)`) plus
`X-Line-Application`, no `X-Hmac`; the token is cached and fetched once for all concurrent downloads (re-fetched only when the token a request used is refused), and blob crypto runs in `spawn_blocking`. Public `DOWNLOAD_URL`/`PREVIEW_URL` (sender-chosen) are
fetched only from `https` URLs with a host name, never an IP literal (`transport::is_public_https`;
the configured OBS origin is exempt, which the mock tests rely on), through `Transport::untrusted_http`
(`transport::untrusted_client`: no proxy, `PinnedResolver` refuses a name if any A/AAAA answer fails
`is_public_ip` and the connection goes to exactly the checked addresses, every redirect re-checked);
every body goes through `media::read_body` with a size cap;
the reqwest client's redirect policy keeps token-bearing (gateway/OBS) requests on LINE hosts.
Sealed media: HKDF/AES-CTR/HMAC blob (`tests/fixtures/blob_vectors.json`, generated
by `scripts/gen_blob_vectors.js`
from the extension's WebCrypto algorithm), uploaded to `/r/talk/em{i,v,a,f}/reqid-…`;
the server's `x-obs-oid` header becomes `OID`; `ENC_KM`/`FILE_NAME` move inside
the ciphertext. `determineMediaMessageFlow` decides sealed (V2) vs plain (V1).
`src/exif.rs` scrubs metadata losslessly from images sent as originals; a file it
cannot parse (`scrub` → `None`) is re-encoded, never sent with its metadata.

Uploads (`src/upload.rs`): `ObsPost` is a body of known length counted by a `Meter` as the connection takes
it; `send_media_with_progress`/`set_profile_cover_with_progress` report `(sent, total)`, a retry with a new
token takes its bytes back. A redirected upload is an error (the body cannot be replayed). In the TUI reports
pass through `attach::per_percent` → `AppEvent::UploadProgress`/`CoverProgress`.

**Timeline / albums (`src/timeline.rs`, `src/album.rs`).** `/api/timeline/`
gateway calls and `/r/myhome/` OBS objects use a channel token (`issueChannelToken("1341209850")`) instead of the
encrypted access token;
the gateway serves only `getCover`/`updateCover`/`homeId`. Albums have no
API: album posts (content type 16, `serviceType` `AB`) are parsed from
chats, and their photos come from `/r/album/a/{oid}` with the channel token
plus `X-Line-Mid: <chatId>` (found live; `download_media` handles them).

**Events (`src/events.rs`).** SSE `GET /api/operation/receive` with a `localRev`
cursor; reconnect backoff, 30 s silence watchdog (server pings every 20 s),
auto-decrypt, `note_operation` cache invalidation. Futures must stay `Send`
(a test asserts it) so the stream can be `tokio::spawn`ed.

**Typed ops (`src/ops.rs`).** `Operation::event()` decodes `param1..3` into
`OpEvent` (read marks, unsend, reactions, membership…); layouts were read off
the live stream and are tabled in PROTOCOL.md. Message ids compare numerically (`message_id_cmp`).

**Store (`src/store.rs`, feature `store`, bundled SQLCipher).** Chats, decrypted
messages (JSON of `Message`), contacts, `users` (last-seen name/status/picture/cover/members
of any mid, friend or not — names and profile pages load from it first), `read_marks`
(newest position per reader) and `read_log` (when each position was first read, op 55's
`createdTime`; newest 200 per reader kept), `images`
(profile pictures and covers by picture path / cover OBS path, pruned to 256 MB at
start), `pending_receipts`, `meta` key/values
(`stream_rev`, `owner`, `setting.*`, `cache.*`). (Media files are not in the store: opening or playing
anything — profile picture, cover, message media, sticker animation, notification icons — writes to `~/.cache/rune/view`, owner-only via `private_view_dir`;
only `s` writes to `~/Downloads/rune` and `/save PATH` to the path given, through `safe_file_name` /
`write_new`, which never replace an existing file; opening a file `runs_programs` flags — launchers,
scripts, executables, installers, by the name as written — asks first, `Action::OpenAnyway`.) Created 0600; `bind_account`
wipes another account's chat data but preserves every profile's pins. `profiles`
stores account names and last-use times. Pins live in named pin lists (`pin_profiles`, schema 3): each account has ≥1,
exactly one `active`, and the
pin methods act on the bound account's active list; pins are ordered per list.
Account profiles and pin lists are separate concepts.
`message_search` (schema 4) is an FTS5 `trigram` index over searchable text messages (decrypted, not unsent,
plain numeric id — its rowid is `id_num`, which `VACUUM` cannot renumber), external content (the
`message_search_source` view, so no copy of the text), kept in step by triggers on `messages` (a test runs
FTS5's `integrity-check`) with `secure-delete` on; `wipe_messages` empties it with `delete-all` while its
delete trigger is dropped. `search_messages` uses it for queries of ≥ 3 characters found in < 2000 messages,
else scans the chat newest first; matches are re-checked with `str::to_lowercase`. Benchmark:
`cargo test --release --features tui --lib search_speed -- --ignored --nocapture`.
`apply(op)` folds an operation in and advances
the stream position (never backwards) in one transaction: internal `*_in(&Connection, …)` helpers
let it combine the per-table writes. The chat-list preview (`chats.preview`) is derived from the
newest stored message (`newest_messages`) at start-up, after the server's chat list is merged and when
a chat's history lands, unless the chat points at a newer message the store does not hold: previews
describe history already here (decrypted, current wording) rather than whatever an earlier run left.
Writes are idempotent by message id, and a
sealed re-fetch never overwrites an already decrypted copy (`keep_decrypted`, which keeps
the fresh copy's reactions); `undecrypted_messages`/`undecrypted_chats` find rows still
sealed or carrying an `e2ee_error` for the TUI's decryption retries. Store calls block (SQLite, one shared connection): code inside a tokio task goes through
`Store::run` (the blocking pool), as session file I/O there goes through `Session::{load,save}_async`. File-backed stores run
with `secure_delete`; `clear` and an account switch checkpoint the WAL so deleted messages leave
no copy.

**Sealed sessions and the encrypted store (`src/session.rs`, `src/keychain.rs`, `src/private_files.rs`,
`Store::open_protected`).** `Session::save` writes
`{"format":"rune-sealed-session","version":1,"keychainEntry","nonce","ciphertext"}`: the session JSON
under AES-256-GCM (AAD binds the entry name) with a random 32-byte key filed in the system keychain
(`keyring` 4, service `rune`, account `session-key-<hex>`); `Session::load` reads that or the old plain
JSON. `SessionKeys` remembers keys once used (a later save never needs the keychain, and a sealed file is
never rewritten plain); one save at a time so concurrent first saves share one key. No keychain
(`KeychainError::Unavailable`: no store, no D-Bus/Secret Service, `RUNE_NO_KEYCHAIN`) → plain 0600 file and
`Protection::Plain { why }`; a locked/refusing keychain is `Failed`, never a reason to write plain over a
sealed file. A sealed file whose key is missing is `Error::Keychain`, never NotFound (that would log in
again). The store is SQLCipher (`rusqlite` feature `bundled-sqlcipher-vendored-openssl`: OpenSSL is built
from source, which needs Perl) keyed with a raw 32-byte key (`PRAGMA key = "x'…'"`) from keychain entry
`store-key` (one per user, so moved stores open); `open_protected` encrypts a plain file in place
(`sqlcipher_export` into `<db>.encrypting`, `quick_check`, rename; the old `-wal`/`-shm` removed first),
opens plain with `Protection::Plain` where the keychain gives no key, and refuses an encrypted file whose
key is missing or wrong (`Error::Keychain`); `cipher_log_level = NONE` keeps SQLCipher off the terminal.
The TUI keeps the login in the store's `login` table (`Store::{session,save_session}`; `clear` and an
account switch keep it): `find_login` moves a `session.json` in and deletes it with its key, except a
sealed one into an unencrypted store; `--no-store` keeps the login in the file (`LoginHome::File`).
Tests never touch the system keychain: they use `SessionKeys::new(MemoryKeychain/NoKeychain)` and
`open_protected(…, &MemoryKeychain)`; the `#[ignore]`d `system_keychain` tests use the real one (CI runs
them on all three systems, Linux under `dbus-run-session` with gnome-keyring). The TUI seals a plain
session file at start (`seal_plain_session`, `--no-store`), makes the session/store/-wal/-shm
owner-only (`make_secret_files_private`) and says once how the login is kept (`protection_notice`,
`cache.session-protection`).

**Timed refresh.** `Client::run_token_refresher` sleeps in ≤60 s slices
against the wall clock until shortly before the token's refresh time, and
restarts its wait whenever `subscribe_tokens` fires.

**TUI (`src/bin/rune-tui/`).** `main.rs` holds the shared state (`App`, `AppEvent` and their types),
`App::new` and `main`; `App`'s methods live by area in `impl App` blocks in sibling modules:
`terminal` (start-up, terminal modes, the run loop, signals), `login` (QR login, `find_login`/`LoginHome`,
secret files), `sync` (start-up merge of `getMessageBoxes`, the operation stream), `events` (`AppEvent`s,
retries, `App::saved`), `keys` (key/mouse/paste dispatch, held modifiers), `draw` (main views, status line),
`chat_list` (rows, search, pins, invitations), `conversation` (the open chat: history, drafts, the selected
message's actions), `sending` (`submit`, `/` commands), `outbox` (`send_outgoing`, unsent messages), `reading` (read receipts,
`mark_seen`), `names` (`learn_names`/`learn_pictures`, `resolve_names`), `media` (thumbnails, viewer,
downloads), `files` (saving, the view cache, openers), `messages` (`describe`, `to_ui`), `text` (wrapping,
bubbles, SARA AM) and `notice` (also `maybe_notify`/`notify_later`). Each module's tests sit beside it, on
the shared fixtures in `test_support` (`app()`, `screen`, `key`, `settle_plugins`, …); tests that drive an
overlay live in that overlay's module. A new method goes in the module of its area, not in `main.rs`;
`graphics/` holds picture code (`picture`, `piccache`, `cells`, `anim`, `avatar`, `fetchq`),
`overlays/` the screens drawn over the chat (`modal`, `attach`, `stickers`,
`settings`, `profile`, `albums`, `plugin_ui`); `input`, `keymap`, `links` sit
beside `main.rs`, as does `chrome` (the shared frame: main panes are unboxed — a `chrome::header`
bar each, `chrome::divider` between them, `chrome::rule`/pills — and every overlay draws its box
with `chrome::overlay`: breadcrumb title, keys on the bottom edge, one column of padding; messages
are filled bubbles (`Look`: fill, selection bar, time/read meta beside the last row), grouped per
sender within `GROUP_GAP_MS`, with day separators and short conversations anchored to the bottom), as do `cli`, `clipboard` (`c` copies a text message: `wl-copy`/`xclip`/`xsel`/`pbcopy`,
else OSC 52; under `cfg(test)` into `clipboard::COPIED`), `notice`, `receipts`, `retry` and `theme` (every colour by role — `theme::t().accent`, `theme::muted()` — dark and light palettes, Auto from `COLORFGBG`, xterm-256 fallback without `COLORTERM=truecolor`; `ThemeMode::Custom` is the user's `theme.json` in the config dir, roles over a base palette, written once by `App::read_theme_file` and never over — a new role goes in `theme::ROLES` and the README; never hard-code a `Color` in drawing code). Child modules `use crate::*` and `main.rs` re-imports each by
its short name, so `picture::…`, `modal::…` paths work everywhere. Single `App` state
driven by a `tokio::select!` over crossterm events and an `mpsc` of `AppEvent`s;
all network work runs in spawned tasks that post results back. A failed load posts
`AppEvent::Failed(Job, …)` (or the view's own `Load::Failed` calls `retry_later`);
`retry.rs` backs each `Job` off exponentially on its own schedule (capped at 5 min,
10 min for per-item jobs, never given up) and `App::run_retries` restarts due ones; one
job's success or failure never reschedules another. A sealed or failed message is temporary
state: `Job::Decrypt(chat)` re-tries the chat's stored sealed/`e2ee_error` rows, and
`AppEvent::Decrypted` writes the plain copies back and replaces their rows in place (never
duplicating them or leaving a `🔒` error behind). Retries are queued on a failed live message,
when history brings sealed rows, when a chat is opened, at start-up for every stored chat, and
hurried when a live message opens there; permanent failures (tampered/unsupported)
stop the pass. Writes of user data to the store go through `App::saved`, which
puts a failure on the status line (cache writes stay best effort). A status message clears on
the next key, click or paste once it has been drawn for 8 s (30 s if `status_is_error`):
`App::expire_status`, never on a timer, so nothing goes while the user is away. `cli.rs` parses the
options (strict; `--log` sets up `tracing-subscriber`); `login::find_login` only logs
in when the session file is missing. SIGTERM/SIGHUP quit like the quit key (`spawn_signal_watch` →
`AppEvent::Terminate`; a second one exits at once), and a terminal error ends `run`'s loop rather
than returning early, so the open draft is saved and plugins shut down either way. Notifications go through `notice.rs`: pure wording (`gist`, `message_notice`, …:
1:1 titled by sender, group by group with `Sender: …` in the body, `Someone`/`Group chat` for
names still unknown) and `App::notify_later`, which looks up missing names (≤3 s, the app learns
them; a lookup finding the chat muted cancels) and writes the sender's picture into the view cache
as `notify-send --icon`; under `cfg(test)` nothing is delivered, notices land in `notice::SHOWN`.
Openers and notifiers start via `spawn_reaped`
(no zombies); `prune_dir` empties `~/.cache/rune/view` of files older than 7 days or
beyond 1 GiB at start-up, and all of it on *clear local data*. Read receipts for
messages arriving in the open chat wait for terminal focus (`App::on_focus`). Every read goes
through `App::note_read` into `receipts::Receipts` (pure state, mirrored in the store's
`pending_receipts`): per chat an `approved` position (read with receipts on; sent with one request
per chat in flight, retried via `Job::Receipt` until acknowledged) and a `held` one (read with them
off; approved only once receipts are on *and* the user is in that chat). Positions clear only on an
acknowledgement (our request, or op 40 from any device); tickets make results of requests cancelled
by turning receipts off harmless; `--no-read-receipts` counts as off (reads are held, never sent that run); with receipts off nothing clears a chat's unread count or `last_seen` — `App::mark_seen`, gated opens/sends/server merges — only op 40 or reading with them on does). Names and pictures from any source go through
`App::learn_names`/`learn_pictures`, which update the chat list, avatars, profile
pages and the store together. Every drawn avatar (`App::avatar_ready`) and unnamed mid
queues one `resolve_names` lookup per run (`App::looked_up`), so stored names and
pictures are refreshed and missing ones fetched; profile pages post the path they
fetch (`AppEvent::ProfilePicture`). Thumbnails and avatars are not fetched where they are laid out:
drawing `want`s them in `App::media` (`fetchq::FetchQueue`) with their distance in rows from the
visible area, and `App::start_media` (after each frame) starts the nearest ones within per-kind slot
limits (`THUMB_SLOTS`, `AVATAR_SLOTS`); unstarted wants are dropped and re-asked by the next frame,
and each `AppEvent::Thumb`/`Avatar` must call `media.done`. Pictures use
ratatui-image with the detected terminal protocol (Kitty/Sixel/iTerm2) or,
with `--no-graphics`, custom block-glyph rendering in `cells.rs`; `avatar.rs`,
`profile.rs`, `picture.rs`, `links.rs`, `albums.rs` hold avatars, profile
pages (with covers), picture decoding, link/QR handling and the per-group
album list; overlays blank their box with `picture::cover` (not a bare
`Clear`): Sixel/iTerm2 graphics live in one anchor cell with the rest marked
skip, so while an overlay is open `picture::compose` lays the frame out once
without graphics, then draws pictures under a higher `Layer`'s box as text
cells (or not at all when fully covered); `modal.rs` (menus — the main menu `Ctrl-x`, chat and message menus; a label's
`\t` suffix is its right-aligned shortcut — forms, pickers, confirms and
the `Action` dispatcher), `attach.rs` (file browser + send dialog),
`stickers.rs` (also the LINE emoji reaction picker, `Pick::Emoji`), `settings.rs` (prefs in the store, notifications; tabs are `settings::Tab`),
`find.rs` (search in a chat, `Modal::Find`/`Ctx::Find`: `Store::search_messages` — stored, decrypted text
messages only, `str::to_lowercase` matching — runs in `spawn_blocking` per change of the query and posts
`AppEvent::Found`; a result whose `seq` is not the latest is dropped; `Enter` goes through
`App::show_message`, which album photos share: it loads the stored stretch from the message to the
loaded history) are the overlays — an open `App::modal` takes every key. A screen opened from a settings row goes through
`open_from_settings`, which keeps Settings in `App::modal_parent`; `settle_modal` (after every key,
mouse, paste and app event) puts it back once that screen closes. Navigation is keys and menus,
never message-line commands: `/` commands act on the open chat, and an unknown `/word` is never sent. `keymap.rs` holds every binding
per `Ctx` (one per screen/overlay, plus shared text-editing and `?` tables);
Those tables are the defaults: `keymap::Keymap` layers the user's changes on them (stored as JSON in
`setting.keys`, per `Table` — a context's own, or the shared `Global`/`TextEdit`/`QuestionHelp` — and
`Cmd`, with stable ids; also mirrored to `keys.json` in the config dir, `shortcuts::default_file` —
read at start where it wins, rewritten on every change through symlinks, and left alone while
`Keymap::parse` refuses it), installed per UI thread (`keymap::install`; `--default-keys` installs the
defaults while `App::keys` keeps the saved set). Nothing names a key in text: menus, confirm buttons,
status messages, the welcome tips and plugin notices ask `keymap::shortcut`/`global`/`with_keys`/
`via_menu`. Settings › Shortcuts lists `keymap::SECTIONS`; `overlays/shortcuts.rs` is one section's
page (`Modal::Shortcuts`, `Ctx::Keys`, whose keys and the menus' digits cannot change): `Enter`
captures the next key (routed there before global keys), refused by `Keymap::refusal` (plugin `Alt`
keys, printable keys where `typed_there`), and a key in use elsewhere (`Keymap::conflicts`, across
every context the binding answers in) moves only after a yes; `Keymap::clash` flags stored clashes.
Mouse clicks and the wheel act through `App::modal_cmd(Cmd)`, never a synthesized key, so they work
whatever the keys are. `App::available` filters the status-line hints by what the selection allows; every hint is
fitted to its width by `keymap::fit_hint` (whole entries dropped from the end, then `…`; the help
key always kept — `draw::status_line`, `frame_hint` for overlay frames), and
the keymap tests pin one meaning per key and no redundant alternatives. `keymap::COMMANDS`
lists the message line's `/` commands for its help screen — keep it in step with `App::submit`.
`Ctrl-x` (main menu) is hinted first in every main view.
Geometry lives in `layout.rs` (`panes` — one pane at a time below `SPLIT_MIN_W`, the focused one —, `popup`/`sheet` for every overlay box with shared margins, `bubble_width`, the too-small guard); never size a view by hand-picked percentages. Holding Ctrl/Alt/Shift (reported through the kitty keyboard protocol: `App::note_modifiers` keeps each modifier key down in `App::held_keys`; other keys' modifiers only clear one, never add it — crossterm drops Shift from characters — so terminals without modifier events keep the usual hints) switches hints to every binding whose key uses all held modifiers (`keymap::held_hint`, `mods_used`: capitals and Shift-Tab count as Shift; a key an earlier binding takes is left out; the status line drops its help key meanwhile; holding Alt adds the plugins' `Alt` keys where they answer, `plugin_keys_answer`). `input.rs` is the cursor-editing field (multi-line on the message line: word-wrapped
rows, `↑`/`↓` between them; Shift/Alt-Enter or Ctrl-j insert a line break); every text field (message line, forms,
chat search, people picker, file filter) edits through `TextInput::edit` with the
shared `TEXT_EDIT` keys (the file browser switches to `Ctx::AttachFilter` while a
filter is typed). The chat list's positions are `App::list_rows` (groups/rooms with no name are
left out, `App::hidden`, except an invitation or the open chat; `ListRow::Chat` index or,
while a search query is typed, `ListRow::Friend` for friends with no chat listed): never index
`App::chats` by list position. Search results are ranked (`name_rank`: word start, inside a word,
then member names); a typed query survives the focus leaving (`App::left_search`) until `Esc` or a
chat is opened, and filtering never pages older chats by itself (`↓` past the end does,
`App::search_older_chats`). `piccache.rs` bounds decoded thumbnails, sticker-picker pictures
and file previews by bytes (LRU, never what the last two frames drew); thumbnails
are shrunk to what the largest thumbnail size shows. Albums read only type-16 posts (`Store::album_posts`, indexed) and
`view_message` loads just the stretch up to the
photo (`Store::messages_from`). A frame costs what it shows, not what is loaded: `draw_conversation` only counts
the rows of bubbles (`text::bubble_height`, which must agree with `bubble`) and quotes, and lays out those in
the window (`LaterBubble`); `draw_chats` builds only entries the list may scroll to; `run` handles `AppEvent`s
already waiting (up to `EVENT_BATCH`) before one frame. Benchmark: `cargo test --release --features tui --bin
rune-tui frame_speed -- --ignored --nocapture`. Start-up builds the UI from
the store (`App::new`), then merges `getMessageBoxes` (chats whose newest id
is not stored become `stale` and are fetched on open) and replays the stream
from the stored revision. Each chat keeps its own draft (`App::drafts`, stored as
`cache.draft.<mid>`); `run` reads all ready terminal events in one batch and
marks a batch of ≥ 8 key presses as a paste (`App::pasting`: Enter inserts a
line break instead of sending). `ratatui-image` is built without its default
`chafa` feature (needs a system C library). Thai/Lao SARA AM (`ำ`) joins its letter into one two-column ratatui cell that
WezTerm and other grapheme-aware terminals draw one column wide, shifting the row's marks: `App::draw`
ends with `split_spacing_marks`, which re-lays such cells as `cell_safe` text (NIKHAHIT + SARA AA, one
column per cell), and `wrap`/`TextInput::rows` never break before it (`joins_previous`). Without the kitty keyboard protocol `terminal::start` turns on
xterm's modifyOtherKeys (`set_modify_other_keys`, undone in `disable_terminal_modes`) so Shift-Enter
arrives as `ESC [27;2;13~`; crossterm drops those, so `vendor/crossterm` (`[patch.crates-io]`, CRLF
files — keep their line endings) parses them (`vendor/crossterm/RUNE-PATCH.md`). The new-line hint
names `Ctrl-j` until Shift-Enter is known to work (`keymap::set_shift_enter`: kitty protocol, or a
Shift-Enter seen — remembered per `TERM_PROGRAM`/`TERM` as `cache.shift-enter.<term>`). Held-modifier
hints need the kitty protocol too: without it (`keymap::lone_modifiers`) the help screen adds
`plugin_ui::lone_modifiers_note`.

**Outbox (`outbox.rs`).** Every non-file message goes through `App::send_outgoing`: one in flight per chat
(`send_next`), each stored as `cache.outbox.<id>` until `AppEvent::SendDone` confirms it, so failures and
quitting keep it. `NotSent::refused` is false when no answer came (LINE may have the message): never re-send
automatically. Failed uploads stay in `App::uploads` (`Upload::failed`, memory only). Both are listed by the
main menu's *Not sent* (`unsent_menu`) with send again / edit / discard.

**Logging in again.** `Error::needs_login` (stream, chat list, token refresher) → `AppEvent::LoginExpired`:
`App::login_expired` changes the retry status and adds *Log in again…* to the main menu (always in Accounts), and
`ask_login_again` asks once per expiry, never over another screen or a line being typed. `Action::Relogin` quits
with `RunExit::Relogin`, which restarts rune with `--internal-relogin SESSION`: `login::relogin` runs the QR login on
the plain terminal with only the device certificate, `replace_login` refuses another account's mid (its store
would be wiped) and keeps old Letter Sealing keys, and a failure opens the app on the old login.

**Panics (`guard.rs`).** Only a UI-thread panic restores the terminal; one on any other thread is caught
(tokio, the plugin sandbox), so the hook logs it and posts `AppEvent::Panicked`. A spawned task whose result
the app waits for goes through `guard::spawn` with the event to send instead (so nothing stays loading and the
stream restarts). Library and store mutexes recover from poisoning (`PoisonError::into_inner`).

**Plugins (`src/bin/rune-tui/plugins/`, `overlays/plugin_ui.rs`, `plugin-sdk/`;
contract in `docs/PLUGINS.md`).** WebAssembly modules run by their own wasmtime
`Engine` (fuel metering, epoch interruption for wall-clock deadlines, `StoreLimits`), not `ltsm`'s.
`runtime::Sandbox` hosts one (exports `memory`/`rune_api_version`/`rune_alloc`/`rune_call`, sole import
`rune.log`; every failure, even a wasmtime panic, is an `Err`); each call gets a `runtime::Budget` of fuel
and time (`Limits::interactive` for user actions and `init`, the smaller `Limits::background` otherwise),
the epoch ticker thread running only while plugin code runs. A running plugin's sandbox lives on its own
thread (`plugins::Worker`, events in order): `Plugins` methods queue events and return at once; replies
wake the loop as `AppEvent::PluginReplies` (`Plugins::on_reply`) and `Plugins::collect` turns them into
`Effect`s; tests wait with `Plugins::settle` (`settle_plugins` in the app tests). Only stopping plugins
(`shut_down`: disable, restart, reload, quit) waits, at most `shutdown_wait`, skipping queued events. Settings › Plugins lists them and `plugin_ui::Manager` is one plugin's page
(`Esc` back to that list). `Plugins` (no screen code) does
discovery (`<dir>/<id>/plugin.json`, id = directory name, no shared-writable files),
approval (`setting.plugin.<id>.approved` = module SHA-256 + sorted permissions; re-checked
on the bytes compiled), lifecycle (`LoadJob::run` in `spawn_blocking` →
`AppEvent::PluginLoaded` → `loaded` sends `init`), settings (`setting.plugin.<id>.config.*`,
checked by the manifest's `SettingSpec`), storage (`plugin.<id>.data.*`), timers and the
permission check of every action, returning `Effect`s that `App::apply_plugin_effects`
carries out. Only replies to interactive events (command, key, view key, form) may open
views/forms or type; background ones may update an open view. `plugins/install.rs` installs,
updates and uninstalls from Git (blocking, via the `git` program with no prompts, https/ssh/file
only, `core.symlinks=false`; never builds: a repo must hold `plugin.json` + the built `.wasm`;
`git ls-remote` resolves a `versions::Track` — branch, release range (Cargo-style `^`/`~`,
pre-releases only by pinning) or pinned tag/commit — to one commit, fetched with
`git fetch --depth 1` into `<dir>/.staging/`, checked by `inspect` + `Sandbox::check` (compiles,
never instantiates), moved in with one rename; `.rune-source.json` records url/track/folder/
commit/tag; `update(…, to)` follows the track (pinned: never moves, reports
`Outcome::available`) or switches it (older versions too); `pin` rewrites only the record;
only those installs can be uninstalled). `plugins/watch.rs` polls the directory every second
(size + mtime, reported once two looks agree) → `AppEvent::PluginFiles` → `Plugins::refresh`,
which is idempotent (`Entry::seen`): new/removed/changed plugins; a running one's new version is
loaded beside it (`LoadJob::next`) and swapped in only if approved — or auto-approved
(`setting.plugin.<id>.autoload`, same permissions) — else kept as `Update::Approval`; unusable
files or a module that fails to load leave the old one (`Update::Broken`). One Git job at a
time (`App::plugin_job`). Plugin text goes through
`plugins::clean` (no control characters). Wire types and manifest validation live in the
`rune-plugin` crate (`plugin-sdk/`, path dependency of the `tui` feature) shared with
plugin authors; bump `API_VERSION`'s minor for additions, major for breaking changes.
Core hooks: `submit` (after rune's commands; `keymap::CORE_COMMANDS` are never
dispatched to plugins — keep it in step with `submit`), `on_key` (`Alt-<letter/digit>`,
which `keymap` never binds — a test pins it), `on_operation` (new messages), `open_chat`,
the run loop (timers; `shutdown_all` on quit). The sample `plugins/snippets` is its own
cargo workspace; its prebuilt `snippets.wasm` is checked in for the host tests.

## Repo notes

- Own git repo (`origin` = public GitHub `ThanapatFungpharit/Rune`); commit or push only when asked.
  `ltsm.wasm` must never enter history (it was purged with `git filter-repo`).
- `session.json` holds tokens and private keys (sealed with a keychain key where there is one, written 0600, gitignored);
  the TUI's `session.db` holds the login and decrypted messages (SQLCipher-encrypted where there is a keychain, 0600, gitignored).
- The live service is the source of truth: the reference was wrong in places (e.g. `getE2EEPublicKey(mid, 1, 0)` is
  rejected; documented in PROTOCOL.md).
