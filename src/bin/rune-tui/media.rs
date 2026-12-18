//! Pictures and media of messages: inline thumbnails (fetched nearest the
//! visible rows first, `start_media`), full downloads kept in a bounded
//! cache, the viewer (stepping through media, animations, QR codes) and
//! playing video and audio in mpv.

use crate::*;

/// Downloaded originals kept in memory before the least recently used go
/// (they are fetched again when needed). The newest one always stays.
const FULL_CACHE_BYTES: usize = 256 * 1024 * 1024;

/// Pictures are shrunk to this many pixels per side once decoded: enough for a
/// full-screen viewer, and keeps re-encoding on resize fast.
pub const MAX_PICTURE: u32 = 1600;

/// Decode and shrink a picture off the UI thread.
pub async fn decode_picture(bytes: Vec<u8>) -> Result<image::DynamicImage, String> {
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).map_err(|e| e.to_string())?;
        Ok(if img.width() > MAX_PICTURE || img.height() > MAX_PICTURE {
            img.resize(MAX_PICTURE, MAX_PICTURE, FilterType::CatmullRom)
        } else {
            img
        })
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()))
}

/// A finished download, before the picture is turned into a protocol.
pub struct Downloaded {
    pub data: Vec<u8>,
    pub file_name: String,
    pub picture: Option<image::DynamicImage>,
    pub note: Option<String>,
    /// QR codes found in the picture.
    pub qr: Vec<String>,
}

/// Look for QR codes in a picture off the UI thread.
/// `img` scaled down (never up) to fit `cap` pixels, off the UI thread.
async fn shrink(img: image::DynamicImage, cap: (u32, u32)) -> image::DynamicImage {
    tokio::task::spawn_blocking(move || shrink_now(img, cap))
        .await
        .unwrap_or_else(|_| image::DynamicImage::new_rgb8(1, 1))
}

fn shrink_now(img: image::DynamicImage, cap: (u32, u32)) -> image::DynamicImage {
    if img.width() <= cap.0 && img.height() <= cap.1 {
        return img;
    }
    img.resize(cap.0.max(1), cap.1.max(1), FilterType::CatmullRom)
}

async fn scan_qr(img: image::DynamicImage) -> (image::DynamicImage, Vec<String>) {
    tokio::task::spawn_blocking(move || {
        let qr = links::scan_qr(&img);
        (img, qr)
    })
    .await
    .unwrap_or_else(|_| (image::DynamicImage::new_rgb8(1, 1), Vec::new()))
}

/// Inline thumbnail sizes (columns × rows), picked in Settings › Chats.
pub const THUMB_SIZES: [(u16, u16); 4] = [(32, 8), (48, 14), (64, 20), (96, 30)];

/// Memory for decoded inline thumbnails; past it the least recently drawn
/// go (and are fetched again if scrolled back to). See `piccache`.
pub const THUMB_CACHE_BYTES: usize = 128 * 1024 * 1024;

/// Memory for the sticker picker's pictures.
pub const STICKER_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Memory for the file browser's previews (≤1600 px each).
pub const PREVIEW_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Scaling for inline thumbnails: Lanczos keeps block-glyph pictures sharp
/// (nearest-neighbour makes them noisy).
pub const THUMB_FILTER: FilterType = FilterType::Lanczos3;

/// The viewer re-scales large originals on resize; Catmull-Rom is a good
/// quality/speed trade-off there.
pub const VIEW_FILTER: FilterType = FilterType::CatmullRom;

/// What a queued picture download needs to start (see `fetchq`).
pub enum MediaStart {
    Thumb(Box<Message>),
    /// The picture path of an avatar.
    Avatar(String),
}

/// How many rows row `r` is from the window of `height` rows at `start` (0 inside it).
pub fn rows_away(r: usize, start: usize, height: usize) -> fetchq::Distance {
    let end = start + height;
    let d = if r < start {
        start - r
    } else if r >= end {
        r + 1 - end
    } else {
        return fetchq::VISIBLE;
    };
    d.try_into().unwrap_or(fetchq::Distance::MAX)
}

