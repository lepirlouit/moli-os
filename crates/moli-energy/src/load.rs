//! Driven loads: a water heater (or any load that stores energy) switched by
//! a relay, run on the panels' surplus and topped up in off-peak hours.
//!
//! Deterministic (never a model in the loop): every [`TICK`] the controller
//! reads the grid's signed power, the relay and the tariff period, and
//! decides. Each load is a device `charges:<id>` with a `mode` the family
//! chooses (auto, off-peak, on, off) and what Moli is doing and why. Orders
//! go through the hub as `system` (guard and journal), like a light fixture.
//!
//! In `auto`:
//! - the relay closes when the home has sent at least the load's power to
//!   the grid for [`SUSTAINED`], and opens when it has bought more than a
//!   quarter of it for as long (never sooner than `min_on` / `min_off`);
//! - a cycle runs from the end of one off-peak stretch to the end of the
//!   next: when it is off-peak and the load ran less than `daily_minutes` in
//!   the cycle, it runs (hot water every morning, sun or not);
//! - without a grid reading (the clamp offline), it falls back to off-peak.
//!
//! A load that takes a current (an electric car: `[energy.load.current]`) is
//! not switched whole but followed ampere by ampere, like a solar router: the
//! current goes down as soon as the home buys more than a margin, up when it
//! sends out, a few amperes a step; it starts on a lasting surplus, stops at
//! zero, and runs at its maximum in off-peak top-ups. An order the car took
//! is not sent again and again (each costs a paid request to a car's cloud).

use std::sync::Arc;
use std::time::Duration;

use jiff::tz::TimeZone;
use moli_core::{
    Access, Device, DeviceId, InstanceId, Kind, Origin, PointId, PointSpec, Semantic, Unit, Value,
    now_ms,
};
use moli_runtime::{BoxFuture, Driver, DriverCtx, Hub};
use serde::Deserialize;

use crate::config::period_key;

/// The instance (and the devices' prefix: `charges:<id>`).
pub const INSTANCE: &str = "charges";
const TICK: Duration = Duration::from_secs(15);
/// How long a surplus (or a purchase) must last before the relay moves.
const SUSTAINED_MS: u64 = 3 * 60_000;
const MINUTE_MS: u64 = 60_000;
/// The same current is not ordered again within this (a car slow to report).
const REPEAT_MS: u64 = 5 * 60_000;
/// A start is not ordered again within this, doubled each time it did not
/// make the load draw (a full car answers « complete » and goes to sleep:
/// each start would wake it up).
const RESTART_MS: u64 = 15 * 60_000;
/// After a failed order (a sleeping car woken up), no order for this long,
/// doubled at each failure in a row.
const QUIET_MS: u64 = 2 * 60_000;
/// The longest of these waits.
const BACKOFF_MAX_MS: u64 = 4 * 3_600_000;
/// A stop is not ordered again within this: the car's own word, read soon
/// after, says whether it took it.
const RESTOP_MS: u64 = 60_000;
/// The phones hear of a charge Moli had to cut at most once in this.
const ALERT_MS: u64 = 3_600_000;

/// `base`, doubled `times` times, at most [`BACKOFF_MAX_MS`].
fn backoff(base: u64, times: u32) -> u64 {
    base.saturating_mul(1 << times.min(10)).min(BACKOFF_MAX_MS)
}

pub const MODES: [&str; 4] = ["auto", "heures_creuses", "marche", "arret"];

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoadConfig {
    /// Device id (`charges:<id>`): never rename it.
    pub id: String,
    pub name: String,
    /// The relay's on/off point (`relais:…_switch_0/on`).
    pub switch: String,
    /// The main feed's signed power (W): positive when the home buys,
    /// negative when it sends out (a Shelly Pro 3EM's `power`). With
    /// `grid_export`, what the home buys alone (a P1 meter's import).
    pub grid: String,
    /// What the home sends out (W, positive), when the meter says it apart
    /// (a P1 meter's export): the grid's power is then `grid - grid_export`.
    #[serde(default)]
    pub grid_export: Option<String>,
    /// What the load draws when it heats (W).
    pub power_w: f64,
    /// Off-peak stretches, local time (`"22:00-06:00"`). Without them, the
    /// tariff's period point says it (a period named « HC… »).
    #[serde(default)]
    pub offpeak: Vec<String>,
    /// Run at least this long per cycle; topped up in off-peak hours.
    #[serde(default)]
    pub daily_minutes: u32,
    #[serde(default = "default_min")]
    pub min_on_minutes: u32,
    #[serde(default = "default_min")]
    pub min_off_minutes: u32,
    /// A load that takes a current (an electric car), followed ampere by
    /// ampere instead of switched whole.
    #[serde(default)]
    pub current: Option<CurrentConfig>,
}

fn default_min() -> u32 {
    10
}

/// How a modulated load's current follows the surplus.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurrentConfig {
    /// The point its current is set on, in amperes (`tesla:…/charge_amps`).
    pub point: String,
    /// The lowest current worth running at (A); below it, the load stops.
    #[serde(default = "default_min_a")]
    pub min_a: f64,
    /// The highest current to ask (A): the charger's (or the line's) limit.
    pub max_a: f64,
    /// The line's voltage: watts to amperes.
    #[serde(default = "default_volts")]
    pub volts: f64,
    /// The grid power aimed at (W): slightly negative keeps a little going
    /// out rather than buying.
    #[serde(default)]
    pub target_grid_w: f64,
    /// No change while the grid stays this close to the target (W).
    #[serde(default = "default_deadband")]
    pub deadband_w: f64,
    /// The most a step moves the current (A).
    #[serde(default = "default_step")]
    pub step_a: f64,
    /// Whether the load is connected (a car's cable): unplugged, nothing is
    /// ordered.
    #[serde(default)]
    pub plugged: Option<String>,
    /// What it draws, measured (W: a plug ahead of the charger). It says
    /// whether the load runs, rather than the load's own word (a car's
    /// charging state lags, or says « charging » while nothing flows).
    #[serde(default)]
    pub drawn: Option<String>,
}

/// Above this, a measured load draws (W): a car asleep on its plug takes a
/// few watts, one charging at 1 A some 230.
const DRAWING_W: f64 = 100.0;

/// Whether the load runs: the measure when there is one, else its own word.
fn drawing(watts: Option<f64>, said: Option<bool>) -> Option<bool> {
    watts.map(|w| w > DRAWING_W).or(said)
}

fn default_min_a() -> f64 {
    1.0
}

fn default_volts() -> f64 {
    230.0
}

fn default_deadband() -> f64 {
    175.0
}

fn default_step() -> f64 {
    3.0
}

