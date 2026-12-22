//! The colour palette: every colour the UI draws with, by what it means.
//!
//! Roles, not hues, are what drawing code asks for (`theme::t().accent`):
//! - `accent` marks what is interactive or focused (focused borders, the
//!   selection marker, key names, our own messages); `on_accent` is text on it.
//! - `text` is emphasised text (names, titles); body text keeps the
//!   terminal's own colour. `muted` is secondary text (times, hints,
//!   previews of read chats); `border` frames what is not focused.
//! - `surface` / `surface_hi` are quiet backgrounds (input fields, the
//!   selected row); `accent_soft` is a tinted one (our own message bubbles
//!   and reactions, the highlighted menu item).
//! - `warn` draws attention without alarm (unread divider, invitations,
//!   search matches, the receipts-off badge); `danger` is for failures and
//!   destructive buttons; `link` for web links; `draft` for unsent drafts.
//!
//! Two palettes, dark and light, in the pigments of painted runestones: granite
//! greys, moss (`accent`), ochre (`warn`), falu red (`danger`), woad (`link`)
//! and heather (`draft`), all muted rather than saturated; the
//! terminal's background shows through (nothing paints a page colour).
//! Terminals without 24-bit colour get the nearest xterm-256 colours.
//!
//! The user's own theme (`ThemeMode::Custom`) is `theme.json` in the
//! configuration directory ([`default_file`]): any of the roles, on top of
//! one of the two palettes. rune writes it once, to be edited, and never again.

use std::sync::{OnceLock, PoisonError, RwLock};

use crate::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThemeMode {
    /// Dark or light from the terminal's `COLORFGBG`, dark if unknown.
    #[default]
    Auto,
    Dark,
    Light,
    /// The user's `theme.json`.
    Custom,
}

