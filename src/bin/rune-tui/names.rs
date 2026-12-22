//! Names and pictures of people and chats: looked up once per run for every
//! mid that is drawn (`want_names`, `resolve_names`), learned from any source
//! (`learn_names`, `learn_pictures`) and kept in the store's `users` table;
//! the friend list (`spawn_contacts`) and cached profile pictures.

use crate::*;

/// How long the friend list in the store is trusted before refreshing it.
const CONTACTS_MAX_AGE_MS: i64 = 12 * 3600 * 1000;

/// Refresh the friend list (names, pictures, mute settings) when the stored
/// copy is old.
pub fn spawn_contacts(client: Client, tx: mpsc::UnboundedSender<AppEvent>, store: Store, force: bool) {
    let fresh = store
        .get("cache.contacts_at")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .is_some_and(|at| now_ms() - at < CONTACTS_MAX_AGE_MS);
    if fresh && !force {
        return;
    }
    let (report, lost) = (
        tx.clone(),
        AppEvent::Failed(Job::Contacts, format!("friend list failed: {}", guard::LOST)),
    );
    guard::spawn(report, lost, async move {
        let res = async {
            let ids = client.contact_ids().await?;
            client.contacts(&ids).await
        }
        .await;
        match res {
            Ok(map) => {
                let at = now_ms().to_string();
                let _ = store.run(move |s| s.set("cache.contacts_at", &at)).await;
                let _ = tx.send(AppEvent::Contacts(map.into_values().collect()));
            }
            Err(e) => drop(tx.send(AppEvent::Failed(
                Job::Contacts,
                format!("friend list failed: {e}"),
            ))),
        }
    });
}

/// How long before a name that could not be looked up is asked for again.
const NAME_RETRY: Duration = Duration::from_secs(60);

/// Images kept in the store before the oldest are dropped.
pub const IMAGE_CACHE_BYTES: u64 = 256 * 1024 * 1024;

/// Store key of a profile/group picture at one size.
pub fn picture_key(path: &str, size: PictureSize) -> String {
    let size = match size {
        PictureSize::Full => "full",
        PictureSize::Preview => "preview",
        PictureSize::Small => "small",
    };
    format!("pic:{size}:{path}")
}

/// Store key of a cover picture (by its OBS path).
pub fn cover_key(obs_path: &str) -> String {
    format!("cover:{obs_path}")
}

/// A profile/group picture from the store, else downloaded and stored.
/// The second value says whether it was downloaded now.
pub async fn cached_picture(
    client: &Client,
    store: &Store,
    path: &str,
    size: PictureSize,
) -> Option<(Vec<u8>, bool)> {
    let key = picture_key(path, size);
    let k = key.clone();
    if let Ok(Some(b)) = store.run(move |s| s.image(&k)).await {
        return Some((b, false));
    }
    let b = match client.download_picture(path, size).await {
        Ok(b) => b,
        Err(e) => {
            tracing::debug!(path, "picture download failed: {e}");
            return None;
        }
    };
    let (_, b) = store.run(move |s| (s.put_image(&key, &b), b)).await;
    Some((b, true))
}

/// A mid `getContactsV2` / `getChats` can look up (not empty, not a square).
/// Mids are either `U`/`C`/`R` + 32 hex digits or, as most are now, 44
/// base64url characters (`-` and `_` included; live).
pub fn resolvable(mid: &str) -> bool {
    mid.len() >= 8
        && mid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && matches!(MidType::of(mid), MidType::User | MidType::Group | MidType::Room)
}

/// Contacts for `mids`; when a batch is refused (one bad mid can fail it),
/// split it so the rest still resolve.
/// Mids whose own request failed are added to `failed` (the others were
/// answered, or are unknown to LINE).
async fn contacts_lenient(
    client: &Client,
    mids: &[String],
    failed: &mut Vec<String>,
) -> HashMap<String, Contact> {
    let mut out = HashMap::new();
    let mut todo = vec![mids];
    while let Some(part) = todo.pop() {
        match client.contacts(part).await {
            Ok(cs) => out.extend(cs),
            Err(e) if part.len() > 1 => {
                tracing::debug!("getContactsV2 for {} mids failed ({e}); splitting", part.len());
                let (a, b) = part.split_at(part.len() / 2);
                todo.extend([a, b]);
            }
            Err(e) => {
                tracing::debug!("getContactsV2 {}: {e}", part[0]);
                failed.extend_from_slice(part);
            }
        }
    }
    out
}