impl CurrentConfig {
    fn check(&self, id: &str) -> Result<(), String> {
        for point in std::iter::once(&self.point)
            .chain(&self.plugged)
            .chain(&self.drawn)
        {
            if !is_point(point) {
                return Err(format!("load {id:?}: {point:?} is not a point id"));
            }
        }
        let finite = [
            self.min_a,
            self.max_a,
            self.volts,
            self.target_grid_w,
            self.deadband_w,
            self.step_a,
        ]
        .iter()
        .all(|v| v.is_finite());
        if !finite
            || !(0.0..=80.0).contains(&self.min_a)
            || !(1.0..=80.0).contains(&self.max_a)
            || self.min_a > self.max_a
            || !(100.0..=400.0).contains(&self.volts)
            || self.deadband_w < 0.0
            || self.step_a < 1.0
        {
            return Err(format!(
                "load {id:?}: current: 0 ≤ min_a ≤ max_a ≤ 80 A, volts 100–400, deadband_w ≥ 0, step_a ≥ 1"
            ));
        }
        Ok(())
    }
}

fn is_point(point: &str) -> bool {
    matches!(point.split_once('/'), Some((device, key)) if device.contains(':') && !key.is_empty())
}

/// An off-peak stretch in minutes after local midnight; `end < start`
/// crosses midnight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stretch {
    start: u32,
    end: u32,
}

impl Stretch {
    pub fn parse(text: &str) -> Result<Self, String> {
        let minutes = |hm: &str| -> Option<u32> {
            let (h, m) = hm.trim().split_once(':')?;
            let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
            (h < 24 && m < 60).then_some(h * 60 + m)
        };
        let (a, b) = text
            .split_once('-')
            .ok_or_else(|| format!("{text:?}: expected \"HH:MM-HH:MM\""))?;
        match (minutes(a), minutes(b)) {
            (Some(start), Some(end)) if start != end => Ok(Self { start, end }),
            _ => Err(format!("{text:?}: expected \"HH:MM-HH:MM\"")),
        }
    }

    fn contains(self, minute: u32) -> bool {
        if self.start < self.end {
            (self.start..self.end).contains(&minute)
        } else {
            minute >= self.start || minute < self.end
        }
    }
}

impl LoadConfig {
    pub fn check(&self) -> Result<(), String> {
        if self.id.is_empty()
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(format!(
                "load id {:?}: letters, digits, '_' or '-' only",
                self.id
            ));
        }
        for point in [&self.switch, &self.grid]
            .into_iter()
            .chain(&self.grid_export)
        {
            if !is_point(point) {
                return Err(format!("load {:?}: {point:?} is not a point id", self.id));
            }
        }
        if let Some(current) = &self.current {
            current.check(&self.id)?;
        }
        if !(self.power_w.is_finite() && self.power_w > 0.0) {
            return Err(format!("load {:?}: power_w must be above 0", self.id));
        }
        for s in &self.offpeak {
            Stretch::parse(s).map_err(|e| format!("load {:?}: offpeak {e}", self.id))?;
        }
        Ok(())
    }

    fn stretches(&self) -> Vec<Stretch> {
        self.offpeak
            .iter()
            .filter_map(|s| Stretch::parse(s).ok())
            .collect()
    }
}

/// What the controller sees at one tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    pub now: u64,
    /// Signed power at the main feed (W), if known.
    pub grid_w: Option<f64>,
    /// The relay, if known.
    pub on: Option<bool>,
    pub offpeak: bool,
}

/// What the controller remembers between ticks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Memory {
    /// When the relay last moved (as seen, or as ordered).
    pub changed: u64,
    surplus_since: Option<u64>,
    buying_since: Option<u64>,
    /// Time run in the current cycle.
    pub ran_ms: u64,
    last_tick: Option<u64>,
    was_offpeak: bool,
    /// The relay as last seen (a change by hand restarts `changed`).
    on_seen: Option<bool>,
    /// A modulated load: the last current ordered and when, the last start
    /// ordered and how many in a row did not make it draw, and no order
    /// before `quiet_until` (one just failed, `failures` in a row).
    amps_ordered: Option<(f64, u64)>,
    start_ordered: Option<u64>,
    starts: u32,
    quiet_until: u64,
    failures: u32,
    /// Moli started the charge that runs (its minimum run time holds); a
    /// charge started by someone else is cut at once when it should not run.
    started: bool,
    stop_ordered: Option<u64>,
    /// When the phones last heard of a charge Moli cut.
    alerted: Option<u64>,
}

/// Why the load is (or is about to be) on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Forced,
    Stopped,
    OffPeak,
    Surplus,
    Buying,
    TopUp,
    Waiting,
    NoGrid,
    Holding,
    Unplugged,
    Unknown,
}

impl Reason {
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Forced => "marche_forcee",
            Self::Stopped => "arret",
            Self::OffPeak => "heures_creuses",
            Self::Surplus => "surplus_solaire",
            Self::Buying => "achat_reseau",
            Self::TopUp => "complement_heures_creuses",
            Self::Waiting => "attente_surplus",
            Self::NoGrid => "compteur_absent",
            Self::Holding => "duree_minimale",
            Self::Unplugged => "debranchee",
            Self::Unknown => "etat_inconnu",
        }
    }
}

/// Time run, and the cycle: it ends when an off-peak stretch ends.
fn account(memory: &mut Memory, now: u64, on: Option<bool>, offpeak: bool) {
    if let (Some(last), Some(true)) = (memory.last_tick, on) {
        memory.ran_ms += now.saturating_sub(last).min(5 * MINUTE_MS);
    }
    if memory.was_offpeak && !offpeak {
        memory.ran_ms = 0;
    }
    memory.last_tick = Some(now);
    memory.was_offpeak = offpeak;
}

/// What the controller sees of a modulated load at one tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeenCurrent {
    pub now: u64,
    /// Signed power at the main feed (W), if known.
    pub grid_w: Option<f64>,
    /// Whether it draws (a car: charging), if known.
    pub on: Option<bool>,
    /// The current it is set to (A), if known.
    pub amps: Option<f64>,
    /// Whether it is connected (a car's cable), if known.
    pub plugged: Option<bool>,
    pub offpeak: bool,
}