impl ThemeMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(ThemeMode::Auto),
            "dark" => Some(ThemeMode::Dark),
            "light" => Some(ThemeMode::Light),
            "custom" => Some(ThemeMode::Custom),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeMode::Auto => "auto",
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
            ThemeMode::Custom => "custom",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::Auto => "Automatic",
            ThemeMode::Dark => "Dark",
            ThemeMode::Light => "Light",
            ThemeMode::Custom => "Custom",
        }
    }
    pub fn next(self) -> Self {
        match self {
            ThemeMode::Auto => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Custom,
            ThemeMode::Custom => ThemeMode::Auto,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub text: Color,
    pub muted: Color,
    pub border: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub accent_soft: Color,
    pub surface: Color,
    pub surface_hi: Color,
    pub link: Color,
    pub warn: Color,
    /// Fill of a `warn` badge (text `on_warn`): on light backgrounds it needs
    /// to be lighter than the text colour `warn` is.
    pub warn_fill: Color,
    pub on_warn: Color,
    pub danger: Color,
    pub on_danger: Color,
    pub draft: Color,
    /// Other people's names and message staves, picked per mid.
    pub senders: [Color; 6],
    /// Monogram tiles (white text on them), picked per mid.
    pub tiles: [Color; 8],
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

// Tiles are mid-tones that carry white text on either background.
const TILES: [Color; 8] = [
    rgb(0x3f6787),
    rgb(0x2f7468),
    rgb(0x5d6096),
    rgb(0x5c7030),
    rgb(0x85536b),
    rgb(0x92543f),
    rgb(0x74568a),
    rgb(0x80642c),
];

const DARK: Theme = Theme {
    text: rgb(0xeceae4),
    muted: rgb(0x989a92),
    border: rgb(0x4b4f48),
    accent: rgb(0x9dbf6b),
    on_accent: rgb(0x141a0c),
    accent_soft: rgb(0x34452a),
    surface: rgb(0x2a2c29),
    surface_hi: rgb(0x383b36),
    link: rgb(0x86b0dc),
    warn: rgb(0xdfa94c),
    warn_fill: rgb(0xdfa94c),
    on_warn: rgb(0x1f1604),
    danger: rgb(0xe07a66),
    on_danger: rgb(0x200c07),
    draft: rgb(0xb9a0d8),
    senders: [
        rgb(0x7fb2dc),
        rgb(0xd79bb8),
        rgb(0xd9ad62),
        rgb(0x74bfb0),
        rgb(0xe08e76),
        rgb(0xb3a3e0),
    ],
    tiles: TILES,
};

const LIGHT: Theme = Theme {
    text: rgb(0x23251f),
    muted: rgb(0x676a61),
    border: rgb(0xc4c6bd),
    accent: rgb(0x4a6b1c),
    on_accent: rgb(0xffffff),
    accent_soft: rgb(0xdfeacb),
    surface: rgb(0xf0f0ec),
    surface_hi: rgb(0xe2e3dc),
    link: rgb(0x2a5f9e),
    warn: rgb(0x8a5a00),
    warn_fill: rgb(0xf3d27a),
    on_warn: rgb(0x2e2300),
    danger: rgb(0xa93622),
    on_danger: rgb(0xffffff),
    draft: rgb(0x6f4d9c),
    senders: [
        rgb(0x2a659f),
        rgb(0x9a3f6c),
        rgb(0x875a08),
        rgb(0x1f7065),
        rgb(0xa8452a),
        rgb(0x6550a6),
    ],
    tiles: TILES,
};

/// A single-colour role of a theme.
type Role = fn(&mut Theme) -> &mut Color;

/// Every single-colour role, by its name in `theme.json` (which also has the
/// lists `senders` and `tiles`).
const ROLES: [(&str, Role); 15] = [
    ("text", |t| &mut t.text),
    ("muted", |t| &mut t.muted),
    ("border", |t| &mut t.border),
    ("accent", |t| &mut t.accent),
    ("on_accent", |t| &mut t.on_accent),
    ("accent_soft", |t| &mut t.accent_soft),
    ("surface", |t| &mut t.surface),
    ("surface_hi", |t| &mut t.surface_hi),
    ("link", |t| &mut t.link),
    ("warn", |t| &mut t.warn),
    ("warn_fill", |t| &mut t.warn_fill),
    ("on_warn", |t| &mut t.on_warn),
    ("danger", |t| &mut t.danger),
    ("on_danger", |t| &mut t.on_danger),
    ("draft", |t| &mut t.draft),
];

impl Theme {
    /// This theme in the colours the terminal can show.
    fn fitted(mut self) -> Theme {
        let truecolor = std::env::var("COLORTERM")
            .is_ok_and(|v| v.eq_ignore_ascii_case("truecolor") || v.eq_ignore_ascii_case("24bit"));
        if !truecolor {
            for (_, role) in ROLES {
                let c = role(&mut self);
                *c = nearest_256(*c);
            }
            self.senders = self.senders.map(nearest_256);
            self.tiles = self.tiles.map(nearest_256);
        }
        self
    }

    /// As a `theme.json` to edit: every role, on the base it came from.
    fn to_file_json(&self, base: &str) -> String {
        let mut t = self.clone();
        let list = |colors: &[Color]| {
            let all: Vec<String> = colors.iter().map(|c| format!("\"{c}\"")).collect();
            all.join(", ")
        };
        let mut s = format!("{{\n  \"base\": \"{base}\",\n");
        for (name, role) in ROLES {
            s += &format!("  \"{name}\": \"{}\",\n", role(&mut t));
        }
        s += &format!("  \"senders\": [{}],\n", list(&self.senders));
        s += &format!("  \"tiles\": [{}]\n}}\n", list(&self.tiles));
        s
    }
}

/// A colour in `theme.json`: `#rrggbb`, a terminal colour's name (`"red"`,
/// `"light blue"`) or number (0 to 255), or `"reset"` for the terminal's own.
fn parse_color(v: &serde_json::Value) -> Option<Color> {
    match v {
        serde_json::Value::String(s) => s.trim().parse().ok(),
        v => v.as_u64().and_then(|n| u8::try_from(n).ok()).map(Color::Indexed),
    }
}

/// A `theme.json`: the theme, and what in it could not be used. What it does
/// not name comes from its `base`: `"dark"`, `"light"` or (the default) `"auto"`.
fn parse_file(text: &str) -> Result<(Theme, Vec<String>), String> {
    let file: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut problems = Vec::new();
    let base = match file.get("base") {
        None => ThemeMode::Auto,
        Some(v) => match v.as_str().and_then(ThemeMode::parse) {
            Some(m) if m != ThemeMode::Custom => m,
            _ => {
                problems.push("\"base\" is \"dark\", \"light\" or \"auto\"".to_owned());
                ThemeMode::Auto
            }
        },
    };
    let mut theme = if is_light(base) { LIGHT } else { DARK };
    for (name, value) in &file {
        if name == "base" {
            continue;
        }
        if let Some((_, role)) = ROLES.iter().find(|(n, _)| n == name) {
            match parse_color(value) {
                Some(c) => *role(&mut theme) = c,
                None => problems.push(format!("\"{name}\": {value} is not a colour")),
            }
            continue;
        }
        let list: &mut [Color] = match name.as_str() {
            "senders" => &mut theme.senders,
            "tiles" => &mut theme.tiles,
            _ => {
                problems.push(format!("\"{name}\" is not a colour role"));
                continue;
            }
        };
        let colors: Option<Vec<Color>> = value.as_array().and_then(|a| a.iter().map(parse_color).collect());
        match colors {
            Some(c) if c.len() == list.len() => list.copy_from_slice(&c),
            _ => problems.push(format!("\"{name}\" is a list of {} colours", list.len())),
        }
    }
    Ok((theme, problems))
}

struct Palettes {
    dark: Theme,
    light: Theme,
}

static PALETTES: OnceLock<Palettes> = OnceLock::new();
/// The user's theme, once read.
static CUSTOM: RwLock<Option<&'static Theme>> = RwLock::new(None);
/// The palette in use (dark until one is applied).
static CURRENT: RwLock<Option<&'static Theme>> = RwLock::new(None);

fn palettes() -> &'static Palettes {
    PALETTES.get_or_init(|| Palettes {
        dark: DARK.fitted(),
        light: LIGHT.fitted(),
    })
}

/// The palette in use.
pub fn t() -> &'static Theme {
    let current = *CURRENT.read().unwrap_or_else(PoisonError::into_inner);
    current.unwrap_or_else(|| &palettes().dark)
}

