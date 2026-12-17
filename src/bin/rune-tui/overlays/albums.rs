//! Group albums. LINE's Chrome protocol cannot list albums, so this works
//! from the album posts a chat receives ("X added photos to «album»"): they
//! are grouped by album, and picking a photo shows it in the viewer. Album
//! posts are ordinary media messages otherwise (inline picture, `s`/`o`).

use crate::*;

/// The media kind an album post stands for (`IMAGE`, or `VIDEO` for a video).
fn album_media_type(m: &Message) -> Option<i64> {
    let post = m.album_post()?;
    let first = post.media.first()?;
    Some(if first.is_video() { ct::VIDEO } else { ct::IMAGE })
}

/// The content type to treat a message's media as: album posts count as
/// pictures (or videos), everything else is what it says.
pub fn media_type(m: &Message) -> i64 {
    album_media_type(m).unwrap_or(m.content_type)
}

/// One album seen in a chat.
pub struct AlbumSeen {
    pub id: String,
    pub name: String,
    /// `(message id, sender, time, photos in the post)`, newest first.
    pub posts: Vec<(String, String, i64, usize)>,
}

impl App {
    /// Album posts of `chat`: the stored ones (read by index, so opening
    /// the menu never loads the whole history) plus loaded ones not stored yet.
    /// Read fresh each time, so new, renamed and unsent posts always show.
    pub fn albums_of(&self, chat: &str) -> Vec<AlbumSeen> {
        let mut seen: HashMap<String, (Message, i64)> = HashMap::new();
        for sm in self.store.album_posts(chat).unwrap_or_default() {
            let t = sm.message.created_time.unwrap_or(0);
            seen.insert(sm.message.id.clone(), (sm.message, t));
        }
        for m in self.messages.get(chat).into_iter().flatten() {
            if m.unsent {
                // Unsent here but maybe not yet in the store.
                seen.remove(&m.id);
                continue;
            }
            if let Some(raw) = m
                .raw
                .as_ref()
                .filter(|r| r.content_type == rune::album::POST_NOTIFICATION)
            {
                seen.entry(m.id.clone()).or_insert_with(|| (raw.clone(), m.time));
            }
        }
        let mut posts: Vec<(rune::AlbumPost, String, String, i64)> = seen
            .into_iter()
            .filter_map(|(id, (m, t))| Some((m.album_post()?, id, m.from, t)))
            .collect();
        posts.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| message_id_cmp(&b.1, &a.1)));
        let mut albums: Vec<AlbumSeen> = Vec::new();
        for (p, id, from, t) in posts {
            let entry = match albums.iter().position(|a| a.id == p.album_id) {
                Some(i) => &mut albums[i],
                None => {
                    albums.push(AlbumSeen {
                        id: p.album_id.clone(),
                        name: String::new(),
                        posts: Vec::new(),
                    });
                    albums.last_mut().unwrap()
                }
            };
            // Newest first, so the first name seen is the current one.
            if entry.name.is_empty() {
                entry.name = p.album_name.clone();
            }
            entry.posts.push((id, from, t, p.media.len().max(1)));
        }
        albums
    }

    /// The chat menu's "Albums": every album the chat's history mentions.
    pub fn albums_menu(&mut self, chat: &str) {
        if self.open.as_deref() != Some(chat) {
            self.open_chat(chat.to_owned());
        }
        let albums = self.albums_of(chat);
        if albums.is_empty() {
            self.status = "no album posts in this chat's history (LINE's Chrome protocol cannot \
                           list albums; they show up here once someone adds photos)"
                .into();
            return;
        }
        let items = albums
            .into_iter()
            .map(|a| {
                let photos: usize = a.posts.iter().map(|p| p.3).sum();
                let newest = a.posts.first().map_or(0, |p| p.2);
                let name = if a.name.is_empty() {
                    "(unnamed album)".to_owned()
                } else {
                    a.name
                };
                (
                    format!(
                        "🖼 {} · {photos} photo{} · {}",
                        ellipsize(&name, 36),
                        if photos == 1 { "" } else { "s" },
                        chat_time(newest)
                    ),
                    Action::AlbumPhotos(chat.to_owned(), a.id),
                )
            })
            .collect();
        self.open_menu(" Albums ", items);
    }

    /// The posts of one album; picking one opens it in the viewer.
    pub fn album_photos_menu(&mut self, chat: &str, album_id: &str) {
        let Some(album) = self.albums_of(chat).into_iter().find(|a| a.id == album_id) else {
            self.status = "that album is no longer in the history".into();
            return;
        };
        let items = album
            .posts
            .iter()
            .map(|(id, from, t, n)| {
                let more = if *n > 1 {
                    format!(" (+{} not shown)", n - 1)
                } else {
                    String::new()
                };
                (
                    format!("📷 {} · {}{more}", self.name(from), hhmm(*t)),
                    Action::ViewMessage(chat.to_owned(), id.clone()),
                )
            })
            .collect();
        let title = if album.name.is_empty() {
            " Album ".to_owned()
        } else {
            format!(" {} ", ellipsize(&album.name, 40))
        };
        self.open_menu(title, items);
    }

    /// Select a message of `chat` (loading older stored history if needed)
    /// and show its media in the viewer.
    pub fn view_message(&mut self, chat: &str, id: &str) {
        if self.show_message(chat, id) {
            self.open_viewer();
        } else {
            self.status = "that photo's message is not in the loaded history".into();
        }
    }

    /// Open `chat` with message `id` selected, loading the stored stretch
    /// from it to the loaded history first if need be (which keeps the
    /// history contiguous without reading all of it). False if `id` is not
    /// stored in `chat`.
    pub fn show_message(&mut self, chat: &str, id: &str) -> bool {
        if self.open.as_deref() != Some(chat) {
            self.open_chat(chat.to_owned());
        }
        if !self.open_messages().iter().any(|m| m.id == id) {
            let oldest = self
                .open_messages()
                .iter()
                .find(|m| !m.id.is_empty())
                .map(|m| m.id.clone());
            let older: Vec<UiMsg> = self
                .store
                .messages_from(chat, id, oldest.as_deref())
                .unwrap_or_default()
                .iter()
                .filter_map(stored_to_ui)
                .collect();
            if older.first().is_some_and(|m| m.id == id) {
                self.prepend(chat, older);
            }
        }
        match self.open_messages().iter().position(|m| m.id == id) {
            Some(i) => {
                self.select_msg(Some(i));
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn album_posts_count_as_pictures() {
        let mut m = Message {
            content_type: 16,
            ..Default::default()
        };
        for (k, v) in [
            ("serviceType", "AB"),
            ("albumId", "1"),
            ("albumName", "Trip"),
            ("locKey", "BT"),
            ("mediaOid", "o1"),
            ("mediaType", "I"),
        ] {
            m.content_metadata.insert(k.into(), v.into());
        }
        assert_eq!(media_type(&m), ct::IMAGE);
        m.content_metadata.insert("mediaType".into(), "V".into());
        assert_eq!(media_type(&m), ct::VIDEO);
        m.content_metadata.insert("serviceType".into(), "GB".into());
        assert_eq!(media_type(&m), 16);
    }
}

#[cfg(test)]
mod app_tests {
    use super::*;
    use crate::test_support::*;

    fn album_post(id: &str, t: i64, album: &str, name: &str) -> Message {
        let mut m = Message {
            id: id.into(),
            from: "Ua".into(),
            to: "Ua".into(),
            content_type: rune::album::POST_NOTIFICATION,
            created_time: Some(t),
            ..Default::default()
        };
        for (k, v) in [
            ("serviceType", "AB"),
            ("albumId", album),
            ("albumName", name),
            ("locKey", "BT"),
            ("mediaOid", "o1"),
            ("mediaType", "I"),
        ] {
            m.content_metadata.insert(k.into(), v.into());
        }
        m
    }

    #[test]
    fn albums_come_from_indexed_posts_and_stay_current() {
        let mut a = app();
        let mut msgs: Vec<Message> = (1..=500)
            .map(|i| Message {
                id: (1000 + i).to_string(),
                from: "Ua".into(),
                to: "Ua".into(),
                created_time: Some(i * 10),
                text: Some("hi".into()),
                ..Default::default()
            })
            .collect();
        msgs.push(album_post("2001", 15, "A1", "Old name"));
        msgs.push(album_post("2002", 25, "A2", "Beach"));
        msgs.push(album_post("2003", 35, "A1", "Trip"));
        a.store.put_messages("Ua", &msgs, None).unwrap();
        let albums = a.albums_of("Ua");
        let summary: Vec<(&str, &str, usize)> = albums
            .iter()
            .map(|x| (x.id.as_str(), x.name.as_str(), x.posts.len()))
            .collect();
        assert_eq!(summary, [("A1", "Trip", 2), ("A2", "Beach", 1)]);
        // A post only in memory (not stored yet) counts; an unsent one does not.
        let mut ui = to_ui(&album_post("2004", 45, "A3", "New"), None).unwrap();
        ui.raw = Some(album_post("2004", 45, "A3", "New"));
        a.messages.get_mut("Ua").unwrap().push(ui);
        a.store.mark_unsent("2002").unwrap();
        let ids: Vec<String> = a.albums_of("Ua").into_iter().map(|x| x.id).collect();
        assert_eq!(ids, ["A3", "A1"]);
    }

    #[tokio::test]
    async fn viewing_an_album_photo_loads_only_the_history_up_to_it() {
        let mut a = app();
        let mut msgs: Vec<Message> = (1..=300)
            .map(|i| Message {
                id: (1000 + i).to_string(),
                from: "Ua".into(),
                to: "Ua".into(),
                created_time: Some(i * 10),
                text: Some("hi".into()),
                ..Default::default()
            })
            .collect();
        msgs.insert(100, album_post("1100", 1000, "A1", "Trip"));
        msgs.retain(|m| m.id != "1100" || m.content_type != 0);
        a.store.put_messages("Ua", &msgs, None).unwrap();
        // The open chat shows the newest 50 stored messages.
        let newest: Vec<UiMsg> = a
            .store
            .messages("Ua", 50, None)
            .unwrap()
            .iter()
            .filter_map(stored_to_ui)
            .collect();
        a.messages.insert("Ua".into(), newest);
        a.open = Some("Ua".into());
        a.view_message("Ua", "1100");
        let loaded = a.open_messages();
        assert_eq!(loaded.first().map(|m| m.id.as_str()), Some("1100"));
        // Contiguous and no more than needed: 1100..=1300.
        assert_eq!(loaded.len(), 201);
        assert!(
            loaded
                .windows(2)
                .all(|w| message_id_cmp(&w[0].id, &w[1].id).is_lt())
        );
    }
}