/// One tick of a modulated load: the current wanted (`0` = stopped,
/// `None` = leave it as it is), and why.
pub fn decide_current(
    load: &LoadConfig,
    current: &CurrentConfig,
    mode: &str,
    memory: &mut Memory,
    seen: SeenCurrent,
) -> (Option<f64>, Reason) {
    account(memory, seen.now, seen.on, seen.offpeak);
    if seen.on == Some(true) || seen.plugged == Some(false) {
        memory.starts = 0; // it draws, or a new plug-in: starts are worth it again
    }
    if seen.on == Some(false) {
        memory.started = false;
    }
    if seen.plugged == Some(false) {
        memory.surplus_since = None;
        return (None, Reason::Unplugged);
    }
    // Declared but not known yet (a car asleep since Moli started): ordering
    // would wake it up for maybe nothing.
    if current.plugged.is_some() && seen.plugged.is_none() {
        memory.surplus_since = None;
        return (None, Reason::Unknown);
    }
    let max = current.max_a;
    match mode {
        "marche" => return (Some(max), Reason::Forced),
        "arret" => return (Some(0.0), Reason::Stopped),
        "heures_creuses" => return (Some(if seen.offpeak { max } else { 0.0 }), Reason::OffPeak),
        _ => {}
    }
    if seen.offpeak && memory.ran_ms < u64::from(load.daily_minutes) * MINUTE_MS {
        return (Some(max), Reason::TopUp);
    }
    let Some(grid) = seen.grid_w else {
        memory.surplus_since = None;
        return (None, Reason::NoGrid);
    };
    let on = seen.on.unwrap_or(false);
    // What it runs at: nothing while it does not draw.
    let now_a = if on {
        seen.amps.unwrap_or(0.0).clamp(0.0, max)
    } else {
        0.0
    };
    let error = grid - current.target_grid_w;
    let since_change = seen.now.saturating_sub(memory.changed);
    if error > current.deadband_w {
        memory.surplus_since = None;
        if now_a <= 0.0 {
            return (None, Reason::Waiting);
        }
        let down = (error / current.volts).ceil().clamp(1.0, current.step_a);
        let next = now_a - down;
        if next < current.min_a {
            // Only a charge Moli started is held: one started by someone
            // else (an app, the car's schedule) is cut at once.
            if memory.started && since_change < u64::from(load.min_on_minutes) * MINUTE_MS {
                return (None, Reason::Holding);
            }
            return (Some(0.0), Reason::Buying);
        }
        return (Some(next), Reason::Surplus);
    }
    if error < -current.deadband_w {
        let up = (-error / current.volts).floor().clamp(1.0, current.step_a);
        if now_a <= 0.0 {
            // Starting: on a surplus that lasts, and that is worth it.
            let since = *memory.surplus_since.get_or_insert(seen.now);
            let start = up.max(current.min_a).min(max);
            if (-error) < start * current.volts * 0.9
                || seen.now.saturating_sub(since) < SUSTAINED_MS
            {
                return (None, Reason::Waiting);
            }
            if since_change < u64::from(load.min_off_minutes) * MINUTE_MS {
                return (None, Reason::Holding);
            }
            return (Some(start), Reason::Surplus);
        }
        return (Some((now_a + up).min(max)), Reason::Surplus);
    }
    memory.surplus_since = None;
    (
        None,
        if now_a > 0.0 {
            Reason::Surplus
        } else {
            Reason::Waiting
        },
    )
}

/// The orders that bring a modulated load to `wanted` amperes: the current
/// first, then the start; or the stop. An order already given and taken is
/// not repeated: the same current within [`REPEAT_MS`], a start within
/// [`RESTART_MS`] (a full car answers « complete » and does not draw).
fn orders_for(wanted: f64, seen: SeenCurrent, memory: &Memory) -> (Option<f64>, Option<bool>) {
    if seen.now < memory.quiet_until {
        return (None, None);
    }
    if wanted <= 0.0 {
        let restop = memory
            .stop_ordered
            .is_some_and(|at| seen.now.saturating_sub(at) < RESTOP_MS);
        return (None, (seen.on == Some(true) && !restop).then_some(false));
    }
    let recent = |at: u64, window: u64| seen.now.saturating_sub(at) < window;
    // Whole amperes: closer than half an ampere is the same current.
    let same = |a: f64| (a - wanted).abs() < 0.5;
    let amps = (!seen.amps.is_some_and(same)
        && !memory
            .amps_ordered
            .is_some_and(|(a, at)| same(a) && recent(at, REPEAT_MS)))
    .then_some(wanted);
    let start = (seen.on != Some(true)
        && !memory
            .start_ordered
            .is_some_and(|at| recent(at, backoff(RESTART_MS, memory.starts))))
    .then_some(true);
    (amps, start)
}

/// One tick: the relay state wanted (`None` = leave it), and why.
pub fn decide(
    load: &LoadConfig,
    mode: &str,
    memory: &mut Memory,
    seen: Seen,
) -> (Option<bool>, Reason) {
    account(memory, seen.now, seen.on, seen.offpeak);

    let wanted = |on: bool, reason| (Some(on), reason);
    match mode {
        "marche" => return wanted(true, Reason::Forced),
        "arret" => return wanted(false, Reason::Stopped),
        "heures_creuses" => return wanted(seen.offpeak, Reason::OffPeak),
        _ => {}
    }
    let on = seen.on.unwrap_or(false);
    let top_up = seen.offpeak && memory.ran_ms < u64::from(load.daily_minutes) * MINUTE_MS;
    let Some(grid) = seen.grid_w else {
        memory.surplus_since = None;
        memory.buying_since = None;
        return wanted(
            seen.offpeak && (top_up || load.daily_minutes == 0),
            Reason::NoGrid,
        );
    };
    // Surplus as if the load were off: what it draws now goes back out.
    let surplus = if on { load.power_w - grid } else { -grid };
    let held = |since: &mut Option<u64>, now: u64, true_now: bool| {
        if !true_now {
            *since = None;
            return false;
        }
        let at = *since.get_or_insert(now);
        now.saturating_sub(at) >= SUSTAINED_MS
    };
    let surplus_held = held(
        &mut memory.surplus_since,
        seen.now,
        surplus >= load.power_w * 0.9,
    );
    let buying_held = held(
        &mut memory.buying_since,
        seen.now,
        on && grid > load.power_w / 4.0,
    );
    let since_change = seen.now.saturating_sub(memory.changed);
    if on {
        if top_up {
            return (None, Reason::TopUp);
        }
        if buying_held {
            if since_change < u64::from(load.min_on_minutes) * MINUTE_MS {
                return (None, Reason::Holding);
            }
            return wanted(false, Reason::Buying);
        }
        (None, Reason::Surplus)
    } else {
        if top_up {
            return wanted(true, Reason::TopUp);
        }
        if surplus_held {
            if since_change < u64::from(load.min_off_minutes) * MINUTE_MS {
                return (None, Reason::Holding);
            }
            return wanted(true, Reason::Surplus);
        }
        (None, Reason::Waiting)
    }
}

/// The driver running every load of `[[energy.load]]`.
#[derive(Debug)]
pub struct Loads {
    hub: Hub,
    configs: Vec<LoadConfig>,
    tz: TimeZone,
    /// The tariff's period point (« HP.. » / « HC.. »), when declared.
    period: Option<String>,
}

impl Loads {
    #[must_use]
    pub fn new(hub: Hub, loads: Vec<LoadConfig>, tz: TimeZone, period: Option<String>) -> Self {
        Self {
            hub,
            configs: loads,
            tz,
            period,
        }
    }

    fn number(&self, point: &str) -> Option<f64> {
        let state = self.hub.current_state(&PointId::from(point.to_owned()))?;
        state.value.as_f64()
    }

    /// The grid's signed power (W): one point, or import minus export.
    /// Either one unknown makes it unknown (never half a reading).
    fn grid(&self, load: &LoadConfig) -> Option<f64> {
        let bought = self.number(&load.grid)?;
        match &load.grid_export {
            Some(export) => Some(bought - self.number(export)?),
            None => Some(bought),
        }
    }

