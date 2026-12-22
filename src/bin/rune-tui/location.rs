use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coordinates {
    pub latitude: f64,
    pub longitude: f64,
}

impl Coordinates {
    pub fn new(latitude: f64, longitude: f64) -> Result<Self, LocationError> {
        if (-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude) {
            Ok(Self { latitude, longitude })
        } else {
            Err(LocationError::Failed(
                "the location provider returned invalid coordinates".into(),
            ))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocationError {
    /// Only the Linux location portal asks for permission.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    PermissionDenied,
    Unavailable(String),
    Failed(String),
}

impl fmt::Display for LocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PermissionDenied => {
                f.write_str("Location permission was denied; enter coordinates manually.")
            }
            Self::Unavailable(reason) | Self::Failed(reason) => f.write_str(reason),
        }
    }
}

/// How long an address lookup may take, connection included.
#[cfg_attr(test, allow(dead_code))] // tests never reach the network
const GEOCODE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// The most of a lookup's response that is read (Nominatim's answers are a few KiB).
#[cfg_attr(test, allow(dead_code))] // tests never reach the network
const GEOCODE_MAX_BODY: usize = 64 * 1024;
/// The longest address put into the form.
const ADDRESS_MAX_CHARS: usize = 300;

/// Reverse-geocode coordinates to a human-readable address via Nominatim
/// (OpenStreetMap). This sends the coordinates to a third party: callers only
/// ask when the user turned address lookup on. Returns `None` on network
/// failure, timeout, an oversized or invalid response, so the caller can
/// silently skip the address field. The text is cleaned of control
/// characters (it is drawn on the terminal) and shortened.
#[cfg_attr(test, allow(dead_code))] // tests never reach the network
pub async fn reverse_geocode(lat: f64, lon: f64) -> Option<String> {
    use futures_util::StreamExt;

    let url = format!(
        "https://nominatim.openstreetmap.org/reverse?format=json&lat={lat}&lon={lon}&zoom=18&addressdetails=1"
    );
    let client = reqwest::Client::builder().timeout(GEOCODE_TIMEOUT).build().ok()?;
    let resp = client
        .get(&url)
        .header("User-Agent", "rune-tui/0.1 (terminal LINE client)")
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    if resp.content_length().is_some_and(|n| n > GEOCODE_MAX_BODY as u64) {
        return None;
    }
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.ok()?;
        if body.len() + chunk.len() > GEOCODE_MAX_BODY {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let json: serde_json::Value = serde_json::from_slice(&body).ok()?;
    address_from_json(&json)
}

/// The address in a Nominatim answer: its display name, else the main
/// address parts, cleaned for the terminal; `None` when there is none.
fn address_from_json(json: &serde_json::Value) -> Option<String> {
    let raw = if let Some(display) = json.get("display_name").and_then(|v| v.as_str()) {
        display.to_owned()
    } else {
        let address = json.get("address")?;
        ["road", "suburb", "city", "town", "state", "country"]
            .iter()
            .filter_map(|k| address.get(*k).and_then(|v| v.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    // Line breaks become spaces and other control characters go (they could
    // drive the terminal); `clean` then shortens it.
    let raw: String = raw
        .chars()
        .filter_map(|c| match c {
            '\n' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    let cleaned = crate::plugins::clean(raw.trim(), ADDRESS_MAX_CHARS, false);
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

#[cfg(target_os = "linux")]
pub async fn current_location() -> Result<Coordinates, LocationError> {
    use std::time::Duration;

    use ashpd::desktop::location::{CreateSessionOptions, LocationProxy};
    use futures_util::StreamExt;

    let proxy = LocationProxy::new().await.map_err(map_portal_error)?;
    let session = proxy
        .create_session(CreateSessionOptions::default())
        .await
        .map_err(map_portal_error)?;
    let mut updates = match proxy.receive_location_updated().await {
        Ok(updates) => updates,
        Err(error) => {
            if let Err(close_error) = session.close().await {
                tracing::warn!("could not close failed device location session: {close_error}");
            }
            return Err(map_portal_error(error));
        }
    };

    let result = async {
        proxy
            .start(&session, None, Default::default())
            .await
            .map_err(map_portal_error)?
            .response()
            .map_err(map_portal_error)?;
        let update = tokio::time::timeout(Duration::from_secs(30), updates.next())
            .await
            .map_err(|_| {
                LocationError::Unavailable(
                    "The location provider did not return a fix; enter coordinates manually.".into(),
                )
            })?
            .ok_or_else(|| {
                LocationError::Unavailable(
                    "The location provider stopped; enter coordinates manually.".into(),
                )
            })?;
        Coordinates::new(update.latitude(), update.longitude())
    }
    .await;

    let close_result = session.close().await.map_err(map_portal_error);
    match (result, close_result) {
        (Err(error), Err(close_error)) => {
            tracing::warn!("could not close failed device location session: {close_error}");
            Err(error)
        }
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Ok(coordinates), Ok(())) => Ok(coordinates),
    }
}

#[cfg(not(target_os = "linux"))]
pub async fn current_location() -> Result<Coordinates, LocationError> {
    Err(LocationError::Unavailable(
        "Device location is unavailable on this platform; enter coordinates manually.".into(),
    ))
}

#[cfg(target_os = "linux")]
fn map_portal_error(error: ashpd::Error) -> LocationError {
    match error {
        ashpd::Error::Response(error) if error.to_string() == "Cancelled" => LocationError::PermissionDenied,
        ashpd::Error::PortalNotFound(_) => LocationError::Unavailable(
            "No desktop location provider is available; enter coordinates manually.".into(),
        ),
        error => LocationError::Failed(format!(
            "Could not get the current location ({error}); enter coordinates manually."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_accept_inclusive_geographic_bounds() {
        assert_eq!(
            Coordinates::new(-90.0, -180.0),
            Ok(Coordinates {
                latitude: -90.0,
                longitude: -180.0
            })
        );
        assert_eq!(
            Coordinates::new(90.0, 180.0),
            Ok(Coordinates {
                latitude: 90.0,
                longitude: 180.0
            })
        );
    }

    #[test]
    fn coordinates_reject_out_of_range_and_non_finite_values() {
        for (latitude, longitude) in [
            (90.1, 0.0),
            (-90.1, 0.0),
            (0.0, 180.1),
            (0.0, -180.1),
            (f64::NAN, 0.0),
            (0.0, f64::INFINITY),
        ] {
            assert!(Coordinates::new(latitude, longitude).is_err());
        }
    }

    #[test]
    fn addresses_are_cleaned_and_shortened() {
        let json = serde_json::json!({ "display_name": "Road\u{1b}]52;c;evil\u{7}\n1, Bangkok" });
        let address = address_from_json(&json).unwrap();
        assert!(!address.chars().any(char::is_control), "{address:?}");
        assert!(address.starts_with("Road") && address.ends_with("1, Bangkok"));
        let long = serde_json::json!({ "display_name": "x".repeat(5000) });
        assert_eq!(
            address_from_json(&long).unwrap().chars().count(),
            ADDRESS_MAX_CHARS
        );
        let parts = serde_json::json!({ "address": { "road": "Rama I", "city": "Bangkok", "x": "y" } });
        assert_eq!(address_from_json(&parts).as_deref(), Some("Rama I, Bangkok"));
        assert_eq!(address_from_json(&serde_json::json!({ "address": {} })), None);
        assert_eq!(
            address_from_json(&serde_json::json!({ "display_name": "\u{7} " })),
            None
        );
    }

    #[test]
    fn permission_denial_has_manual_entry_guidance() {
        assert!(
            LocationError::PermissionDenied
                .to_string()
                .contains("enter coordinates manually")
        );
    }
}
