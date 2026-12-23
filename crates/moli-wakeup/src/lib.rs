//! The alarm clock, kept by Moli: a dawn on a light, then a radio on a
//! speaker from soft to its level, the phone ringing instead when the
//! speaker stays silent; and only when the person slept at home.
//!
//! The house declares its alarms in `moli.toml` (`[[wakeup]]`); Moli runs
//! them as instance `reveil`, one device per alarm, `reveil:<id>`:
//!
//! - `time` (writable): the music's hour, `HH:MM`. The dawn starts
//!   `dawn_minutes` before.
//! - `on`, `saturday`, `sunday` (writable): it rings on weekdays, and on
//!   the weekend days ticked.
//! - `ringing`: a ring under way; writing `false` stops it (the light
//!   still goes out at its time).
//! - `test` (writable): `true` rings now, in a minute and softer.
//! - `radio` (writable): the radio on demand, until put out here or on the
//!   speaker.
//! - `next`: the next ring (`2026-12-24 07:50`), empty when off.
//! - `last`: what the last ring did: `rang`, `away` (nobody home: nothing),
//!   `stopped`, `phone` (the speaker silent, the phone rang).
//!
//! Whether the person is home, as Home Assistant's alarms read
//! `person.x` in `zone.home`, but asked fresh: three minutes before the
//! dawn the house asks the person's phones where they are (their `locate`
//! point), and waits for the answer (`personnes:<person>/located` newer
//! than the question) until two minutes into the dawn. Then
//! `personnes:<person>/home` decides, else the `presence` points (the
//! house network); nothing known: it rings. Known away: nothing at all.
//!
//! A setting changed less than a minute ago does not ring yet (the person
//! may still be choosing). A restart in the middle of a dawn starts the
//! ring again; a ring already done (`last_ring`, kept by the hub) is not
//! done twice.
//!
//! ```toml
//! [[wakeup]]
//! id = "chambre"
//! name = "Réveil"
//! person = "alex"                       # personnes:alex, and their phones
//! presence = ["presence:alex/home"]     # if the phone says nothing
//! light = "wled:aabbccddeeff"           # brightness, colour, on
//! speaker = "cuisine:192.0.2.40"        # a `cast` speaker: play_url, volume
//! power = "prise-6:aabbccddeeff/prise"  # switched on first (optional)
//! radio = "https://radio.example/stream.aac"
//! time = "07:00"                        # the first setting
//! dawn_minutes = 10
//! light_minutes = 5                     # the light goes out after the music starts
//! volume = 50                           # the radio's level, reached in steps of 5
//! ring_minutes = 60
//! ```

mod plan;
mod ring;

use std::time::Duration;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use moli_core::{Access, Device, DeviceId, Kind, PointId, PointSpec, Semantic, Value};
use moli_runtime::{BoxFuture, CommandRequest, Driver, DriverCtx, Hub};
use serde::Deserialize;
use tokio::sync::watch;

pub use plan::{Settings, parse_time};

pub const INSTANCE: &str = "reveil";
/// The phones are asked this long before the dawn.
const ASK: SignedDuration = SignedDuration::from_mins(3);
/// Their answer is awaited this long into the dawn.
const WAIT: SignedDuration = SignedDuration::from_mins(2);
/// A setting this recent does not ring yet.
const SETTLE: Duration = Duration::from_secs(60);

/// One alarm.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Alarm {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// The household's person it wakes (`personnes:<person>`).
    #[serde(default)]
    pub person: Option<String>,
    /// Points that say whether the person is home, when their phone does
    /// not (the first known one).
    #[serde(default)]
    pub presence: Vec<String>,
    /// A light with `brightness`, `color` and `on` (WLED, Hue…).
    #[serde(default)]
    pub light: Option<String>,
    /// A speaker with `play_url`, `volume`, `media_state`, `media_control`.
    #[serde(default)]
    pub speaker: Option<String>,
    /// A switch turned on before (the speaker's plug).
    #[serde(default)]
    pub power: Option<String>,
    /// What the speaker plays.
    #[serde(default)]
    pub radio: Option<String>,
    #[serde(default = "default_time")]
    pub time: String,
    #[serde(default = "default_dawn")]
    pub dawn_minutes: u16,
    #[serde(default = "default_light")]
    pub light_minutes: u16,
    #[serde(default = "default_volume")]
    pub volume: u8,
    #[serde(default = "default_ring")]
    pub ring_minutes: u16,
}

fn default_time() -> String {
    "07:00".into()
}
fn default_dawn() -> u16 {
    10
}
fn default_light() -> u16 {
    5
}
fn default_volume() -> u8 {
    50
}
fn default_ring() -> u16 {
    60
}