    fn switch(&self, point: &str) -> Option<bool> {
        match self
            .hub
            .current_state(&PointId::from(point.to_owned()))?
            .value
        {
            Value::Bool(b) => Some(b),
            Value::Text(ref t) => match t.to_ascii_lowercase().as_str() {
                "on" | "true" => Some(true),
                "off" | "false" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    fn offpeak(&self, load: &LoadConfig, now: u64) -> bool {
        let stretches = load.stretches();
        if !stretches.is_empty() {
            let minute = i64::try_from(now)
                .ok()
                .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
                .map(|t| t.to_zoned(self.tz.clone()))
                .map_or(0, |z| {
                    u32::try_from(i32::from(z.hour()) * 60 + i32::from(z.minute())).unwrap_or(0)
                });
            return stretches.iter().any(|s| s.contains(minute));
        }
        self.period
            .as_deref()
            .and_then(|p| self.hub.current_state(&PointId::from(p.to_owned())))
            .is_some_and(
                |s| matches!(s.value, Value::Text(ref t) if period_key(t).starts_with("hc")),
            )
    }
}

fn device(id: DeviceId, instance: &InstanceId, load: &LoadConfig) -> Device {
    let read = Access {
        read: true,
        write: false,
    };
    let mut device = Device {
        id,
        instance: instance.clone(),
        native_name: load.name.as_str().into(),
        manufacturer: Some("Moli".into()),
        model: Some(moli_i18n::tr!("serveur.energie.charge.modele").into()),
        description: None,
        native_room: None,
        members: Vec::new(),
        points: vec![
            PointSpec {
                key: "mode".into(),
                label: moli_i18n::tr!("serveur.energie.charge.mode").into(),
                kind: Kind::Enum {
                    values: MODES.iter().map(|m| Arc::from(*m)).collect(),
                },
                access: Access {
                    read: true,
                    write: true,
                },
                unit: None,
                semantic: Semantic::Config,
            },
            PointSpec {
                key: "reason".into(),
                label: moli_i18n::tr!("serveur.energie.charge.raison").into(),
                kind: Kind::Text,
                access: read,
                unit: None,
                semantic: Semantic::Other,
            },
            PointSpec {
                key: "ran_minutes".into(),
                label: moli_i18n::tr!("serveur.energie.charge.duree").into(),
                kind: Kind::Numeric {
                    min: None,
                    max: None,
                    step: None,
                },
                access: read,
                unit: Some(Unit::Minute),
                semantic: Semantic::Other,
            },
        ],
    };
    if let Some(current) = &load.current {
        device.points.extend(current_points(current));
    }
    device
}

/// A modulated load's own points: two settings the family tunes (the grid
/// power aimed at, the highest current), the current Moli wants, and the
/// device it drives (a dashboard shows the car next to it).
fn current_points(current: &CurrentConfig) -> Vec<PointSpec> {
    let read = Access {
        read: true,
        write: false,
    };
    let write = Access {
        read: true,
        write: true,
    };
    let numeric = |min: f64, max: f64, step: f64| Kind::Numeric {
        min: Some(min),
        max: Some(max),
        step: Some(step),
    };
    vec![
        PointSpec {
            key: "target_grid_w".into(),
            label: moli_i18n::tr!("serveur.energie.charge.cible").into(),
            kind: numeric(-TARGET_LIMIT_W, TARGET_LIMIT_W, 25.0),
            access: write,
            unit: Some(Unit::Watt),
            semantic: Semantic::Config,
        },
        PointSpec {
            key: "max_a".into(),
            label: moli_i18n::tr!("serveur.energie.charge.max").into(),
            kind: numeric(current.min_a.max(1.0), current.max_a, 1.0),
            access: write,
            unit: Some(Unit::Ampere),
            semantic: Semantic::Config,
        },
        PointSpec {
            key: "amps".into(),
            label: moli_i18n::tr!("serveur.energie.charge.intensite").into(),
            kind: numeric(0.0, current.max_a, 1.0),
            access: read,
            unit: Some(Unit::Ampere),
            semantic: Semantic::Other,
        },
        PointSpec {
            key: "drives".into(),
            label: moli_i18n::tr!("serveur.energie.charge.pilote").into(),
            kind: Kind::Text,
            access: read,
            unit: None,
            semantic: Semantic::Other,
        },
    ]
}

/// The grid target the family may choose, either way (W).
const TARGET_LIMIT_W: f64 = 2000.0;

impl CurrentConfig {
    /// The settings as the family tuned them (`None`: as configured),
    /// never beyond what the configuration allows.
    #[must_use]
    pub fn tuned(&self, target_grid_w: Option<f64>, max_a: Option<f64>) -> Self {
        let mut tuned = self.clone();
        if let Some(t) = target_grid_w.filter(|t| t.is_finite()) {
            tuned.target_grid_w = t.clamp(-TARGET_LIMIT_W, TARGET_LIMIT_W);
        }
        if let Some(m) = max_a.filter(|m| m.is_finite()) {
            tuned.max_a = m.round().clamp(self.min_a.max(1.0), self.max_a);
        }
        tuned
    }
}

impl Driver for Loads {
    fn kind(&self) -> &'static str {
        "loads"
    }

    fn run<'a>(&'a self, ctx: &'a mut DriverCtx) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async move {
            let ids: Vec<DeviceId> = self.configs.iter().map(|l| ctx.device_id(&l.id)).collect();
            for (id, load) in ids.iter().zip(&self.configs) {
                ctx.upsert_device(device(id.clone(), ctx.instance(), load));
                // The family's choice survives restarts (state cache).
                if ctx.current(id, "mode").is_none() {
                    ctx.set_state(id, "mode", Value::Text("auto".into()));
                }
                if let Some(current) = &load.current {
                    if ctx.current(id, "target_grid_w").is_none() {
                        ctx.set_state(id, "target_grid_w", Value::Float(current.target_grid_w));
                    }
                    if ctx.current(id, "max_a").is_none() {
                        ctx.set_state(id, "max_a", Value::Float(current.max_a));
                    }
                    let drives = current.point.split_once('/').map_or("", |(d, _)| d);
                    ctx.set_state(id, "drives", Value::Text(drives.into()));
                }
                ctx.set_availability(id, true);
            }
            ctx.ready();
            let mut memories = vec![Memory::default(); self.configs.len()];
            let mut tick = tokio::time::interval(TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    command = ctx.next_command() => {
                        let Some(command) = command else { return Ok(()) };
                        // Only `mode` and the settings are writable; the hub
                        // checked the value against the point's kind.
                        ctx.set_state(&command.device.id, &command.key, command.value.clone());
                        command.reply(Ok(()));
                    }
                    _ = tick.tick() => {
                        for ((id, load), memory) in ids.iter().zip(&self.configs).zip(&mut memories) {
                            self.step(ctx, id, load, memory).await;
                        }
                    }
                }
            }
        })
    }
}

