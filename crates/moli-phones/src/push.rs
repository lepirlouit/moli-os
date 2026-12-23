//! Notifications to a phone, through Expo's push service (the app's token,
//! given at pairing), which hands them to Apple or Google. What goes there
//! is short: a title and a line, nothing else of the house.

use std::time::Duration;

use http::{Method, Request};
use http_body_util::Full;
use serde_json::{Value as Json, json};

const HOST: &str = "exp.host";
const PATH: &str = "/--/api/v2/push/send";
const MAX_BODY: usize = 1000;

/// « Title\nBody » or just a body (titled « Moli »), bounded.
pub(crate) fn message(text: &str) -> Option<(String, String)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (title, body) = match text.split_once('\n') {
        Some((t, b)) if !t.trim().is_empty() && !b.trim().is_empty() => (t.trim(), b.trim()),
        _ => ("Moli", text),
    };
    let mut body: String = body.chars().take(MAX_BODY).collect();
    if text.chars().count() > MAX_BODY {
        body.push('…');
    }
    Some((title.chars().take(80).collect(), body))
}

/// How long an alert may wait for a phone out of reach: later, opening the
/// app would only be a surprise.
const ALERT_TTL_S: u64 = 120;

/// How long a wake-up call may wait: longer than an alert, it is still
/// useful late, but never by the afternoon.
const WAKE_TTL_S: u64 = 600;
/// A position asked for a wake-up call: past this, it is decided without it.
const LOCATE_TTL_S: u64 = 180;

/// What a push does on the phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A notification.
    Plain,
    /// The app opens by itself.
    Alert,
    /// The message is said aloud until the person stops it.
    Wake,
}

/// What goes to Expo. An alert carries `moli: alert` (the Android app opens
/// itself full screen, modules/moli-alert); an app too old to know it shows
/// a plain notification, and so does an iPhone. The same goes for `wake`.
fn payload(token: &str, title: &str, body: &str, kind: Kind) -> Json {
    let mut payload = json!({
        "to": token,
        "title": title,
        "body": body,
        "sound": "default",
        "priority": "high",
    });
    let special = match kind {
        Kind::Plain => None,
        Kind::Alert => Some(("alert", ALERT_TTL_S)),
        Kind::Wake => Some(("wake", WAKE_TTL_S)),
    };
    if let Some((name, ttl)) = special {
        payload["data"] = json!({ "moli": name });
        payload["ttl"] = json!(ttl);
    }
    payload
}

/// Nothing shown: a phone saying a wake-up call stops.
fn stop_payload(token: &str) -> Json {
    json!({
        "to": token,
        "priority": "high",
        "data": { "moli": "wake_stop" },
        "ttl": WAKE_TTL_S,
    })
}

/// Nothing shown: the app reports where the phone is now (a data message
/// the app wakes up for, even closed). Short-lived: a late answer is worth
/// nothing to the wake-up call that asked.
fn locate_payload(token: &str) -> Json {
    json!({
        "to": token,
        "priority": "high",
        "data": { "moli": "locate" },
        "_contentAvailable": true,
        "ttl": LOCATE_TTL_S,
    })
}

/// Asks this phone where it is.
pub(crate) async fn locate(token: &str) -> Result<(), String> {
    post(&locate_payload(token)).await
}

/// Sends one notification; the error says why it did not leave.
pub(crate) async fn send(token: &str, title: &str, body: &str, kind: Kind) -> Result<(), String> {
    post(&payload(token, title, body, kind)).await
}

/// Stops a wake-up call on this phone.
pub(crate) async fn stop_wake(token: &str) -> Result<(), String> {
    post(&stop_payload(token)).await
}

async fn post(payload: &Json) -> Result<(), String> {
    let request = Request::builder()
        .method(Method::POST)
        .uri(PATH)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .body(Full::new(moli_net::Body::from(payload.to_string())))
        .map_err(|e| e.to_string())?;
    let (status, bytes) =
        moli_net::web(HOST, 443, true, request, Duration::from_secs(15), 64 * 1024)
            .await
            .map_err(|e| {
                moli_i18n::tr!("pilotes.phones.push_injoignable", cause = e.root_cause())
            })?;
    let answer: Json = serde_json::from_slice(&bytes)
        .map_err(|_| moli_i18n::tr!("pilotes.phones.push_illisible", status = status.as_u16()))?;
    // One message: `data` is an object; Expo also answers with an array.
    let ticket = match &answer["data"] {
        Json::Array(list) => list.first().cloned().unwrap_or_default(),
        other => other.clone(),
    };
    if ticket["status"] == "ok" {
        return Ok(());
    }
    let why = ticket["details"]["error"]
        .as_str()
        .or_else(|| ticket["message"].as_str())
        .or_else(|| answer["errors"][0]["message"].as_str());
    if why == Some("DeviceNotRegistered") {
        return Err(moli_i18n::tr!("pilotes.phones.plus_de_notifications"));
    }
    Err(moli_i18n::tr!(
        "pilotes.phones.push_refuse",
        status = status.as_u16(),
        why = why.map_or_else(
            || moli_i18n::tr!("pilotes.phones.sans_explication"),
            str::to_owned
        )
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asking_where_a_phone_is_shows_nothing() {
        let ask = locate_payload("t");
        assert_eq!(ask["data"]["moli"], "locate");
        assert_eq!(ask["priority"], "high");
        assert!(ask.get("title").is_none() && ask.get("body").is_none());
        assert_eq!(ask["ttl"], LOCATE_TTL_S);
    }

    #[test]
    fn a_first_line_is_the_title() {
        assert_eq!(
            message("Porte d'entrée\nElle est ouverte depuis 10 min"),
            Some((
                "Porte d'entrée".into(),
                "Elle est ouverte depuis 10 min".into()
            ))
        );
        assert_eq!(
            message("Juste une ligne"),
            Some(("Moli".into(), "Juste une ligne".into()))
        );
        assert_eq!(message("  "), None);
        let long = "x".repeat(2000);
        assert_eq!(message(&long).unwrap().1.chars().count(), MAX_BODY + 1);
    }

    #[test]
    fn an_alert_says_so_and_does_not_wait_long() {
        let plain = payload("t", "Moli", "Bonjour", Kind::Plain);
        assert!(plain.get("data").is_none() && plain.get("ttl").is_none());
        let alert = payload("t", "ALARME", "Portail", Kind::Alert);
        assert_eq!(alert["data"]["moli"], "alert");
        assert_eq!(alert["ttl"], ALERT_TTL_S);
        assert_eq!(alert["title"], "ALARME");
    }

    #[test]
    fn a_wake_up_call_rings_and_its_end_shows_nothing() {
        let wake = payload("t", "Réveil", "Debout", Kind::Wake);
        assert_eq!(wake["data"]["moli"], "wake");
        // An app that does not know it still shows a notification.
        assert_eq!(
            (&wake["title"], &wake["body"]),
            (&json!("Réveil"), &json!("Debout"))
        );
        let stop = stop_payload("t");
        assert_eq!(stop["data"]["moli"], "wake_stop");
        assert!(stop.get("title").is_none() && stop.get("body").is_none());
    }
}