/// Use `mode` from now on (the next frame draws with it). Without a theme
/// file read, `Custom` is `Auto`.
pub fn apply(mode: ThemeMode) {
    let custom = *CUSTOM.read().unwrap_or_else(PoisonError::into_inner);
    let theme = match custom.filter(|_| mode == ThemeMode::Custom) {
        Some(theme) => theme,
        None if is_light(mode) => &palettes().light,
        None => &palettes().dark,
    };
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = Some(theme);
}

/// Whether `mode` is on a light background (`Custom`: as `Auto`).
fn is_light(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Dark => false,
        ThemeMode::Light => true,
        ThemeMode::Auto | ThemeMode::Custom => std::env::var("COLORFGBG")
            .ok()
            .and_then(|v| bg_is_light(&v))
            .unwrap_or(false),
    }
}

/// Where the user's own theme is: `theme.json` beside `keys.json`.
pub fn default_file() -> Option<PathBuf> {
    Some(rune::dirs::config()?.join("theme.json"))
}

impl App {
    /// The user's own theme is in `path`, read now if it is the chosen one.
    /// Says what is wrong with it, if anything.
    pub fn use_theme_file(&mut self, path: PathBuf) -> Option<String> {
        self.theme_file = Some(path);
        if self.prefs.theme != ThemeMode::Custom {
            return None;
        }
        let said = self.read_theme_file();
        tracing::info!("{said}");
        (!self.theme_problems.is_empty()).then_some(said)
    }