impl Loads {
    async fn step(&self, ctx: &DriverCtx, id: &DeviceId, load: &LoadConfig, memory: &mut Memory) {
        let now = now_ms();
        let mode = match ctx.current(id, "mode") {
            Some(Value::Text(m)) => m.to_string(),
            _ => "auto".to_owned(),
        };
        if let Some(current) = &load.current {
            self.step_current(ctx, id, load, current, &mode, memory, now)
                .await;
            return;
        }
        let on = self.switch(&load.switch);
        if memory.last_tick.is_some() && on.is_some() && memory.on_seen != on {
            memory.changed = now; // moved by hand, or by the order below
        }
        memory.on_seen = on;
        let seen = Seen {
            now,
            grid_w: self.grid(load),
            on,
            offpeak: self.offpeak(load, now),
        };
        let (order, reason) = decide(load, &mode, memory, seen);
        ctx.set_state(id, "reason", Value::Text(reason.key().into()));
        #[allow(clippy::cast_precision_loss)]
        ctx.set_state(
            id,
            "ran_minutes",
            Value::Float((memory.ran_ms / MINUTE_MS) as f64),
        );
        if let Some(wanted) = order
            && on != Some(wanted)
        {
            let point = PointId::from(load.switch.clone());
            let actor = format!("charge « {} »", load.name);
            match self
                .hub
                .command(&point, Value::Bool(wanted), Origin::System, Some(actor))
                .await
            {
                Ok(()) => memory.changed = now,
                Err(e) => tracing::warn!(load = load.id, error = %e, "driven load: order refused"),
            }
        }
    }
}

