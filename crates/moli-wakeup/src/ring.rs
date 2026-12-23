//! What a ring does to the house: the light's dawn, the radio from soft to
//! its level, the phone when the speaker stays silent; and the radio on
//! demand. Each order goes through the hub, as the house's own
//! (`Origin::System`, the alarm named as its author).

use std::time::Duration;

use jiff::Timestamp;
use moli_core::{Origin, PointId, Value};
use moli_runtime::Hub;
use tokio::sync::watch;

use crate::plan;

/// The devices an alarm uses.
#[derive(Clone, Debug)]
pub(crate) struct Gear {
    pub light: Option<String>,
    pub speaker: Option<String>,
    pub power: Option<String>,
    pub radio: Option<String>,
    /// The person's phones' `wake` points.
    pub phones: Vec<String>,
    pub actor: String,
}

/// When things happen in one ring.
#[derive(Clone, Debug)]
pub(crate) struct Timing {
    pub dawn: Timestamp,
    pub music: Timestamp,
    pub light_off: Timestamp,
    pub end: Timestamp,
    /// Between two steps of the dawn.
    pub step: Duration,
    /// Between two steps of the volume.
    pub ramp: Duration,
    pub start_volume: u8,
    pub max_volume: u8,
    /// How long the radio may take to play.
    pub wait_play: Duration,
    /// How long the phone goes on without being stopped.
    pub fallback_for: Duration,
    /// A test: the phone stops by itself.
    pub test: bool,
}

/// The text the phone says, and shows, when the speaker stays silent.
fn fallback_text() -> String {
    format!(
        "{}\n{}",
        moli_i18n::tr!("pilotes.reveil.titre"),
        moli_i18n::tr!("pilotes.reveil.secours")
    )
}

async fn order(hub: &Hub, actor: &str, point: &str, value: Value) -> bool {
    match hub
        .command(
            &PointId::from(point),
            value,
            Origin::System,
            Some(actor.to_owned()),
        )
        .await
    {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(point, error = %e, "wakeup: order failed");
            false
        }
    }
}

fn text(hub: &Hub, point: &str) -> Option<String> {
    match hub.current_state(&PointId::from(point))?.value {
        Value::Text(t) => Some(t.to_string()),
        _ => None,
    }
}

/// Waits `d`, or less if stopped: whether it was.
async fn pause(d: Duration, stop: &mut watch::Receiver<bool>) -> bool {
    if *stop.borrow() {
        return true;
    }
    let _ = tokio::time::timeout(d, stop.wait_for(|s| *s)).await;
    *stop.borrow()
}

fn until(t: Timestamp) -> Duration {
    t.duration_since(Timestamp::now())
        .try_into()
        .unwrap_or(Duration::ZERO)
}

/// One ring, until its end or a stop.
pub(crate) async fn ring(hub: Hub, gear: Gear, t: Timing, mut stop: watch::Receiver<bool>) {
    if let Some(p) = &gear.power {
        order(&hub, &gear.actor, p, Value::Bool(true)).await;
    }
    if let Some(light) = gear.light.clone() {
        tokio::spawn(dawn(
            hub.clone(),
            gear.actor.clone(),
            light,
            t.clone(),
            stop.clone(),
        ));
    }
    if pause(until(t.music), &mut stop).await {
        return;
    }
    let played = match (&gear.speaker, &gear.radio) {
        (Some(speaker), Some(radio)) => music(&hub, &gear, speaker, radio, &t, &mut stop).await,
        _ => false,
    };
    if !played && !*stop.borrow() {
        fallback(&hub, &gear, &t, &mut stop).await;
    }
}