    /// (Re)read the user's theme and draw with it; a file that does not exist
    /// is first written, with the colours of the automatic theme. One that
    /// cannot be read changes nothing. Says what happened.
    pub fn read_theme_file(&mut self) -> String {
        let Some(path) = self.theme_file.clone() else {
            return "no configuration directory to keep theme.json in".into();
        };
        let name = shortcuts::shown(&path);
        let mut written = false;
        let text = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let (theme, base) = if is_light(ThemeMode::Auto) {
                    (LIGHT, "light")
                } else {
                    (DARK, "dark")
                };
                let text = theme.to_file_json(base);
                written = true;
                shortcuts::write_whole(&path, &text)
                    .map(|()| text)
                    .map_err(|e| format!("could not write {name}: {e}"))
            }
            read => read.map_err(|e| format!("could not read {name}: {e}")),
        };
        let parsed =
            text.and_then(|t| parse_file(&t).map_err(|e| format!("{name} is unreadable ({e}): not used")));
        let said = match parsed {
            Ok((theme, problems)) => {
                self.theme_problems = problems;
                // Themes are drawn with as `&'static`; one is leaked (some 200
                // bytes) each time the user reads the file.
                let theme: &'static Theme = Box::leak(Box::new(theme.fitted()));
                *CUSTOM.write().unwrap_or_else(PoisonError::into_inner) = Some(theme);
                match self.theme_problems.len() {
                    0 if written => format!("wrote {name}: edit its colours, then read it again"),
                    0 => format!("read {name}"),
                    n => format!("read {name}: {n} not used (see Settings › Chats)"),
                }
            }
            Err(why) => {
                self.theme_problems = vec![why.clone()];
                why
            }
        };
        apply(self.prefs.theme);
        said
    }
}

/// `COLORFGBG` is `fg;bg` (sometimes `fg;default;bg`) in ANSI colour numbers.
fn bg_is_light(colorfgbg: &str) -> Option<bool> {
    let bg: u8 = colorfgbg.rsplit(';').next()?.trim().parse().ok()?;
    Some(matches!(bg, 7 | 9..=15))
}

/// Secondary text: times, hints, read previews.
pub fn muted() -> Style {
    Style::new().fg(t().muted)
}