/// The alarms as written: ids, times, levels, points.
///
/// # Errors
/// What is wrong, for the person who wrote it.
pub fn check(alarms: &[Alarm]) -> anyhow::Result<()> {
    let mut seen = std::collections::HashSet::new();
    for a in alarms {
        let ok_id = !a.id.is_empty()
            && a.id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        anyhow::ensure!(ok_id, "{:?}: an id of a-z, 0-9, _ and -", a.id);
        anyhow::ensure!(seen.insert(&a.id), "{:?} twice", a.id);
        anyhow::ensure!(
            parse_time(&a.time).is_some(),
            "{:?}: time {:?} is not HH:MM",
            a.id,
            a.time
        );
        anyhow::ensure!(
            (1..=60).contains(&a.dawn_minutes),
            "{:?}: dawn_minutes 1 to 60",
            a.id
        );
        anyhow::ensure!(a.light_minutes <= 120, "{:?}: light_minutes 0 to 120", a.id);
        anyhow::ensure!((5..=100).contains(&a.volume), "{:?}: volume 5 to 100", a.id);
        anyhow::ensure!(
            (1..=240).contains(&a.ring_minutes),
            "{:?}: ring_minutes 1 to 240",
            a.id
        );
        for p in a.presence.iter().chain(&a.power) {
            anyhow::ensure!(
                p.contains(':') && p.contains('/'),
                "{:?}: {p:?} is not a point",
                a.id
            );
        }
        for d in a.light.iter().chain(&a.speaker) {
            anyhow::ensure!(
                d.contains(':') && !d.contains('/'),
                "{:?}: {d:?} is not a device",
                a.id
            );
        }
        if let Some(r) = &a.radio {
            anyhow::ensure!(
                r.starts_with("http://") || r.starts_with("https://"),
                "{:?}: radio is an http(s) address",
                a.id
            );
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct Wakeup {
    hub: Hub,
    alarms: Vec<Alarm>,
    tz: TimeZone,
}

impl Wakeup {
    #[must_use]
    pub fn new(hub: Hub, alarms: Vec<Alarm>, tz: TimeZone) -> Self {
        Self { hub, alarms, tz }
    }
}

impl Driver for Wakeup {
    fn kind(&self) -> &'static str {
        "wakeup"
    }

    fn run<'a>(&'a self, ctx: &'a mut DriverCtx) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(run(self, ctx))
    }
}

/// A task that stops when told.
struct Task {
    stop: watch::Sender<bool>,
    handle: tokio::task::JoinHandle<()>,
}

impl Task {
    fn spawn(f: impl FnOnce(watch::Receiver<bool>) -> tokio::task::JoinHandle<()>) -> Self {
        let (stop, rx) = watch::channel(false);
        Self {
            stop,
            handle: f(rx),
        }
    }
}

/// An alarm as it runs.
struct Run {
    id: DeviceId,
    settings: Settings,
    changed: tokio::time::Instant,
    /// The ring asked about, and when (ms).
    asked: Option<(String, u64)>,
    /// The last ring dealt with.
    done: Option<String>,
    ring: Option<Task>,
    radio: Option<Task>,
    next: Option<String>,
}

fn spec(key: &str, label: &str, kind: Kind, write: bool) -> PointSpec {
    PointSpec {
        key: key.into(),
        label: label.into(),
        kind,
        access: Access { read: true, write },
        unit: None,
        semantic: Semantic::Other,
    }
}

fn device(ctx: &DriverCtx, alarm: &Alarm, id: &DeviceId) -> Device {
    let tr = |k: &str| moli_i18n::tr!(k);
    let mut test = spec("test", &tr("pilotes.reveil.essai"), Kind::Binary, true);
    test.access.read = false;
    Device {
        id: id.clone(),
        instance: ctx.instance().clone(),
        native_name: alarm
            .name
            .clone()
            .unwrap_or_else(|| tr("pilotes.reveil.titre"))
            .into(),
        manufacturer: None,
        model: None,
        description: None,
        native_room: None,
        members: Vec::new(),
        points: vec![
            spec("time", &tr("pilotes.reveil.heure"), Kind::Text, true),
            spec("on", &tr("pilotes.reveil.actif"), Kind::Binary, true),
            spec("saturday", &tr("pilotes.reveil.samedi"), Kind::Binary, true),
            spec("sunday", &tr("pilotes.reveil.dimanche"), Kind::Binary, true),
            spec("ringing", &tr("pilotes.reveil.sonne"), Kind::Binary, true),
            test,
            spec("radio", &tr("pilotes.reveil.radio"), Kind::Binary, true),
            spec("next", &tr("pilotes.reveil.prochain"), Kind::Text, false),
            spec(
                "last",
                &tr("pilotes.reveil.dernier"),
                Kind::Enum {
                    values: ["rang", "away", "stopped", "phone"]
                        .iter()
                        .map(|v| (*v).into())
                        .collect(),
                },
                false,
            ),
            spec(
                "last_ring",
                &tr("pilotes.reveil.dernier_quand"),
                Kind::Text,
                false,
            ),
        ],
    }
}

fn restore(ctx: &DriverCtx, alarm: &Alarm, id: &DeviceId) -> Run {
    let flag = |k: &str, d: bool| match ctx.current(id, k) {
        Some(Value::Bool(b)) => b,
        _ => d,
    };
    let time = match ctx.current(id, "time") {
        Some(Value::Text(t)) => parse_time(&t),
        _ => None,
    }
    .or_else(|| parse_time(&alarm.time))
    .unwrap_or((7, 0));
    let done = match ctx.current(id, "last_ring") {
        Some(Value::Text(t)) if !t.is_empty() => Some(t.to_string()),
        _ => None,
    };
    let settings = Settings {
        time,
        on: flag("on", false),
        saturday: flag("saturday", false),
        sunday: flag("sunday", false),
    };
    Run {
        id: id.clone(),
        settings,
        changed: tokio::time::Instant::now(),
        asked: None,
        done,
        ring: None,
        radio: None,
        next: None,
    }
}

fn show(ctx: &DriverCtx, run: &Run) {
    let s = &run.settings;
    ctx.set_state(&run.id, "time", Value::Text(plan::show_time(s.time).into()));
    ctx.set_state(&run.id, "on", Value::Bool(s.on));
    ctx.set_state(&run.id, "saturday", Value::Bool(s.saturday));
    ctx.set_state(&run.id, "sunday", Value::Bool(s.sunday));
}

async fn run(this: &Wakeup, ctx: &mut DriverCtx) -> anyhow::Result<()> {
    let mut runs: Vec<Run> = Vec::new();
    for alarm in &this.alarms {
        let id = ctx.device_id(&alarm.id);
        ctx.upsert_device(device(ctx, alarm, &id));
        let run = restore(ctx, alarm, &id);
        show(ctx, &run);
        ctx.set_state(&id, "ringing", Value::Bool(false));
        ctx.set_state(&id, "radio", Value::Bool(false));
        runs.push(run);
    }
    ctx.ready();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            command = ctx.next_command() => {
                let Some(command) = command else { break };
                let Some(i) = runs.iter().position(|r| r.id == command.device.id) else {
                    command.reply(Err(moli_i18n::tr!("pilotes.reveil.inconnu")));
                    continue;
                };
                let result = order(this, ctx, &this.alarms[i], &mut runs[i], &command);
                command.reply(result);
            }
            _ = tick.tick() => {
                for (alarm, run) in this.alarms.iter().zip(runs.iter_mut()) {
                    step(this, ctx, alarm, run);
                }
            }
        }
    }
    for run in &runs {
        for t in run.ring.iter().chain(&run.radio) {
            let _ = t.stop.send(true);
        }
    }
    Ok(())
}