/// Chats for `mids`, split like [`contacts_lenient`] when a batch is refused.
async fn chats_lenient(client: &Client, mids: &[String], failed: &mut Vec<String>) -> Vec<Chat> {
    let mut out = Vec::new();
    let mut todo = vec![mids];
    while let Some(part) = todo.pop() {
        match client.chats(part).await {
            Ok(cs) => out.extend(cs),
            Err(e) if part.len() > 1 => {
                tracing::debug!("getChats for {} mids failed ({e}); splitting", part.len());
                let (a, b) = part.split_at(part.len() / 2);
                todo.extend([a, b]);
            }
            Err(e) => {
                tracing::debug!("getChats {}: {e}", part[0]);
                failed.extend_from_slice(part);
            }
        }
    }
    out
}

/// Look up display names and pictures for users (contacts) and groups
/// (chats). Every view takes both from here (or from the friend list and
/// profile pages, which post the same events).
pub async fn resolve_names(client: &Client, tx: &mpsc::UnboundedSender<AppEvent>, mids: Vec<String>) {
    lookup_names(client, mids).await.post(tx);
}

/// What one round of name lookups found.
#[derive(Default)]
pub struct Lookup {
    pub names: HashMap<String, String>,
    pub pictures: HashMap<String, Option<String>>,
    pub mutes: HashMap<String, bool>,
    pub members: HashMap<String, (Vec<String>, Vec<String>)>,
    /// Answered, or unknown to LINE (a group we left): not asked again this run.
    pub looked_up: Vec<String>,
}

impl Lookup {
    /// Tell the app what was found.
    pub fn post(self, tx: &mpsc::UnboundedSender<AppEvent>) {
        if !self.members.is_empty() {
            let _ = tx.send(AppEvent::Members(self.members));
        }
        if !self.mutes.is_empty() {
            let _ = tx.send(AppEvent::Mutes(self.mutes));
        }
        if !self.pictures.is_empty() {
            let _ = tx.send(AppEvent::Pictures(self.pictures));
        }
        if !self.names.is_empty() {
            let _ = tx.send(AppEvent::Names(self.names));
        }
        if !self.looked_up.is_empty() {
            let _ = tx.send(AppEvent::LookedUp(self.looked_up));
        }
    }
}

/// Look up the names, pictures, mute settings (and, for groups, members) of `mids`.
pub async fn lookup_names(client: &Client, mids: Vec<String>) -> Lookup {
    let mut mids: Vec<String> = mids.into_iter().filter(|m| resolvable(m)).collect();
    mids.sort();
    mids.dedup();
    let (groups, users): (Vec<String>, Vec<String>) = mids
        .iter()
        .cloned()
        .partition(|m| MidType::of(m) != MidType::User);
    let mut found = Lookup::default();
    let mut failed = Vec::new();
    if !users.is_empty() {
        let cs = contacts_lenient(client, &users, &mut failed).await;
        for (mid, c) in cs {
            // `None` too: the picture was removed (or is not shown to us).
            found.pictures.insert(mid.clone(), c.picture());
            found.mutes.insert(mid.clone(), c.notifications_disabled());
            found.names.insert(mid, c.name().to_owned());
        }
    }
    if !groups.is_empty() {
        for c in chats_lenient(client, &groups, &mut failed).await {
            found.pictures.insert(c.chat_mid.clone(), c.picture());
            found.mutes.insert(c.chat_mid.clone(), c.notifications_disabled());
            found
                .members
                .insert(c.chat_mid.clone(), (c.member_mids(), c.invitee_mids()));
            found.names.insert(c.chat_mid.clone(), c.chat_name.clone());
        }
    }
    mids.retain(|m| !failed.contains(m));
    found.looked_up = mids;
    found
}

impl App {
    pub fn name(&self, mid: &str) -> String {
        if mid == self.me {
            return "You".into();
        }
        match self.names.get(mid).filter(|n| !n.is_empty()) {
            Some(n) => n.clone(),
            None => {
                // Whatever is shown without a name gets looked up after this frame.
                if let Ok(mut misses) = self.name_misses.try_borrow_mut() {
                    misses.insert(mid.to_owned());
                }
                format!("{}…", mid.get(..8).unwrap_or(mid))
            }
        }
    }