/// The xterm-256 colour closest to `c` (6×6×6 cube or grey ramp).
fn nearest_256(c: Color) -> Color {
    let Color::Rgb(r, g, b) = c else {
        return c;
    };
    const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let step = |v: u8| {
        (0..6)
            .min_by_key(|&i| (i32::from(STEPS[i]) - i32::from(v)).abs())
            .unwrap_or(0)
    };
    let (ri, gi, bi) = (step(r), step(g), step(b));
    let cube = (STEPS[ri], STEPS[gi], STEPS[bi]);
    let avg = (u32::from(r) + u32::from(g) + u32::from(b)) / 3;
    let gi_ramp = ((avg.saturating_sub(8)) / 10).min(23) as u8;
    let grey = 8 + 10 * gi_ramp;
    let dist = |(x, y, z): (u8, u8, u8)| {
        let d = |a: u8, b: u8| (i32::from(a) - i32::from(b)).pow(2);
        d(x, r) + d(y, g) + d(z, b)
    };
    if dist((grey, grey, grey)) < dist(cube) {
        Color::Indexed(232 + gi_ramp)
    } else {
        Color::Indexed(16 + 36 * ri as u8 + 6 * gi as u8 + bi as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance contrast of two colours.
    fn contrast(a: Color, b: Color) -> f64 {
        let lum = |c: Color| {
            let Color::Rgb(r, g, b) = c else { panic!("{c:?}") };
            let ch = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b)
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn text_roles_are_readable_on_their_background() {
        // Typical terminal backgrounds for each palette.
        for (t, page) in [(&DARK, rgb(0x1a1d23)), (&LIGHT, rgb(0xffffff))] {
            for (role, c) in [
                ("text", t.text),
                ("accent", t.accent),
                ("link", t.link),
                ("warn", t.warn),
                ("danger", t.danger),
                ("draft", t.draft),
            ]
            .into_iter()
            .chain(t.senders.iter().map(|&c| ("sender", c)))
            {
                assert!(contrast(c, page) >= 4.5, "{role} {c:?} on {page:?}");
                assert!(
                    contrast(c, t.surface_hi) >= 3.0,
                    "{role} {c:?} on the selected row"
                );
            }
            assert!(contrast(t.muted, page) >= 3.0, "muted on {page:?}");
            assert!(contrast(t.on_accent, t.accent) >= 4.5);
            // Our own messages are filled with `accent_soft`.
            assert!(contrast(t.text, t.accent_soft) >= 4.5);
            assert!(contrast(t.link, t.accent_soft) >= 4.5);
            assert!(contrast(t.on_danger, t.danger) >= 4.5);
            for tile in t.tiles {
                assert!(contrast(rgb(0xffffff), tile) >= 4.5, "{tile:?}");
            }
        }
        for t in [&DARK, &LIGHT] {
            assert!(contrast(t.on_warn, t.warn_fill) >= 4.5);
        }
    }

    #[test]
    fn a_written_theme_file_reads_back_the_same() {
        for (t, base) in [(DARK, "dark"), (LIGHT, "light")] {
            let (read, problems) = parse_file(&t.to_file_json(base)).unwrap();
            assert_eq!(read, t);
            assert!(problems.is_empty(), "{problems:?}");
        }
    }

    #[test]
    fn a_theme_file_changes_only_what_it_names() {
        let (t, problems) = parse_file(
            r##"{"base": "light", "accent": "#ff0080", "link": "light blue", "draft": 141,
                 "text": "reset", "senders": ["red", "red", "red", "red", "red", 5]}"##,
        )
        .unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!((t.accent, t.link), (rgb(0xff0080), Color::LightBlue));
        assert_eq!((t.draft, t.text), (Color::Indexed(141), Color::Reset));
        assert_eq!(t.senders[5], Color::Indexed(5));
        assert_eq!((t.muted, t.tiles), (LIGHT.muted, LIGHT.tiles));

        // What is wrong is named, and the rest still counts.
        let (t, problems) = parse_file(
            r##"{"base": "custom", "accent": "#12", "acent": "red", "tiles": ["red"],
                 "draft": 256, "warn": "red"}"##,
        )
        .unwrap();
        assert_eq!(problems.len(), 5, "{problems:?}");
        assert_eq!(t.warn, Color::Red);
        assert!(parse_file("{").is_err());
        assert!(parse_file("[]").is_err());
    }

    #[tokio::test]
    async fn the_theme_file_is_written_once_and_never_over() {
        let dir = std::env::temp_dir().join(format!("rune-theme-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("theme.json");
        let mut a = crate::test_support::app();
        assert_eq!(a.use_theme_file(file.clone()), None);
        assert!(!file.exists(), "only a chosen custom theme needs the file");
        a.prefs.theme = ThemeMode::Custom;
        assert!(a.read_theme_file().starts_with("wrote"));
        assert!(a.theme_problems.is_empty());
        // One that is broken is left as it is, and said.
        std::fs::write(&file, "{").unwrap();
        assert!(a.use_theme_file(file.clone()).unwrap().contains("unreadable"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{");
        let rows = a.settings_rows_for_test(settings::Tab::Chats);
        assert!(rows.iter().any(|r| r.contains("unreadable")), "{rows:?}");
        // Tests share the palette in use.
        apply(ThemeMode::Auto);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn colorfgbg_tells_light_from_dark() {
        assert_eq!(bg_is_light("15;0"), Some(false));
        assert_eq!(bg_is_light("0;15"), Some(true));
        assert_eq!(bg_is_light("0;default;7"), Some(true));
        assert_eq!(bg_is_light("garbage"), None);
    }

    #[test]
    fn without_truecolor_colours_map_into_the_256_palette() {
        assert_eq!(nearest_256(rgb(0x000000)), Color::Indexed(16));
        assert_eq!(nearest_256(rgb(0xffffff)), Color::Indexed(231));
        assert_eq!(nearest_256(rgb(0x808080)), Color::Indexed(244));
        assert_eq!(nearest_256(Color::Reset), Color::Reset);
    }
}