fn order(
    this: &Wakeup,
    ctx: &DriverCtx,
    alarm: &Alarm,
    run: &mut Run,
    command: &CommandRequest,
) -> Result<(), String> {
    let bad = || moli_i18n::tr!("pilotes.reveil.valeur_invalide", point = &*command.key);
    let flag = match command.value {
        Value::Bool(b) => Some(b),
        _ => None,
    };
    match (&*command.key, &command.value) {
        ("time", Value::Text(t)) => run.settings.time = parse_time(t).ok_or_else(bad)?,
        ("on", _) => run.settings.on = flag.ok_or_else(bad)?,
        ("saturday", _) => run.settings.saturday = flag.ok_or_else(bad)?,
        ("sunday", _) => run.settings.sunday = flag.ok_or_else(bad)?,
        ("ringing", Value::Bool(false)) => {
            if let Some(t) = run.ring.take() {
                let _ = t.stop.send(true);
                ctx.set_state(&run.id, "last", Value::Text("stopped".into()));
                tracing::info!(alarm = %alarm.id, "wakeup: stopped");
            }
            ctx.set_state(&run.id, "ringing", Value::Bool(false));
            return Ok(());
        }
        ("ringing", _) => return Err(moli_i18n::tr!("pilotes.reveil.sonne_seul")),
        ("test", Value::Bool(true)) => {
            if run.ring.is_none() {
                stop_radio(ctx, run);
                start_ring(this, ctx, alarm, run, true, Timestamp::now());
            }
            return Ok(());
        }
        ("test", Value::Bool(false)) => return Ok(()),
        ("radio", Value::Bool(on)) => {
            if *on && run.radio.is_none() && run.ring.is_none() {
                if alarm.speaker.is_none() || alarm.radio.is_none() {
                    return Err(moli_i18n::tr!("pilotes.reveil.pas_de_radio"));
                }
                let (hub, gear) = (this.hub.clone(), gear(this, alarm));
                run.radio = Some(Task::spawn(|stop| {
                    tokio::spawn(ring::radio(hub, gear, 25, stop))
                }));
                ctx.set_state(&run.id, "radio", Value::Bool(true));
            } else if !*on {
                stop_radio(ctx, run);
            }
            return Ok(());
        }
        _ => return Err(bad()),
    }
    run.changed = tokio::time::Instant::now();
    show(ctx, run);
    Ok(())
}