    /// Start a lookup for the names and pictures of `mids` that were not
    /// looked up this run and were not asked for in the last `NAME_RETRY`.
    pub fn want_names(&mut self, mids: impl IntoIterator<Item = String>) {
        let now = std::time::Instant::now();
        let mut ask: Vec<String> = Vec::new();
        for mid in mids {
            if !resolvable(&mid)
                || mid == self.me
                // Answered this run (a group we left stays nameless: not asked again).
                || self.looked_up.contains(&mid)
                || ask.contains(&mid)
                || self
                    .name_requests
                    .get(&mid)
                    .is_some_and(|at| now.duration_since(*at) < NAME_RETRY)
            {
                continue;
            }
            self.name_requests.insert(mid.clone(), now);
            ask.push(mid);
        }
        if !ask.is_empty() {
            let (client, tx) = (self.client.clone(), self.tx.clone());
            tokio::spawn(async move { resolve_names(&client, &tx, ask).await });
        }
    }

    /// Look up every name that was drawn as a bare mid.
    pub fn request_missing_names(&mut self) {
        let mut misses = std::mem::take(&mut *self.name_misses.borrow_mut());
        // Hidden (nameless) groups are never drawn: ask for them here, so one
        // that only lacks its name yet shows up once it has it.
        misses.extend(
            self.chats
                .iter()
                .filter(|c| !self.looked_up.contains(&c.mid) && self.hidden(c))
                .map(|c| c.mid.clone()),
        );
        if !misses.is_empty() {
            self.want_names(misses);
        }
    }

    /// Remember names and pictures in the store's user table (keeping what
    /// a profile page learned there), so everyone shows by name on the next
    /// start too, group members who are not friends included.
    pub fn persist_users(&self, mids: &[String]) {
        for mid in mids {
            let Some(name) = self.names.get(mid).filter(|n| !n.is_empty()) else {
                continue;
            };
            let old = self.store.user(mid).ok().flatten();
            let mut row = old.clone().unwrap_or_else(|| UserRow {
                mid: mid.clone(),
                ..Default::default()
            });
            row.name = name.clone();
            if let Some(p) = self.picture_paths.get(mid) {
                row.picture = Some(p.clone());
            }
            if old.is_none_or(|o| {
                UserRow { updated: 0, ..o }
                    != UserRow {
                        updated: 0,
                        ..row.clone()
                    }
            }) {
                self.saved(self.store.upsert_user(&row));
            }
        }
    }

    pub fn known_name(&self, mid: &str) -> Option<&str> {
        self.names.get(mid).map(String::as_str).filter(|n| !n.is_empty())
    }

    /// Names learned from any source: shown everywhere (chat list, messages,
    /// open profile pages) and kept for the next start.
    pub fn learn_names(&mut self, n: HashMap<String, String>) {
        let selected = self.selected_mid();
        let profile_name = n.get(&self.me).cloned();
        let changed: Vec<String> = n
            .iter()
            .filter(|(mid, name)| self.names.get(*mid) != Some(name))
            .map(|(mid, _)| mid.clone())
            .collect();
        self.names.extend(n);
        if let Some(name) = profile_name {
            self.saved(self.store.set_profile_name(&name));
        }
        for mid in &changed {
            self.persist_chat(mid);
            if mid != &self.me
                && let Some(name) = self.names.get(mid).filter(|n| !n.is_empty())
                && let Some(Load::Ready(p)) = self.profiles.get_mut(mid)
            {
                p.name = name.clone();
            }
        }
        self.persist_users(&changed);
        self.select_chat_mid(selected.as_deref());
    }

    /// Picture paths learned from any source (`None`: no picture). A
    /// changed picture drops the old avatar (fetched again where drawn) and
    /// refreshes a profile page that shows it.
    pub fn learn_pictures(&mut self, p: HashMap<String, Option<String>>) {
        self.learn_pictures_from(p, None);
    }