impl Loads {
    /// One tick of a modulated load: decide, then order what differs.
    #[allow(clippy::too_many_arguments)]
    async fn step_current(
        &self,
        ctx: &DriverCtx,
        id: &DeviceId,
        load: &LoadConfig,
        current: &CurrentConfig,
        mode: &str,
        memory: &mut Memory,
        now: u64,
    ) {
        let watts = current.drawn.as_deref().and_then(|p| self.number(p));
        let on = drawing(watts, self.switch(&load.switch));
        if memory.last_tick.is_some() && on.is_some() && memory.on_seen != on {
            memory.changed = now;
        }
        memory.on_seen = on;
        let seen = SeenCurrent {
            now,
            grid_w: self.grid(load),
            on,
            amps: self.number(&current.point),
            plugged: current.plugged.as_deref().and_then(|p| self.switch(p)),
            offpeak: self.offpeak(load, now),
        };
        let setting = |key| ctx.current(id, key).and_then(|v| v.as_f64());
        let current = &current.tuned(setting("target_grid_w"), setting("max_a"));
        let (wanted, reason) = decide_current(load, current, mode, memory, seen);
        let amps = match wanted {
            Some(a) => a,
            None if seen.on == Some(true) => seen.amps.unwrap_or(0.0),
            None => 0.0,
        };
        ctx.set_state(id, "amps", Value::Float(amps));
        ctx.set_state(id, "reason", Value::Text(reason.key().into()));
        #[allow(clippy::cast_precision_loss)]
        ctx.set_state(
            id,
            "ran_minutes",
            Value::Float((memory.ran_ms / MINUTE_MS) as f64),
        );
        let Some(wanted) = wanted else {
            return;
        };
        let (amps, switch) = orders_for(wanted, seen, memory);
        let actor = format!("charge « {} »", load.name);
        if let Some(amps) = amps {
            let point = PointId::from(current.point.clone());
            match self
                .hub
                .command(
                    &point,
                    Value::Float(amps),
                    Origin::System,
                    Some(actor.clone()),
                )
                .await
            {
                Ok(()) => {
                    memory.amps_ordered = Some((amps, now));
                    memory.failures = 0;
                }
                Err(e) => {
                    tracing::warn!(load = load.id, error = %e, "driven load: current refused");
                    memory.quiet_until = now + backoff(QUIET_MS, memory.failures);
                    memory.failures += 1;
                    return;
                }
            }
        }
        if let Some(start) = switch {
            let point = PointId::from(load.switch.clone());
            match self
                .hub
                .command(&point, Value::Bool(start), Origin::System, Some(actor))
                .await
            {
                Ok(()) => {
                    memory.changed = now;
                    memory.failures = 0;
                    if start {
                        // The one before did not make it draw.
                        if memory.start_ordered.is_some() {
                            memory.starts += 1;
                        }
                        memory.start_ordered = Some(now);
                        memory.started = true;
                    } else {
                        memory.stop_ordered = Some(now);
                        if !memory.started && alert_due(memory, now) {
                            memory.alerted = Some(now);
                            self.alert(load, reason);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(load = load.id, error = %e, "driven load: order refused");
                    memory.quiet_until = now + backoff(QUIET_MS, memory.failures);
                    memory.failures += 1;
                }
            }
        }
    }
}

/// Whether the phones may hear of a cut charge again.
fn alert_due(memory: &Memory, now: u64) -> bool {
    memory
        .alerted
        .is_none_or(|at| now.saturating_sub(at) >= ALERT_MS)
}

/// Why Moli cut a charge, in words.
fn cut_why(reason: Reason) -> String {
    match reason {
        Reason::Stopped => moli_i18n::tr!("serveur.energie.charge.pourquoi_arret"),
        Reason::OffPeak => moli_i18n::tr!("serveur.energie.charge.pourquoi_heures_creuses"),
        _ => moli_i18n::tr!("serveur.energie.charge.pourquoi_soleil"),
    }
}

impl Loads {
    /// The phones (or, with none paired, the dashboard) hear that a charge
    /// started by someone else was cut, and why.
    fn alert(&self, load: &LoadConfig, reason: Reason) {
        let title = moli_i18n::tr!("serveur.energie.charge.coupee_titre", nom = load.name);
        let message = moli_i18n::tr!(
            "serveur.energie.charge.coupee",
            nom = load.name,
            raison = cut_why(reason)
        );
        let phones = self.hub.writable_points("push");
        let from = format!("charge « {} »", load.name);
        if phones.is_empty() {
            self.hub.notice(moli_core::Notice {
                title: Some(title),
                message,
                from: Some(from),
                ts: now_ms(),
                to: None,
            });
            return;
        }
        let hub = self.hub.clone();
        let text = format!("{title}\n{message}");
        tokio::spawn(async move {
            for point in phones {
                if let Err(e) = hub
                    .command(
                        &point,
                        Value::Text(text.clone().into()),
                        Origin::System,
                        Some(from.clone()),
                    )
                    .await
                {
                    tracing::warn!(point = %point, error = %e, "driven load: phone not told");
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct OfflineReadings;
    impl Driver for OfflineReadings {
        fn kind(&self) -> &'static str {
            "load-test"
        }
        fn run<'a>(&'a self, ctx: &'a mut DriverCtx) -> BoxFuture<'a, anyhow::Result<()>> {
            Box::pin(async move {
                let id = ctx.device_id("meter");
                ctx.upsert_device(Device {
                    id: id.clone(),
                    instance: ctx.instance().clone(),
                    native_name: "Synthetic meter".into(),
                    manufacturer: None,
                    model: None,
                    description: None,
                    native_room: None,
                    members: vec![],
                    points: vec![
                        PointSpec {
                            key: "power".into(),
                            label: "Power".into(),
                            kind: Kind::Numeric {
                                min: None,
                                max: None,
                                step: None,
                            },
                            access: Access {
                                read: true,
                                write: false,
                            },
                            unit: None,
                            semantic: Semantic::Other,
                        },
                        PointSpec {
                            key: "on".into(),
                            label: "On".into(),
                            kind: Kind::Binary,
                            access: Access {
                                read: true,
                                write: false,
                            },
                            unit: None,
                            semantic: Semantic::Other,
                        },
                        PointSpec {
                            key: "period".into(),
                            label: "Period".into(),
                            kind: Kind::Text,
                            access: Access {
                                read: true,
                                write: false,
                            },
                            unit: None,
                            semantic: Semantic::Other,
                        },
                    ],
                });
                ctx.set_state(&id, "power", Value::Float(-3000.0));
                ctx.set_state(&id, "on", Value::Bool(false));
                ctx.set_state(&id, "period", Value::Text("HC..".into()));
                ctx.set_availability(&id, false);
                ctx.ready();
                ctx.cancelled().await;
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn offline_readings_stay_visible_but_do_not_drive_loads() {
        let hub = Hub::new(moli_runtime::HubOptions::default()).unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let task = moli_runtime::spawn_driver(
            &hub,
            "synthetic".into(),
            Arc::new(OfflineReadings),
            cancel.clone(),
        );
        for _ in 0..200 {
            if hub
                .device(&DeviceId::from("synthetic:meter"))
                .is_some_and(|view| view.online == Some(false))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(hub.state(&PointId::from("synthetic:meter/power")).is_some());
        let loads = Loads::new(
            hub,
            vec![],
            TimeZone::UTC,
            Some("synthetic:meter/period".into()),
        );
        assert_eq!(loads.number("synthetic:meter/power"), None);
        let mut split = heater();
        split.grid = "synthetic:meter/power".into();
        split.grid_export = Some("synthetic:meter/power".into());
        assert_eq!(loads.grid(&split), None, "an offline half makes no reading");
        assert_eq!(loads.switch("synthetic:meter/on"), None);
        let mut config = heater();
        config.offpeak.clear();
        assert!(!loads.offpeak(&config, now_ms()));
        let mut memory = Memory::default();
        for minute in [0, 3, 15] {
            assert_ne!(
                decide(
                    &config,
                    "auto",
                    &mut memory,
                    seen(minute, loads.number("synthetic:meter/power"), false, false)
                )
                .0,
                Some(true),
                "an old surplus must not energize a load"
            );
        }
        cancel.cancel();
        task.await.unwrap();
    }

    fn heater() -> LoadConfig {
        LoadConfig {
            id: "chauffe_eau".into(),
            name: "Chauffe-eau".into(),
            switch: "relais:r_switch_0/on".into(),
            grid: "pince:p/power".into(),
            grid_export: None,
            power_w: 2400.0,
            offpeak: vec!["22:00-06:00".into()],
            daily_minutes: 120,
            min_on_minutes: 10,
            min_off_minutes: 10,
            current: None,
        }
    }

    /// A car on a 9 A line, aiming at 75 W going out, ±175 W.
    fn car() -> (LoadConfig, CurrentConfig) {
        let current = CurrentConfig {
            point: "tesla:1/charge_amps".into(),
            min_a: 1.0,
            max_a: 9.0,
            volts: 230.0,
            target_grid_w: -75.0,
            deadband_w: 175.0,
            step_a: 3.0,
            plugged: Some("tesla:1/plugged_in".into()),
            drawn: None,
        };
        let load = LoadConfig {
            id: "voiture".into(),
            name: "Voiture".into(),
            switch: "tesla:1/charging".into(),
            grid: "pince:p/power".into(),
            grid_export: None,
            power_w: 2070.0,
            offpeak: vec!["22:00-06:00".into()],
            daily_minutes: 0,
            min_on_minutes: 0,
            min_off_minutes: 0,
            current: Some(current.clone()),
        };
        (load, current)
    }

    fn at(now_min: u64, grid: f64, on: bool, amps: f64) -> SeenCurrent {
        SeenCurrent {
            now: 3_600_000 * 100 + now_min * MINUTE_MS,
            grid_w: Some(grid),
            on: Some(on),
            amps: Some(amps),
            plugged: Some(true),
            offpeak: false,
        }
    }

    #[test]
    fn the_current_follows_the_surplus_a_few_amperes_a_step() {
        let (load, current) = car();
        let mut memory = Memory::default();
        // Charging at 5 A, 1 kW going out: up, at most 3 A.
        let (wanted, why) = decide_current(
            &load,
            &current,
            "auto",
            &mut memory,
            at(0, -1000.0, true, 5.0),
        );
        assert_eq!((wanted, why), (Some(8.0), Reason::Surplus));
        // Never above the maximum.
        assert_eq!(
            decide_current(
                &load,
                &current,
                "auto",
                &mut memory,
                at(1, -1000.0, true, 8.0)
            )
            .0,
            Some(9.0)
        );
        // Buying 500 W: down, by what it takes (500 + 75 W → 3 A).
        assert_eq!(
            decide_current(
                &load,
                &current,
                "auto",
                &mut memory,
                at(2, 500.0, true, 9.0)
            )
            .0,
            Some(6.0)
        );
        // Buying a little: one ampere.
        assert_eq!(
            decide_current(
                &load,
                &current,
                "auto",
                &mut memory,
                at(3, 150.0, true, 6.0)
            )
            .0,
            Some(5.0)
        );
        // Within the margin: left as it is.
        let (wanted, why) =
            decide_current(&load, &current, "auto", &mut memory, at(4, 50.0, true, 5.0));
        assert_eq!((wanted, why), (None, Reason::Surplus));
        // Buying more than the lowest current can save: stopped.
        assert_eq!(
            decide_current(
                &load,
                &current,
                "auto",
                &mut memory,
                at(5, 800.0, true, 1.0)
            ),
            (Some(0.0), Reason::Buying)
        );
    }

    #[test]
    fn it_starts_only_on_a_surplus_that_lasts_and_is_worth_it() {
        let (load, current) = car();
        let mut memory = Memory::default();
        // 400 W out: worth 1 A, but only after three minutes.
        assert_eq!(
            decide_current(
                &load,
                &current,
                "auto",
                &mut memory,
                at(0, -400.0, false, 0.0)
            ),
            (None, Reason::Waiting)
        );
        assert_eq!(
            decide_current(
                &load,
                &current,
                "auto",
                &mut memory,
                at(2, -400.0, false, 0.0)
            )
            .0,
            None
        );
        assert_eq!(
            decide_current(
                &load,
                &current,
                "auto",
                &mut memory,
                at(3, -400.0, false, 0.0)
            ),
            (Some(1.0), Reason::Surplus)
        );
        // A cloud: the clock starts again.
        let mut memory = Memory::default();
        decide_current(
            &load,
            &current,
            "auto",
            &mut memory,
            at(0, -400.0, false, 0.0),
        );
        decide_current(
            &load,
            &current,
            "auto",
            &mut memory,
            at(2, 100.0, false, 0.0),
        );
        assert_eq!(
            decide_current(
                &load,
                &current,
                "auto",
                &mut memory,
                at(4, -400.0, false, 0.0)
            )
            .0,
            None
        );
        // A car stopped while it is set to 6 A runs at nothing: no stop order.
        assert_eq!(
            decide_current(
                &load,
                &current,
                "auto",
                &mut Memory::default(),
                at(0, 600.0, false, 6.0)
            ),
            (None, Reason::Waiting)
        );
    }

    #[test]
    fn the_family_mode_and_the_off_peak_hours_win() {
        let (mut load, current) = car();
        let mut memory = Memory::default();
        assert_eq!(
            decide_current(
                &load,
                &current,
                "marche",
                &mut memory,
                at(0, 900.0, true, 2.0)
            )
            .0,
            Some(9.0)
        );
        assert_eq!(
            decide_current(
                &load,
                &current,
                "arret",
                &mut memory,
                at(0, -3000.0, true, 9.0)
            )
            .0,
            Some(0.0)
        );
        let mut night = at(0, 900.0, false, 0.0);
        night.offpeak = true;
        assert_eq!(
            decide_current(&load, &current, "heures_creuses", &mut memory, night).0,
            Some(9.0)
        );
        // In `auto`, the off-peak top-up runs at the maximum.
        load.daily_minutes = 120;
        assert_eq!(
            decide_current(&load, &current, "auto", &mut Memory::default(), night),
            (Some(9.0), Reason::TopUp)
        );
        // The cable not known yet (asleep since Moli started): nothing either.
        let mut unknown = at(0, -3000.0, false, 0.0);
        unknown.plugged = None;
        assert_eq!(
            decide_current(&load, &current, "marche", &mut memory, unknown),
            (None, Reason::Unknown)
        );
        // Unplugged: nothing is ordered, whatever the mode.
        let mut unplugged = at(0, -3000.0, false, 0.0);
        unplugged.plugged = Some(false);
        assert_eq!(
            decide_current(&load, &current, "marche", &mut memory, unplugged),
            (None, Reason::Unplugged)
        );
        // No meter: left as it is.
        let mut blind = at(0, 0.0, true, 5.0);
        blind.grid_w = None;
        assert_eq!(
            decide_current(&load, &current, "auto", &mut memory, blind),
            (None, Reason::NoGrid)
        );
    }

    #[test]
    fn the_plug_says_whether_it_draws_rather_than_the_car() {
        // The car says « charging », the plug 2 W: it does not draw.
        assert_eq!(drawing(Some(2.0), Some(true)), Some(false));
        // 1 A is some 230 W: it draws, whatever the car says.
        assert_eq!(drawing(Some(237.0), Some(false)), Some(true));
        // No measure (no plug, or one offline): the car's word.
        assert_eq!(drawing(None, Some(true)), Some(true));
        assert_eq!(drawing(None, None), None);
    }

    #[test]
    fn a_charge_started_by_someone_else_is_cut_at_once() {
        let (mut load, current) = car();
        load.min_on_minutes = 10;
        // Moli moved the current a minute ago; the car charges at 1 A at
        // night, started by an app: cut now, not in ten minutes.
        let mut memory = Memory {
            changed: at(0, 0.0, true, 1.0).now,
            ..Memory::default()
        };
        let seen = at(1, 300.0, true, 1.0);
        assert_eq!(
            decide_current(&load, &current, "auto", &mut memory, seen),
            (Some(0.0), Reason::Buying)
        );
        // A charge Moli started keeps its minimum run time.
        memory.started = true;
        assert_eq!(
            decide_current(&load, &current, "auto", &mut memory, seen),
            (None, Reason::Holding)
        );
        // Seen stopped: whoever starts it next is someone else again.
        decide_current(
            &load,
            &current,
            "auto",
            &mut memory,
            at(2, 300.0, false, 1.0),
        );
        assert!(!memory.started);
        // A stop is not sent again before the car could say it took it.
        assert_eq!(orders_for(0.0, seen, &memory), (None, Some(false)));
        memory.stop_ordered = Some(seen.now);
        assert_eq!(
            orders_for(0.0, at(1, 300.0, true, 1.0), &memory),
            (None, None)
        );
        assert_eq!(
            orders_for(0.0, at(3, 300.0, true, 1.0), &memory),
            (None, Some(false))
        );
        // The phones hear of it at most once an hour.
        assert!(alert_due(&memory, seen.now));
        memory.alerted = Some(seen.now);
        assert!(!alert_due(&memory, at(30, 0.0, true, 1.0).now));
        assert!(alert_due(&memory, at(61, 0.0, true, 1.0).now));
    }

    #[test]
    fn an_order_taken_is_not_repeated() {
        let mut memory = Memory::default();
        let seen = at(0, -1000.0, false, 0.0);
        // Current first, then the start.
        assert_eq!(orders_for(6.0, seen, &memory), (Some(6.0), Some(true)));
        memory.amps_ordered = Some((6.0, seen.now));
        memory.start_ordered = Some(seen.now);
        // The car has not reported yet: nothing again for a while.
        assert_eq!(
            orders_for(6.0, at(1, -1000.0, false, 0.0), &memory),
            (None, None)
        );
        // A full car still does not draw a quarter of an hour later: started again.
        assert_eq!(
            orders_for(6.0, at(16, -1000.0, false, 6.0), &memory),
            (None, Some(true))
        );
        // A second start that did not make it draw either: half an hour.
        memory.start_ordered = Some(at(16, 0.0, false, 0.0).now);
        memory.starts = 1;
        assert_eq!(
            orders_for(6.0, at(40, -1000.0, false, 6.0), &memory),
            (None, None)
        );
        assert_eq!(
            orders_for(6.0, at(46, -1000.0, false, 6.0), &memory),
            (None, Some(true))
        );
        assert_eq!(backoff(RESTART_MS, 9), BACKOFF_MAX_MS);
        // Seen drawing: starts are worth it again.
        let (load, current) = car();
        decide_current(&load, &current, "auto", &mut memory, at(47, 0.0, true, 6.0));
        assert_eq!(memory.starts, 0);
        memory.start_ordered = Some(seen.now);
        // Charging at the current wanted: nothing.
        assert_eq!(
            orders_for(6.0, at(2, -1000.0, true, 6.0), &memory),
            (None, None)
        );
        // Stop: only a car that draws.
        assert_eq!(
            orders_for(0.0, at(2, 500.0, true, 6.0), &memory),
            (None, Some(false))
        );
        assert_eq!(
            orders_for(0.0, at(2, 500.0, false, 6.0), &memory),
            (None, None)
        );
        // After a failed order, quiet.
        memory.quiet_until = at(3, 0.0, false, 0.0).now;
        assert_eq!(
            orders_for(8.0, at(2, -1000.0, true, 6.0), &memory),
            (None, None)
        );
        assert_eq!(
            orders_for(8.0, at(3, -1000.0, true, 6.0), &memory),
            (Some(8.0), None)
        );
    }

    #[test]
    fn the_family_settings_stay_within_the_configuration() {
        let (_, current) = car();
        let tuned = current.tuned(Some(-200.0), Some(6.4));
        assert!((tuned.target_grid_w + 200.0).abs() < f64::EPSILON);
        assert!((tuned.max_a - 6.0).abs() < f64::EPSILON);
        let wild = current.tuned(Some(1e9), Some(40.0));
        assert!((wild.target_grid_w - TARGET_LIMIT_W).abs() < f64::EPSILON);
        assert!(
            (wild.max_a - 9.0).abs() < f64::EPSILON,
            "never above the line's limit"
        );
        let none = current.tuned(None, Some(f64::NAN));
        assert!((none.max_a - 9.0).abs() < f64::EPSILON);
        assert!((none.target_grid_w + 75.0).abs() < f64::EPSILON);
        let keys: Vec<_> = current_points(&current)
            .iter()
            .map(|p| p.key.to_string())
            .collect();
        assert_eq!(keys, ["target_grid_w", "max_a", "amps", "drives"]);
    }

    #[test]
    fn a_current_section_is_read_and_checked() {
        let parsed: LoadConfig = toml::from_str(
            r#"
            id = "voiture"
            name = "Voiture"
            switch = "tesla:1/charging"
            grid = "p1:m/momentary_active_import"
            grid_export = "p1:m/momentary_active_export"
            power_w = 2070
            [current]
            point = "tesla:1/charge_amps"
            max_a = 9
            target_grid_w = -75
            plugged = "tesla:1/plugged_in"
            drawn = "prise:1/power"
            "#,
        )
        .unwrap();
        parsed.check().unwrap();
        assert_eq!(
            parsed.grid_export.as_deref(),
            Some("p1:m/momentary_active_export")
        );
        let current = parsed.current.unwrap();
        assert!((current.volts - 230.0).abs() < f64::EPSILON);
        assert!((current.min_a - 1.0).abs() < f64::EPSILON);
        assert_eq!(current.drawn.as_deref(), Some("prise:1/power"));
        let (mut load, mut bad) = car();
        bad.drawn = Some("nowhere".into());
        load.current = Some(bad);
        assert!(load.check().is_err());
        let (mut load, mut bad) = car();
        bad.max_a = 0.5;
        load.current = Some(bad);
        assert!(load.check().is_err());
        let (mut load, mut bad) = car();
        bad.point = "nowhere".into();
        load.current = Some(bad);
        assert!(load.check().is_err());
    }

    fn seen(now_min: u64, grid: Option<f64>, on: bool, offpeak: bool) -> Seen {
        Seen {
            now: 3_600_000 * 100 + now_min * MINUTE_MS,
            grid_w: grid,
            on: Some(on),
            offpeak,
        }
    }

    #[test]
    fn a_lasting_surplus_starts_it_and_a_lasting_purchase_stops_it() {
        let load = heater();
        let mut m = Memory::default();
        // Sending 2.6 kW out: not at once, after three minutes.
        assert_eq!(
            decide(&load, "auto", &mut m, seen(0, Some(-2600.0), false, false)),
            (None, Reason::Waiting)
        );
        assert_eq!(
            decide(&load, "auto", &mut m, seen(2, Some(-2600.0), false, false)),
            (None, Reason::Waiting)
        );
        assert_eq!(
            decide(&load, "auto", &mut m, seen(3, Some(-2600.0), false, false)),
            (Some(true), Reason::Surplus)
        );
        m.changed = seen(3, None, true, false).now;
        // Heating: the feed balances around zero, it stays on.
        assert_eq!(
            decide(&load, "auto", &mut m, seen(10, Some(-100.0), true, false)),
            (None, Reason::Surplus)
        );
        // A cloud: buying 1.5 kW, for long, after the minimum run.
        assert_eq!(
            decide(&load, "auto", &mut m, seen(14, Some(1500.0), true, false)),
            (None, Reason::Surplus)
        );
        assert_eq!(
            decide(&load, "auto", &mut m, seen(17, Some(1500.0), true, false)),
            (Some(false), Reason::Buying)
        );
        // 5 min counted at most between two readings: 5 + 4 + 3.
        assert_eq!(m.ran_ms, 12 * MINUTE_MS);
    }

    #[test]
    fn a_purchase_before_the_minimum_run_waits() {
        let load = heater();
        let mut m = Memory {
            changed: seen(0, None, true, false).now,
            ..Memory::default()
        };
        decide(&load, "auto", &mut m, seen(0, Some(2000.0), true, false));
        assert_eq!(
            decide(&load, "auto", &mut m, seen(4, Some(2000.0), true, false)),
            (None, Reason::Holding)
        );
        assert_eq!(
            decide(&load, "auto", &mut m, seen(10, Some(2000.0), true, false)),
            (Some(false), Reason::Buying)
        );
    }

    #[test]
    fn off_peak_tops_up_what_the_sun_did_not_give() {
        let load = heater();
        let mut m = Memory::default();
        assert_eq!(
            decide(&load, "auto", &mut m, seen(0, Some(300.0), false, true)),
            (Some(true), Reason::TopUp)
        );
        // Two hours of running fill the day's quota: then the usual rules.
        for minute in 1..=120 {
            decide(
                &load,
                "auto",
                &mut m,
                seen(minute, Some(2700.0), true, true),
            );
        }
        assert!(m.ran_ms >= 120 * MINUTE_MS);
        let (order, _) = decide(&load, "auto", &mut m, seen(130, Some(2700.0), true, true));
        assert_eq!(order, Some(false));
        // Off-peak ends: a new cycle starts.
        decide(&load, "auto", &mut m, seen(200, Some(300.0), false, false));
        assert_eq!(m.ran_ms, 0);
    }

    #[test]
    fn without_the_clamp_it_falls_back_to_off_peak() {
        let load = heater();
        let mut m = Memory::default();
        assert_eq!(
            decide(&load, "auto", &mut m, seen(0, None, false, false)),
            (Some(false), Reason::NoGrid)
        );
        assert_eq!(
            decide(&load, "auto", &mut m, seen(1, None, false, true)),
            (Some(true), Reason::NoGrid)
        );
    }

    #[test]
    fn the_family_mode_wins() {
        let load = heater();
        let mut m = Memory::default();
        assert_eq!(
            decide(&load, "marche", &mut m, seen(0, Some(3000.0), false, false)).0,
            Some(true)
        );
        assert_eq!(
            decide(&load, "arret", &mut m, seen(1, Some(-3000.0), true, true)).0,
            Some(false)
        );
        assert_eq!(
            decide(
                &load,
                "heures_creuses",
                &mut m,
                seen(2, Some(-3000.0), false, false)
            )
            .0,
            Some(false)
        );
        assert_eq!(
            decide(
                &load,
                "heures_creuses",
                &mut m,
                seen(3, Some(3000.0), false, true)
            )
            .0,
            Some(true)
        );
    }

    #[test]
    fn stretches_cross_midnight() {
        let s = Stretch::parse("22:07-06:07").unwrap();
        assert!(s.contains(23 * 60));
        assert!(s.contains(3 * 60));
        assert!(!s.contains(12 * 60));
        assert!(Stretch::parse("25:00-06:00").is_err());
        assert!(heater().check().is_ok());
    }
}