/// The dawn, then the light off at its time, stopped or not.
async fn dawn(hub: Hub, actor: String, light: String, t: Timing, mut stop: watch::Receiver<bool>) {
    let total = t.music.duration_since(t.dawn).as_secs_f64().max(1.0);
    let mut told = false;
    loop {
        if *stop.borrow() {
            break;
        }
        let x = Timestamp::now().duration_since(t.dawn).as_secs_f64() / total;
        let (brightness, color) = plan::dawn(x);
        let ok = order(
            &hub,
            &actor,
            &format!("{light}/color"),
            Value::Text(color.into()),
        )
        .await
            && order(
                &hub,
                &actor,
                &format!("{light}/brightness"),
                Value::Int(brightness.into()),
            )
            .await;
        if !ok && !told {
            told = true;
            tracing::warn!(light, "wakeup: the light does not answer");
        }
        if x >= 1.0 || pause(t.step, &mut stop).await {
            break;
        }
    }
    tokio::time::sleep(until(t.light_off)).await;
    for _ in 0..5 {
        if order(&hub, &actor, &format!("{light}/on"), Value::Bool(false)).await {
            return;
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

/// Starts `url` on `speaker` at `volume` and waits for it to play (up to
/// `wait`): whether it does. Stopped meanwhile: put out, and `true`.
async fn start(
    hub: &Hub,
    actor: &str,
    speaker: &str,
    url: &str,
    volume: u8,
    wait: Duration,
    stop: &mut watch::Receiver<bool>,
) -> bool {
    order(
        hub,
        actor,
        &format!("{speaker}/volume"),
        Value::Int(volume.into()),
    )
    .await;
    if !order(
        hub,
        actor,
        &format!("{speaker}/play_url"),
        Value::Text(url.into()),
    )
    .await
    {
        return false;
    }
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if text(hub, &format!("{speaker}/media_state")).as_deref() == Some("playing") {
            return true;
        }
        if tokio::time::Instant::now() > deadline {
            tracing::warn!(speaker, "wakeup: the radio did not start");
            off(hub, actor, speaker).await;
            return false;
        }
        if pause(Duration::from_secs(1), stop).await {
            off(hub, actor, speaker).await;
            return true;
        }
    }
}

async fn off(hub: &Hub, actor: &str, speaker: &str) {
    order(
        hub,
        actor,
        &format!("{speaker}/media_control"),
        Value::Text("off".into()),
    )
    .await;
}

/// The radio, from soft to its level, until the end or a stop: whether it
/// played.
async fn music(
    hub: &Hub,
    gear: &Gear,
    speaker: &str,
    radio: &str,
    t: &Timing,
    stop: &mut watch::Receiver<bool>,
) -> bool {
    let actor = &gear.actor;
    if !start(
        hub,
        actor,
        speaker,
        radio,
        t.start_volume,
        t.wait_play,
        stop,
    )
    .await
    {
        return false;
    }
    if *stop.borrow() {
        return true;
    }
    let mut volume = t.start_volume;
    while volume < t.max_volume {
        if pause(t.ramp, stop).await {
            break;
        }
        volume = (volume + 5).min(t.max_volume);
        order(
            hub,
            actor,
            &format!("{speaker}/volume"),
            Value::Int(volume.into()),
        )
        .await;
    }
    pause(until(t.end), stop).await;
    off(hub, actor, speaker).await;
    true
}

/// The phone rings instead, until stopped (or for a while).
async fn fallback(hub: &Hub, gear: &Gear, t: &Timing, stop: &mut watch::Receiver<bool>) {
    tracing::info!("wakeup: the speaker is silent, the phone wakes");
    let mut sent = false;
    for p in &gear.phones {
        sent |= order(hub, &gear.actor, p, Value::Text(fallback_text().into())).await;
    }
    if !sent {
        tracing::warn!("wakeup: no phone to wake");
        return;
    }
    if pause(t.fallback_for, stop).await || t.test {
        for p in &gear.phones {
            order(hub, &gear.actor, p, Value::Text("".into())).await;
        }
    }
}

/// The radio on demand, until stopped here or elsewhere (by voice, from
/// a phone).
pub(crate) async fn radio(hub: Hub, gear: Gear, volume: u8, mut stop: watch::Receiver<bool>) {
    let (Some(speaker), Some(url)) = (&gear.speaker, &gear.radio) else {
        return;
    };
    if let Some(p) = &gear.power {
        order(&hub, &gear.actor, p, Value::Bool(true)).await;
    }
    if !start(
        &hub,
        &gear.actor,
        speaker,
        url,
        volume,
        Duration::from_secs(60),
        &mut stop,
    )
    .await
        || *stop.borrow()
    {
        return;
    }
    // Three silent readings in a row: a title that changes is not a stop.
    let mut quiet = 0;
    while quiet < 3 {
        if pause(Duration::from_secs(2), &mut stop).await {
            off(&hub, &gear.actor, speaker).await;
            return;
        }
        let state = text(&hub, &format!("{speaker}/media_state"));
        quiet = if matches!(state.as_deref(), Some("playing" | "buffering")) {
            0
        } else {
            quiet + 1
        };
    }
}