/// Fetch the picture shown inline for a message. LINE's previews are tiny
/// (≤384 px, JPEG quality 0.3), so images use the main picture (≤1280 px)
/// and fall back to the preview; videos only have the preview frame.
/// The picture is shrunk to `cap` pixels (what the largest thumbnail can
/// show) once QR codes have been looked for at full size.
fn spawn_thumb(client: Client, tx: mpsc::UnboundedSender<AppEvent>, m: Message, cap: (u32, u32)) {
    let (report, lost) = (tx.clone(), AppEvent::Thumb(m.id.clone(), Err(guard::LOST.into())));
    guard::spawn(report, lost, async move {
        let bytes = match media_type(&m) {
            ct::STICKER => {
                let id = m.content_metadata.get("STKID").cloned().unwrap_or_default();
                client.download_sticker(&id, StickerImage::Static2x).await
            }
            ct::IMAGE => match client.download_media(&m, false).await {
                Ok(b) => Ok(b),
                Err(_) => client.download_media(&m, true).await,
            },
            _ => client.download_media(&m, true).await,
        };
        let res = match bytes {
            Ok(b) => match decode_picture(b).await {
                Ok(img) => {
                    let (img, qr) = if media_type(&m) == ct::IMAGE {
                        scan_qr(img).await
                    } else {
                        (img, Vec::new())
                    };
                    Ok((shrink(img, cap).await, qr))
                }
                Err(e) => Err(e),
            },
            Err(e) => Err(e.to_string()),
        };
        let _ = tx.send(AppEvent::Thumb(m.id.clone(), res));
    });
}

/// True when LINE no longer has the object (deleted original, expired file).
fn is_gone(e: &rune::Error) -> bool {
    matches!(e, rune::Error::MediaUnavailable(_)) || e.api().is_some_and(|a| matches!(a.status, 404 | 410))
}

async fn decode(bytes: Vec<u8>) -> Option<image::DynamicImage> {
    decode_picture(bytes).await.ok()
}

/// Fetch the original (and a picture to show for it). If the original of an
/// old picture/video is gone, fall back to its preview.
fn spawn_full(client: Client, tx: mpsc::UnboundedSender<AppEvent>, m: Message) {
    let (report, lost) = (tx.clone(), AppEvent::Full(m.id.clone(), Err(guard::LOST.into())));
    guard::spawn(report, lost, async move {
        let res = async {
            let mut note = None;
            let data = if m.content_type == ct::STICKER {
                let id = m.content_metadata.get("STKID").cloned().unwrap_or_default();
                // Animated stickers come as an APNG, played in the viewer.
                let anim = if m.is_animated_sticker() {
                    client.download_sticker(&id, StickerImage::Animation).await.ok()
                } else {
                    None
                };
                match anim {
                    Some(a) => Ok(a),
                    None => client.download_sticker(&id, StickerImage::Static2x).await,
                }
            } else {
                match client.download_media(&m, false).await {
                    Err(e) if is_gone(&e) && matches!(m.content_type, ct::IMAGE | ct::VIDEO) => {
                        let p = client
                            .download_media(&m, true)
                            .await
                            .map_err(|pe| format!("{e} (the preview is gone too: {pe})"))?;
                        note = Some(
                            "the original is no longer on LINE's server — showing the preview".to_owned(),
                        );
                        Ok(p)
                    }
                    r => r,
                }
            }
            .map_err(|e| e.to_string())?;
            // The decrypted message carries FILE_NAME for sealed media.
            let meta = client
                .decrypt_message(&m)
                .await
                .map(|d| d.content_metadata)
                .unwrap_or_default();
            let ext = sniff_ext(&data);
            let album_oid = m
                .album_post()
                .and_then(|p| p.media.first().map(|x| x.oid.clone()));
            let mut file_name = meta
                .get("FILE_NAME")
                .filter(|n| !n.is_empty())
                .cloned()
                .or_else(|| album_oid.map(|oid| format!("album-{oid}.{ext}")))
                .unwrap_or_else(|| format!("line-{}.{ext}", m.id));
            if note.is_some() {
                let stem = file_name
                    .rsplit_once('.')
                    .map_or(file_name.as_str(), |(s, _)| s)
                    .to_owned();
                file_name = format!("{stem}-preview.{ext}");
            }
            let kind = media_type(&m);
            let picture = match kind {
                ct::IMAGE | ct::STICKER => decode(data.clone()).await,
                // Picture files (a GIF sent as a file) show (and animate) too.
                ct::FILE if matches!(ext, "jpg" | "png" | "gif" | "webp") => decode(data.clone()).await,
                // Videos show their preview frame (`data` itself when the original is gone).
                ct::VIDEO if note.is_some() => decode(data.clone()).await,
                // Album videos have no preview frame.
                ct::VIDEO if kind != m.content_type => None,
                ct::VIDEO => match client.download_media(&m, true).await {
                    Ok(p) => decode(p).await,
                    Err(_) => None,
                },
                _ => None,
            };
            let (picture, qr) = match picture {
                Some(img) if kind == ct::IMAGE => {
                    let (img, qr) = scan_qr(img).await;
                    (Some(img), qr)
                }
                p => (p, Vec::new()),
            };
            Ok::<_, String>(Downloaded {
                data,
                file_name,
                picture,
                note,
                qr,
            })
        }
        .await;
        let _ = tx.send(AppEvent::Full(m.id.clone(), res));
    });
}

