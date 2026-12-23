//! The speaker as a media player, as Home Assistant's `cast` one: what it
//! plays (app, state, title, artist, picture), its volume and mute, play /
//! pause / stop / off, and an address to play (a radio, a file).
//!
//! Each order opens its own connection, carries itself out, and says what
//! the speaker shows: what plays goes on once the connection is dropped.
//! The status is asked again every turn of the driver.

use std::time::Duration;

use moli_core::{Access, Kind, PointSpec, Semantic, Unit, Value};
use moli_net::cast::{Order, Status};

/// How long an order may take (a radio to start: its app, then the stream).
pub(crate) const LIMIT: Duration = Duration::from_secs(25);
/// The longest address taken.
const MAX_URL: usize = 2_000;

fn spec(key: &str, label: &str, kind: Kind, read: bool, write: bool) -> PointSpec {
    PointSpec {
        key: key.into(),
        label: label.into(),
        kind,
        access: Access { read, write },
        unit: None,
        semantic: Semantic::Other,
    }
}

fn enumeration(values: &[&str]) -> Kind {
    Kind::Enum {
        values: values.iter().map(|v| (*v).into()).collect(),
    }
}

pub(crate) fn points() -> Vec<PointSpec> {
    let tr = |k: &str| moli_i18n::tr!(k);
    vec![
        spec(
            "media_app",
            &tr("pilotes.cast.appli"),
            Kind::Text,
            true,
            false,
        ),
        spec(
            "media_state",
            &tr("pilotes.cast.lecture"),
            enumeration(&["playing", "paused", "buffering", "idle"]),
            true,
            false,
        ),
        spec(
            "media_title",
            &tr("pilotes.cast.titre"),
            Kind::Text,
            true,
            false,
        ),
        spec(
            "media_subtitle",
            &tr("pilotes.cast.artiste"),
            Kind::Text,
            true,
            false,
        ),
        spec(
            "media_image",
            &tr("pilotes.cast.image"),
            Kind::Text,
            true,
            false,
        ),
        PointSpec {
            unit: Some(Unit::Percent),
            ..spec(
                "volume",
                &tr("pilotes.cast.volume"),
                Kind::Numeric {
                    min: Some(0.0),
                    max: Some(100.0),
                    step: Some(1.0),
                },
                true,
                true,
            )
        },
        spec("muted", &tr("pilotes.cast.muet"), Kind::Binary, true, true),
        spec(
            "media_control",
            &tr("pilotes.cast.lecture_commande"),
            enumeration(&["play", "pause", "stop", "off"]),
            false,
            true,
        ),
        spec(
            "play_url",
            &tr("pilotes.cast.jouer"),
            Kind::Text,
            false,
            true,
        ),
    ]
}

/// The order a command asks; `None`: not a player's point. An error: the
/// value does not fit.
pub(crate) fn order(key: &str, value: &Value) -> Option<Result<Order, String>> {
    let bad = || moli_i18n::tr!("pilotes.cast.valeur_invalide", point = key);
    Some(match (key, value) {
        ("volume", v) => v
            .as_f64()
            .filter(|v| (0.0..=100.0).contains(v))
            .map(|v| Order::Volume(v / 100.0))
            .ok_or_else(bad),
        ("muted", Value::Bool(on)) => Ok(Order::Mute(*on)),
        ("media_control", Value::Text(t)) => match &**t {
            "play" => Ok(Order::Play),
            "pause" => Ok(Order::Pause),
            "stop" => Ok(Order::Stop),
            "off" => Ok(Order::Off),
            _ => Err(bad()),
        },
        ("play_url", Value::Text(t)) => load(t).ok_or_else(bad),
        ("muted" | "media_control" | "play_url", _) => Err(bad()),
        _ => return None,
    })
}

/// An address to play: `https://…`, or `{"url": …, "title": …, "type": …}`
/// (Home Assistant's `media_content_id` and `media_content_type`).
fn load(text: &str) -> Option<Order> {
    let (url, title, kind) = if text.trim_start().starts_with('{') {
        let j: serde_json::Value = serde_json::from_str(text).ok()?;
        (
            j["url"].as_str()?.to_owned(),
            j["title"].as_str().map(str::to_owned),
            j["type"].as_str().map(str::to_owned),
        )
    } else {
        (text.trim().to_owned(), None, None)
    };
    let web = url.starts_with("http://") || url.starts_with("https://");
    if !web || url.len() > MAX_URL || url.chars().any(char::is_whitespace) {
        return None;
    }
    let (guessed, live) = moli_net::cast::media_type(&url);
    Some(Order::Load {
        content_type: kind.unwrap_or_else(|| guessed.to_owned()),
        url,
        title,
        live,
    })
}

/// What the speaker shows, on its points.
pub(crate) fn show(ctx: &moli_runtime::DriverCtx, id: &moli_core::DeviceId, s: &Status) {
    let text = |v: &Option<String>| v.as_deref().map_or(Value::Null, |t| Value::Text(t.into()));
    ctx.set_state(id, "media_app", text(&s.app));
    ctx.set_state(id, "media_state", text(&s.state));
    ctx.set_state(id, "media_title", text(&s.title));
    ctx.set_state(id, "media_subtitle", text(&s.subtitle));
    ctx.set_state(id, "media_image", text(&s.image));
    if let Some(v) = s.volume {
        ctx.set_state(id, "volume", Value::Float((v * 100.0).round()));
    }
    if let Some(m) = s.muted {
        ctx.set_state(id, "muted", Value::Bool(m));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_read_like_home_assistant_s_services() {
        let o = |k: &str, v: Value| order(k, &v);
        assert_eq!(
            o("volume", Value::Float(30.0)),
            Some(Ok(Order::Volume(0.3)))
        );
        assert!(matches!(o("volume", Value::Float(130.0)), Some(Err(_))));
        assert_eq!(o("muted", Value::Bool(true)), Some(Ok(Order::Mute(true))));
        assert_eq!(
            o("media_control", Value::Text("off".into())),
            Some(Ok(Order::Off))
        );
        assert!(matches!(
            o("media_control", Value::Text("next".into())),
            Some(Err(_))
        ));
        assert_eq!(
            o("announce_volume", Value::Float(3.0)),
            None,
            "not the player's"
        );
        assert_eq!(
            o(
                "play_url",
                Value::Text("https://r.example/qmusic.aac".into())
            ),
            Some(Ok(Order::Load {
                url: "https://r.example/qmusic.aac".into(),
                content_type: "audio/aac".into(),
                title: None,
                live: true
            }))
        );
        assert_eq!(
            o(
                "play_url",
                Value::Text(
                    r#"{"url": "https://r.example/x", "title": "Qmusic", "type": "audio/aac"}"#
                        .into()
                )
            ),
            Some(Ok(Order::Load {
                url: "https://r.example/x".into(),
                content_type: "audio/aac".into(),
                title: Some("Qmusic".into()),
                live: true
            }))
        );
        for wrong in ["file:///etc/passwd", "radio", "https://a b"] {
            assert!(
                matches!(o("play_url", Value::Text(wrong.into())), Some(Err(_))),
                "{wrong}"
            );
        }
    }
}