fn stop_radio(ctx: &DriverCtx, run: &mut Run) {
    if let Some(t) = run.radio.take() {
        let _ = t.stop.send(true);
    }
    ctx.set_state(&run.id, "radio", Value::Bool(false));
}

/// The person's phones: the devices whose `person` is theirs.
fn phones(hub: &Hub, person: &str, key: &str) -> Vec<String> {
    let mut out: Vec<String> = hub
        .snapshot()
        .devices
        .into_iter()
        .filter(|d| d.device.points.iter().any(|p| &*p.key == key))
        .filter(|d| {
            d.state
                .get("person")
                .is_some_and(|s| s.value == Value::Text(person.into()))
        })
        .map(|d| format!("{}/{key}", d.device.id))
        .collect();
    out.sort();
    out
}

fn gear(this: &Wakeup, alarm: &Alarm) -> ring::Gear {
    ring::Gear {
        light: alarm.light.clone(),
        speaker: alarm.speaker.clone(),
        power: alarm.power.clone(),
        radio: alarm.radio.clone(),
        phones: alarm
            .person
            .as_deref()
            .map(|p| phones(&this.hub, p, "wake"))
            .unwrap_or_default(),
        actor: moli_i18n::tr!(
            "pilotes.reveil.auteur",
            nom = alarm.name.as_deref().unwrap_or(&alarm.id)
        ),
    }
}

fn start_ring(
    this: &Wakeup,
    ctx: &DriverCtx,
    alarm: &Alarm,
    run: &mut Run,
    test: bool,
    music: Timestamp,
) {
    let mins = |m: u16| SignedDuration::from_mins(i64::from(m));
    let t = if test {
        let now = Timestamp::now();
        ring::Timing {
            dawn: now,
            music: now + SignedDuration::from_secs(20),
            light_off: now + SignedDuration::from_secs(50),
            end: now + SignedDuration::from_secs(80),
            step: Duration::from_secs(1),
            ramp: Duration::from_secs(5),
            start_volume: 5,
            max_volume: alarm.volume.min(20),
            wait_play: Duration::from_secs(30),
            fallback_for: Duration::from_secs(20),
            test,
        }
    } else {
        ring::Timing {
            dawn: music - mins(alarm.dawn_minutes),
            music,
            light_off: music + mins(alarm.light_minutes),
            end: music + mins(alarm.ring_minutes),
            step: Duration::from_secs(6),
            ramp: Duration::from_secs(15),
            start_volume: 5,
            max_volume: alarm.volume,
            wait_play: Duration::from_secs(120),
            fallback_for: Duration::from_secs(15 * 60),
            test,
        }
    };
    let (hub, gear) = (this.hub.clone(), gear(this, alarm));
    run.ring = Some(Task::spawn(|stop| {
        tokio::spawn(ring::ring(hub, gear, t, stop))
    }));
    ctx.set_state(&run.id, "ringing", Value::Bool(true));
    tracing::info!(alarm = %alarm.id, test, "wakeup: ringing");
}

fn now_ms() -> u64 {
    u64::try_from(Timestamp::now().as_millisecond()).unwrap_or(0)
}

/// A point's value as a yes or no.
fn yes(hub: &Hub, point: &str) -> Option<bool> {
    match hub.current_state(&PointId::from(point))?.value {
        Value::Bool(b) => Some(b),
        _ => None,
    }
}