impl App {
    /// Start (or reuse) the full download of a message, then run `after`.
    pub fn fetch_full(&mut self, msg: &UiMsg, after: After) {
        let Some(raw) = msg.raw.clone() else {
            self.status = "this message has no media".into();
            return;
        };
        match self.full.get(&msg.id) {
            Some(Load::Ready(_)) => self.finish(&msg.id.clone(), after),
            Some(Load::Loading) => {
                if after != After::Nothing {
                    self.pending.insert(msg.id.clone(), after);
                }
            }
            Some(Load::Failed(_)) | None => {
                self.full.insert(msg.id.clone(), Load::Loading);
                if after != After::Nothing {
                    self.pending.insert(msg.id.clone(), after);
                }
                self.status = "downloading…".into();
                spawn_full(self.client.clone(), self.tx.clone(), raw);
            }
        }
    }

    /// Pixels the largest inline thumbnail can show: thumbnails are kept no
    /// bigger. Text-cell pictures get twice their sub-cell grid, for a
    /// smoother downscale.
    pub fn thumb_cap(&self) -> (u32, u32) {
        let (cols, rows) = THUMB_SIZES[THUMB_SIZES.len() - 1];
        let (fw, fh) = match &self.picker {
            Some(p) => {
                let font = p.font_size();
                (u32::from(font.width), u32::from(font.height))
            }
            None => {
                let (gw, gh) = self.cell_mode.grid();
                (gw * 2, gh * 2)
            }
        };
        (u32::from(cols) * fw.max(1), u32::from(rows) * fh.max(1))
    }

    /// Keep a downloaded original, dropping the least recently used ones
    /// (never the one on screen) once they hold more than `FULL_CACHE_BYTES`.
    pub fn remember_full(&mut self, id: String, media: FullMedia) {
        self.full.insert(id.clone(), Load::Ready(media));
        self.full_lru.retain(|x| *x != id);
        self.full_lru.push(id);
        self.trim_full(FULL_CACHE_BYTES);
    }

    pub fn trim_full(&mut self, cap: usize) {
        let size = |app: &App, id: &str| match app.full.get(id) {
            Some(Load::Ready(m)) => m.data.len(),
            _ => 0,
        };
        let mut total: usize = self.full_lru.iter().map(|id| size(self, id)).sum();
        let mut i = 0;
        while total > cap && i + 1 < self.full_lru.len() {
            if self.viewer.as_ref() == Some(&self.full_lru[i]) {
                i += 1;
                continue;
            }
            let old = self.full_lru.remove(i);
            total -= size(self, &old);
            self.full.remove(&old);
        }
    }

    /// Save or open a downloaded original.
    pub fn finish(&mut self, id: &str, after: After) {
        let Some(Load::Ready(media)) = self.full.get(id) else {
            if after == After::OpenAnyway {
                self.status = "that download is no longer kept — open the message again".into();
            }
            return;
        };
        if after == After::Nothing {
            return;
        }
        let motion = is_motion_file(&media.file_name);
        if after == After::Open && !motion && runs_programs(&media.file_name) {
            let text = format!(
                "{} is a kind of file that can run programs on this computer. \
                 Open it only if you trust the sender and expected it.",
                safe_file_name(&media.file_name)
            );
            self.confirm(text, modal::Action::OpenAnyway(id.to_owned()));
            return;
        }
        let after = if after == After::OpenAnyway {
            After::Open
        } else {
            after
        };
        if after == After::Play && (media.note.is_some() || !motion) {
            self.status = if media.note.is_some() {
                "the original is no longer on LINE's server — nothing to play".into()
            } else {
                "this is not a video, animation or audio clip".into()
            };
            return;
        }
        // Motion media plays in mpv, whether asked to play or to open.
        let play = motion && matches!(after, After::Open | After::Play) && media.note.is_none();
        // Writing (and comparing with an earlier copy) can take a while for a
        // video, so it runs off the UI thread and reports on the status line.
        let (name, data, tx) = (media.file_name.clone(), media.data.clone(), self.tx.clone());
        self.status = format!(
            "{} {}…",
            if after == After::Save { "saving" } else { "opening" },
            safe_file_name(&name)
        );
        tokio::task::spawn_blocking(move || {
            // Only `s` keeps a copy in Downloads; opening and playing use the cache folder.
            let written = if after == After::Save {
                store_download(&name, &data)
            } else {
                store_for_viewing(&name, &data)
            };
            let result = written.and_then(|p| {
                if after == After::Open && !play {
                    open_external(&p)?;
                }
                Ok(p)
            });
            let status = match (result, after) {
                (Ok(p), _) if play => play_media(&tx, &p),
                (Ok(p), After::Open) => format!("opened {}", p.display()),
                (Ok(p), _) => format!("saved to {}", p.display()),
                (Err(e), _) => format!("could not save: {e}"),
            };
            let _ = tx.send(AppEvent::Status(status));
        });
    }

