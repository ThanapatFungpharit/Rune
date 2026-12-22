//! What a LINE message looks like in the chat: the text or one-line summary
//! of each kind of message (`describe`), calls, unsent messages and the
//! conversion to the UI's own message type (`to_ui`, `stored_to_ui`).

use crate::*;

/// What to show for a message.
fn describe(m: &Message, e2ee_error: Option<&str>) -> Option<String> {
    if let Some(e) = e2ee_error {
        return Some(format!("🔒 [cannot decrypt: {e}]"));
    }
    let meta = &m.content_metadata;
    let file = || meta.get("FILE_NAME").cloned().unwrap_or_default();
    Some(match m.content_type {
        ct::TEXT => {
            if m.is_e2ee() {
                "🔒 [sealed]".into()
            } else {
                m.text.clone().unwrap_or_default()
            }
        }
        ct::IMAGE => "🖼  [image]".into(),
        ct::VIDEO => format!(
            "🎞  [video {}s]",
            meta.get("DURATION")
                .and_then(|d| d.parse::<u64>().ok())
                .unwrap_or(0)
                / 1000
        ),
        ct::AUDIO => "🎤 [audio]".into(),
        ct::CALL => call_line(m),
        ct::STICKER => match meta.get("STKTXT").map(String::as_str) {
            Some(t) if !t.is_empty() && t != "[Sticker]" => format!("[sticker {t}]"),
            _ => "[sticker]".into(),
        },
        ct::CONTACT => format!(
            "👤 [contact {}]",
            meta.get("displayName").cloned().unwrap_or_default()
        ),
        ct::FILE => format!("📎 [file {}]", file()),
        ct::LOCATION => {
            let title = m
                .extra
                .get("location")
                .and_then(|l| l.get("title"))
                .and_then(|t| t.as_str())
                .unwrap_or("");
            format!("📍 [location {title}]")
        }
        ct::FLEX => format!(
            "[{}]",
            meta.get("ALT_TEXT")
                .cloned()
                .unwrap_or_else(|| "flex message".into())
        ),
        rune::album::POST_NOTIFICATION => match m.album_post() {
            Some(p) => {
                let what = match p.kind {
                    rune::AlbumPostKind::Created => "created the album",
                    _ => "added to the album",
                };
                let more = match p.media.len() {
                    0 | 1 => String::new(),
                    n => format!(" (+{} more)", n - 1),
                };
                format!("🖼  {what} «{}»{more}", p.album_name)
            }
            None => "[timeline post]".into(),
        },
        // Chat events (joins, settings) are not shown, except album changes.
        rune::album::CHAT_EVENT => format!("🖼  {}", m.album_event()?.describe()),
        other => format!("[message type {other}]"),
    })
}

/// "📞 Voice call · 3:12", "📹 Group video call started", …
fn call_line(m: &Message) -> String {
    use rune::{CallMedia, CallOutcome};
    let Some(call) = m.call() else {
        return String::new();
    };
    let icon = match call.media {
        CallMedia::Voice => "📞",
        CallMedia::Video => "📹",
        CallMedia::Live => "📺",
    };
    let missed = matches!(
        call.outcome,
        CallOutcome::Unanswered | CallOutcome::Declined | CallOutcome::Busy
    );
    format!("{icon} {call}{}", if missed { " ✗" } else { "" })
}

/// What an unsent message turns into.
pub const UNSENT_TEXT: &str = "🚫 message unsent";

pub fn to_ui(m: &Message, e2ee_error: Option<&str>) -> Option<UiMsg> {
    let text = describe(m, e2ee_error)?;
    let has_media = matches!(
        media_type(m),
        ct::IMAGE | ct::VIDEO | ct::AUDIO | ct::FILE | ct::STICKER
    );
    Some(UiMsg {
        id: m.id.clone(),
        from: m.from.clone(),
        time: m.created_time.unwrap_or_else(now_ms),
        text,
        raw: has_media.then(|| m.clone()),
        reply_to: m.reply_to().map(str::to_owned),
        forwarded: m.is_forwarded(),
        reactions: m.reactions(),
        unsent: false,
        delivered: m.delivered_time().or(m.created_time).unwrap_or(0),
        plain: m.content_type == ct::TEXT && !m.is_e2ee() && e2ee_error.is_none(),
        written: matches!(
            m.content_type,
            ct::TEXT
                | ct::IMAGE
                | ct::VIDEO
                | ct::AUDIO
                | ct::STICKER
                | ct::CONTACT
                | ct::FILE
                | ct::LOCATION
        ),
    })
}

pub fn stored_to_ui(sm: &rune::store::StoredMessage) -> Option<UiMsg> {
    let mut ui = to_ui(&sm.message, sm.e2ee_error.as_deref())?;
    if sm.unsent {
        ui.unsent = true;
        ui.text = UNSENT_TEXT.into();
    }
    Some(ui)
}

/// Chat-list summary of a message.
pub fn preview_of(m: &Message) -> String {
    describe(m, None).unwrap_or_default()
}

/// Chat-list summary of a stored message (an unsent one says so, as it does
/// when the operation arrives live).
pub fn preview_of_stored(sm: &StoredMessage) -> String {
    if sm.unsent {
        UNSENT_TEXT.into()
    } else {
        preview_of(&sm.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_messages() {
        let mut m = Message {
            content_type: ct::FILE,
            ..Default::default()
        };
        m.content_metadata.insert("FILE_NAME".into(), "a.pdf".into());
        assert_eq!(describe(&m, None).unwrap(), "📎 [file a.pdf]");
        m.content_type = 18;
        assert!(describe(&m, None).is_none());

        let mut call = Message {
            content_type: ct::CALL,
            ..Default::default()
        };
        call.content_metadata.insert("TYPE".into(), "V".into());
        call.content_metadata.insert("DURATION".into(), "75000".into());
        assert_eq!(describe(&call, None).unwrap(), "📹 Video call · 1:15");
        call.content_metadata.insert("RESULT".into(), "REJECTED".into());
        assert_eq!(describe(&call, None).unwrap(), "📹 Video call · declined ✗");
    }
}