fn step(this: &Wakeup, ctx: &DriverCtx, alarm: &Alarm, run: &mut Run) {
    if run.ring.as_ref().is_some_and(|t| t.handle.is_finished()) {
        run.ring = None;
        ctx.set_state(&run.id, "ringing", Value::Bool(false));
    }
    if run.radio.as_ref().is_some_and(|t| t.handle.is_finished()) {
        run.radio = None;
        ctx.set_state(&run.id, "radio", Value::Bool(false));
    }
    let lead = SignedDuration::from_mins(i64::from(alarm.dawn_minutes));
    let now = Timestamp::now();
    let next = plan::next_ring(&run.settings, now, &this.tz, SignedDuration::from_mins(2));
    let shown = next
        .as_ref()
        .map(|z| z.strftime("%Y-%m-%d %H:%M").to_string());
    if shown != run.next {
        ctx.set_state(
            &run.id,
            "next",
            Value::Text(shown.clone().unwrap_or_default().into()),
        );
        run.next = shown;
    }
    let Some(at) = next else { return };
    if run.ring.is_some() || run.changed.elapsed() < SETTLE {
        return;
    }
    let key = at.strftime("%Y-%m-%dT%H:%M").to_string();
    let music = at.timestamp();
    let dawn = music - lead;
    if run.done.as_ref() == Some(&key) || now < dawn - ASK {
        return;
    }
    let person = alarm.person.as_deref();
    if run.asked.as_ref().is_none_or(|(k, _)| *k != key) {
        run.asked = Some((key.clone(), now_ms()));
        let asked = person
            .map(|p| phones(&this.hub, p, "locate"))
            .unwrap_or_default();
        tracing::info!(alarm = %alarm.id, phones = asked.len(), "wakeup: where is the person?");
        let (hub, actor) = (this.hub.clone(), gear(this, alarm).actor);
        tokio::spawn(async move {
            for p in asked {
                let _ = hub
                    .command(
                        &PointId::from(p.as_str()),
                        Value::Bool(true),
                        moli_core::Origin::System,
                        Some(actor.clone()),
                    )
                    .await;
            }
        });
    }
    if now < dawn {
        return;
    }
    let asked_at = run.asked.as_ref().map_or(0, |(_, t)| *t);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let fresh = person
        .and_then(|p| {
            this.hub
                .current_state(&PointId::from(format!("personnes:{p}/located").as_str()))
        })
        .and_then(|s| s.value.as_f64())
        .is_some_and(|v| v as u64 >= asked_at);
    if !fresh && now < dawn + WAIT {
        return;
    }
    run.done = Some(key.clone());
    ctx.set_state(&run.id, "last_ring", Value::Text(key.into()));
    let home = person.and_then(|p| yes(&this.hub, &format!("personnes:{p}/home")));
    let fallback = alarm.presence.iter().find_map(|p| yes(&this.hub, p));
    tracing::info!(alarm = %alarm.id, fresh, ?home, ?fallback, "wakeup: decided");
    if !plan::rings(home, fallback) {
        ctx.set_state(&run.id, "last", Value::Text("away".into()));
        return;
    }
    if music + SignedDuration::from_mins(2) < now {
        return;
    }
    stop_radio(ctx, run);
    ctx.set_state(&run.id, "last", Value::Text("rang".into()));
    start_ring(this, ctx, alarm, run, false, music);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alarm(toml_text: &str) -> anyhow::Result<Alarm> {
        Ok(toml::from_str(toml_text)?)
    }

    #[test]
    fn an_alarm_is_checked_as_written() {
        let a = alarm(
            r#"id = "chambre"
person = "alex"
light = "wled:aa"
speaker = "cuisine:192.0.2.40"
power = "prise:aa/on"
radio = "https://radio.example/s.aac""#,
        )
        .unwrap();
        assert_eq!(
            (a.dawn_minutes, a.light_minutes, a.volume, a.ring_minutes),
            (10, 5, 50, 60)
        );
        assert!(check(std::slice::from_ref(&a)).is_ok());
        assert!(check(&[a.clone(), a.clone()]).is_err(), "twice");
        for wrong in [
            r#"id = "Chambre""#,
            r#"id = "c"
time = "7:00""#,
            r#"id = "c"
volume = 120"#,
            r#"id = "c"
light = "wled:aa/on""#,
            r#"id = "c"
power = "prise""#,
            r#"id = "c"
radio = "file:///x""#,
        ] {
            assert!(check(&[alarm(wrong).unwrap()]).is_err(), "{wrong}");
        }
        assert!(alarm("id = \"c\"\ncolour = 1").is_err(), "unknown field");
    }
}