    /// [`App::learn_pictures`], except for the profile page of `fresh`,
    /// which already shows the new picture.
    pub fn learn_pictures_from(&mut self, p: HashMap<String, Option<String>>, fresh: Option<&str>) {
        for (mid, path) in p {
            let path = path.filter(|p| !p.trim().is_empty());
            if self.picture_paths.get(&mid) == path.as_ref() {
                continue;
            }
            match path {
                Some(path) => drop(self.picture_paths.insert(mid.clone(), path)),
                None => {
                    self.picture_paths.remove(&mid);
                    // `persist_users` keeps a stored picture; this one is gone.
                    if let Ok(Some(u)) = self.store.user(&mid)
                        && u.picture.is_some()
                    {
                        self.saved(self.store.upsert_user(&UserRow { picture: None, ..u }));
                    }
                }
            }
            self.avatars.remove(&mid);
            self.retry.forget(&Job::Avatar(mid.clone()));
            self.persist_chat(&mid);
            self.persist_users(std::slice::from_ref(&mid));
            if fresh == Some(mid.as_str()) {
                continue;
            }
            if self.profile.contains(&mid) {
                if matches!(self.profiles.get(&mid), Some(Load::Ready(_))) {
                    // Shown as it is until the new one arrives.
                    self.fetch_profile(&mid, false);
                }
            } else {
                self.profiles.remove(&mid);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    /// A 44-character base64url mid, the format most mids have now (live).
    const B64_USER: &str = "Ud_x-7Kq2mZ0vN3pR8sT1uW4yA6bC9eF5gH0jL2nP4rs";

    #[tokio::test]
    async fn unknown_names_are_looked_up_once_per_retry_window() {
        let mut a = app();
        let stranger = "u0123456789abcdef0123456789abcdef".to_owned();
        assert!(a.name(&stranger).ends_with('…'));
        assert!(a.name_misses.borrow().contains(&stranger));
        a.request_missing_names();
        assert!(a.name_requests.contains_key(&stranger));
        // Asked again within the window: no new request.
        let first = a.name_requests[&stranger];
        a.want_names([stranger.clone()]);
        assert_eq!(a.name_requests[&stranger], first);
        // Squares, junk and our own mid are never sent.
        a.want_names(["".into(), "s0123456789".into(), "Ume".into()]);
        assert_eq!(a.name_requests.len(), 1);
    }

    #[test]
    fn stranger_names_survive_a_restart() {
        let a = app();
        let mid = "u0123456789abcdef0123456789abcdef".to_owned();
        let mut a = a;
        a.names.insert(mid.clone(), "Carol".into());
        a.picture_paths.insert(mid.clone(), "/p/x".into());
        a.persist_users(std::slice::from_ref(&mid));
        let u = a.store.user(&mid).unwrap().unwrap();
        assert_eq!((u.name.as_str(), u.picture.as_deref()), ("Carol", Some("/p/x")));
        // What a profile page stored is kept when the name changes.
        a.store
            .upsert_user(&UserRow {
                status: "busy".into(),
                ..u
            })
            .unwrap();
        a.names.insert(mid.clone(), "Caz".into());
        a.persist_users(std::slice::from_ref(&mid));
        let u = a.store.user(&mid).unwrap().unwrap();
        assert_eq!((u.name.as_str(), u.status.as_str()), ("Caz", "busy"));
        // A fresh App reads the names back.
        let (tx, _rx) = mpsc::unbounded_channel();
        let b = App::new(test_client(Config::default()), "Ume".into(), tx, a.store.clone());
        assert_eq!(b.name(&mid), "Caz");
    }

    #[tokio::test]
    async fn hidden_groups_are_looked_up_once() {
        let mut a = app();
        let gone = "CdpW4R3F0NeM_h2mSKjJxSVY4aHmqIiqH1_PpkKKcLkk".to_owned();
        a.chats.push(ChatEntry {
            mid: gone.clone(),
            ..Default::default()
        });
        // Never drawn, still asked for.
        a.request_missing_names();
        assert!(a.name_requests.contains_key(&gone));
        // LINE answered without it (a group we left): not asked again this run.
        a.on_event(AppEvent::LookedUp(vec![gone.clone()]));
        a.name_requests.clear();
        a.request_missing_names();
        assert!(a.name_requests.is_empty());
    }

    #[test]
    fn base64url_mids_are_looked_up() {
        assert_eq!(B64_USER.len(), 44);
        assert!(resolvable(B64_USER));
        assert!(resolvable("CdpW4R3F0NeM_h2mSKjJxSVY4aHmqIiqH1_PpkKKcLkk"));
        assert!(resolvable("u0123456789abcdef0123456789abcdef"));
        // Squares, short ids and anything that is not a mid stay out.
        for bad in [
            "",
            "Ume",
            "s0123456789",
            "Uabc/def0123",
            "Uabc def0123",
            "Uäöü01234567",
        ] {
            assert!(!resolvable(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn drawn_avatar_without_picture_is_looked_up_once() {
        let mut a = app();
        let mid = B64_USER.to_owned();
        // A name from the store, but no picture: the old code never asked.
        a.names.insert(mid.clone(), "Dee".into());
        assert!(!a.avatar_ready(&mid));
        assert!(a.name_misses.borrow().contains(&mid));
        a.request_missing_names();
        assert!(a.name_requests.contains_key(&mid));
        // The lookup answers: the picture is loaded where it is drawn.
        a.on_event(AppEvent::Pictures(HashMap::from([(
            mid.clone(),
            Some("/0hpic".into()),
        )])));
        a.on_event(AppEvent::LookedUp(vec![mid.clone()]));
        assert!(!a.avatar_ready(&mid));
        a.start_media();
        assert!(matches!(a.avatars.get(&mid), Some(Load::Loading)));
        // Not asked again this run, even after the retry window.
        assert!(a.name_misses.borrow().is_empty());
        a.name_requests.clear();
        a.want_names([mid.clone()]);
        assert!(a.name_requests.is_empty());
        // Kept for the next start.
        assert_eq!(
            a.store.user(&mid).unwrap().unwrap().picture.as_deref(),
            Some("/0hpic")
        );
    }

    #[tokio::test]
    async fn stored_picture_is_refreshed_once_per_run() {
        let mut a = app();
        let mid = B64_USER.to_owned();
        a.names.insert(mid.clone(), "Dee".into());
        a.picture_paths.insert(mid.clone(), "/0hold".into());
        // The stored picture is shown at once and checked in the next round.
        assert!(!a.avatar_ready(&mid));
        a.start_media();
        assert!(matches!(a.avatars.get(&mid), Some(Load::Loading)));
        assert!(a.name_misses.borrow().contains(&mid));
        a.request_missing_names();
        assert!(a.name_requests.contains_key(&mid));
    }

    #[test]
    fn removed_picture_drops_the_stale_one_everywhere() {
        let mut a = app();
        let mid = B64_USER.to_owned();
        a.names.insert(mid.clone(), "Dee".into());
        a.picture_paths.insert(mid.clone(), "/0hold".into());
        a.persist_users(std::slice::from_ref(&mid));
        a.avatars.insert(mid.clone(), Load::Failed("no picture".into()));
        a.on_event(AppEvent::Pictures(HashMap::from([(mid.clone(), None)])));
        assert!(!a.picture_paths.contains_key(&mid));
        assert!(!a.avatars.contains_key(&mid));
        assert_eq!(a.store.user(&mid).unwrap().unwrap().picture, None);
        // Nothing to load now, and nothing marked as loading forever.
        assert!(!a.avatar_ready(&mid));
        assert!(!a.avatars.contains_key(&mid));
    }

    #[test]
    fn profile_page_picture_reaches_the_chat_list() {
        let mut a = app();
        let mid = B64_USER.to_owned();
        a.names.insert(mid.clone(), "Dee".into());
        a.avatars.insert(mid.clone(), Load::Failed("no picture".into()));
        a.on_event(AppEvent::ProfilePicture(mid.clone(), Some("/0hnew".into())));
        assert_eq!(a.picture_paths[&mid], "/0hnew");
        // The avatar is fetched again with the new path where it is drawn.
        assert!(!a.avatars.contains_key(&mid));
        assert!(a.looked_up.contains(&mid));
        assert_eq!(
            a.store.user(&mid).unwrap().unwrap().picture.as_deref(),
            Some("/0hnew")
        );
    }

    #[test]
    fn invitation_picture_replaces_the_stale_avatar() {
        let mut a = app();
        a.picture_paths.insert("Cgroup".into(), "/0hold".into());
        a.avatars.insert("Cgroup".into(), Load::Loading);
        let chat: Chat = serde_json::from_value(serde_json::json!({
            "chatMid": "Cgroup", "chatName": "Club", "picturePath": "/0hnew"
        }))
        .unwrap();
        a.on_invitations(vec![chat], true);
        assert_eq!(a.picture_paths["Cgroup"], "/0hnew");
        assert!(!a.avatars.contains_key("Cgroup"));
    }

    #[test]
    fn friend_list_refresh_reaches_every_view() {
        let mut a = app();
        a.picture_paths.insert("Ua".into(), "/old".into());
        a.avatars.insert("Ua".into(), Load::Loading);
        let c: Contact = serde_json::from_value(serde_json::json!({
            "mid": "Ua", "displayName": "Alice", "statusMessage": "", "picturePath": "/new"
        }))
        .unwrap();
        a.on_event(AppEvent::Contacts(vec![c]));
        assert_eq!(a.name("Ua"), "Alice");
        assert_eq!(a.picture_paths["Ua"], "/new");
        // The old picture's avatar is dropped, to be fetched with the new path.
        assert!(!a.avatars.contains_key("Ua"));
        // Kept for the next start.
        assert_eq!(a.store.user("Ua").unwrap().unwrap().name, "Alice");
    }
}