    /// Play the selected message's video or audio in mpv.
    pub fn play_selected(&mut self) {
        let Some(m) = self.selected_msg().cloned() else {
            return;
        };
        self.fetch_full(&m, After::Play);
    }

    /// The media in the viewer can be played in mpv (video, audio).
    pub fn viewer_plays(&self) -> bool {
        let Some(id) = &self.viewer else { return false };
        let downloaded_motion = matches!(self.full.get(id), Some(Load::Ready(f)) if is_motion_file(&f.file_name) && f.note.is_none());
        downloaded_motion || self.find_msg(id).is_some_and(UiMsg::plays)
    }

    /// The viewer shows an animation (more than one frame decoded).
    pub fn viewer_animates(&self) -> bool {
        self.anim
            .as_ref()
            .is_some_and(|p| self.viewer.as_ref() == Some(&p.id) && p.is_animated())
    }

    /// Keep the viewer's animation in step with what it shows: start
    /// playing a downloaded GIF/APNG/WebP, stop when the viewer moves on.
    pub fn sync_anim(&mut self) {
        let want = self.viewer.as_ref().filter(|id| {
            matches!(self.full.get(*id), Some(Load::Ready(m))
                if m.picture.is_some() && m.note.is_none() && anim::may_animate(&m.data))
        });
        if self.anim.as_ref().map(|p| &p.id) == want {
            return;
        }
        self.anim = want.and_then(|id| match self.full.get(id) {
            Some(Load::Ready(m)) => Some(anim::Player::start(id.clone(), m.data.clone(), self.tx.clone())),
            _ => None,
        });
    }

    pub fn open_viewer(&mut self) {
        let Some(m) = self.selected_msg().cloned() else {
            return;
        };
        if m.media_kind().is_none() {
            self.status = "this message has no media".into();
            return;
        }
        self.viewer = Some(m.id.clone());
        self.needs_clear = true;
        self.follow_sel = true;
        self.fetch_full(&m, After::Nothing);
    }

    /// Move the selection to the previous/next media message (viewer ←/→).
    pub fn step_media(&mut self, forward: bool) {
        let msgs = self.open_messages();
        let Some(cur) = self.sel else { return };
        let found = if forward {
            (cur + 1..msgs.len()).find(|&i| msgs[i].media_kind().is_some())
        } else {
            (0..cur).rev().find(|&i| msgs[i].media_kind().is_some())
        };
        if let Some(i) = found {
            self.sel = Some(i);
            self.open_viewer();
        }
    }

    /// Start the picture downloads the last frame asked for, most urgent first,
    /// as far as free slots allow (the rest are asked for again by the next frame).
    pub fn start_media(&mut self) {
        for (key, start) in self.media.take() {
            match (key, start) {
                (MediaKey::Thumb(id), MediaStart::Thumb(m)) => {
                    self.thumbs.insert(id, Load::Loading);
                    spawn_thumb(self.client.clone(), self.tx.clone(), *m, self.thumb_cap());
                }
                (MediaKey::Avatar(mid), MediaStart::Avatar(path)) => {
                    self.avatars.insert(mid.clone(), Load::Loading);
                    avatar::spawn_avatar(
                        self.client.clone(),
                        self.tx.clone(),
                        self.store.clone(),
                        mid,
                        path,
                    );
                }
                (key, _) => self.media.done(&key),
            }
        }
    }

    pub fn close_viewer(&mut self) {
        self.viewer = None;
        self.needs_clear = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn thumbnails_are_kept_no_bigger_than_the_largest_size_shows() {
        let mut a = app();
        a.picker = None;
        let cap = a.thumb_cap();
        let (cols, rows) = THUMB_SIZES[THUMB_SIZES.len() - 1];
        let (gw, gh) = a.cell_mode.grid();
        assert_eq!(cap, (u32::from(cols) * gw * 2, u32::from(rows) * gh * 2));
        let big = shrink_now(image::DynamicImage::new_rgba8(4000, 1000), (400, 300));
        assert_eq!((big.width(), big.height()), (400, 100), "aspect ratio is kept");
        let small = shrink_now(image::DynamicImage::new_rgba8(20, 10), (400, 300));
        assert_eq!((small.width(), small.height()), (20, 10), "never scaled up");
        // The weight counts the pixels, so the budget sees the shrink.
        use piccache::Weigh;
        let p = Picture::new(big, None);
        assert!(p.weight() >= 400 * 100 * 4 && p.weight() < 4000 * 1000 * 4);
    }

    #[tokio::test]
    async fn pictures_on_screen_download_first() {
        let mut a = app();
        let n = 40;
        let msgs: Vec<UiMsg> = (0..n)
            .map(|j| {
                let m = serde_json::json!({"id": format!("{}", 100 + j), "from": "Ume", "contentType": 1});
                to_ui(&serde_json::from_value::<Message>(m).unwrap(), None).unwrap()
            })
            .collect();
        a.messages.insert("Ua".into(), msgs);
        a.open = Some("Ua".into());
        // Room for about as many messages as there are slots.
        let backend = ratatui::backend::TestBackend::new(100, 10);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|f| a.draw(f)).unwrap();
        a.start_media();
        // The newest messages are at the bottom, on screen: they go first, and
        // only a few at once — not the whole history, oldest first.
        let loading: Vec<usize> = (0..n)
            .filter(|j| matches!(a.thumbs.get(&format!("{}", 100 + j)), Some(Load::Loading)))
            .collect();
        assert_eq!(loading, ((n - fetchq::THUMB_SLOTS)..n).collect::<Vec<_>>());
        // What waits shows as loading and is started when a slot frees.
        term.draw(|f| a.draw(f)).unwrap();
        a.start_media();
        a.on_event(AppEvent::Thumb(format!("{}", 100 + n - 1), Err("x".into())));
        term.draw(|f| a.draw(f)).unwrap();
        a.start_media();
        let next = format!("{}", 100 + n - 1 - fetchq::THUMB_SLOTS);
        assert!(matches!(a.thumbs.get(&next), Some(Load::Loading)));
    }

    #[test]
    fn rows_away_from_the_window() {
        assert_eq!(rows_away(5, 10, 4), 5);
        assert_eq!(rows_away(10, 10, 4), fetchq::VISIBLE);
        assert_eq!(rows_away(13, 10, 4), fetchq::VISIBLE);
        assert_eq!(rows_away(14, 10, 4), 1);
    }

    #[test]
    fn unsent_media_is_dropped_and_leaves_the_viewer() {
        let mut a = app();
        a.open = Some("Ua".into());
        a.sel = Some(0);
        a.viewer = Some("00".into());
        a.remember_full(
            "00".into(),
            FullMedia {
                data: vec![1, 2, 3],
                file_name: "a.jpg".into(),
                picture: None,
                note: None,
            },
        );
        a.qr.insert("00".into(), vec!["https://x.y".into()]);
        a.on_operation(op(serde_json::json!({
            "revision": 1, "type": 65, "param1": "Ua", "param2": "00", "param3": "0"
        })));
        assert!(a.viewer.is_none());
        assert!(!a.full.contains_key("00") && a.full_lru.is_empty() && !a.qr.contains_key("00"));
        assert!(a.open_messages()[0].unsent);
    }

    #[test]
    fn downloaded_originals_are_dropped_oldest_first_but_not_the_one_on_screen() {
        let mut a = app();
        let media = |n: usize| FullMedia {
            data: vec![0; n],
            file_name: "x".into(),
            picture: None,
            note: None,
        };
        for id in ["a", "b", "c"] {
            a.remember_full(id.into(), media(10));
        }
        a.viewer = Some("a".into());
        a.trim_full(20);
        assert_eq!(a.full_lru, ["a", "c"], "the viewed one and the newest stay");
        assert!(!a.full.contains_key("b"));
        a.viewer = None;
        a.trim_full(5);
        assert_eq!(a.full_lru, ["c"], "the newest always stays");
    }
}
