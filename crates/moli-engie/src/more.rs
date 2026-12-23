//! What the ENGIE Smart app shows besides prices, peaks and the current
//! session (as aioengiebelgium reads it):
//!
//! - **Contract**: happy hours (today's and tomorrow's, whether one runs
//!   now, the service switched on or off ✎, whether it may be, the month's
//!   report), what the home took, sent out and paid yesterday and this month,
//!   the region's solar surplus forecast of today and tomorrow, the
//!   supplier's tariff period now and until when, the meter's indexes.
//! - **Account**: the day-ahead market's prices (EPEX), the month's charging
//!   (all vehicles of the account), the rewards paid out.
//! - **Vehicle**: the departure of each weekday, the battery reserve, whether
//!   smart and solar charging are on.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use moli_core::{DeviceId, Kind, PointSpec, Unit, Value};
use moli_runtime::DriverCtx;

use super::{Api, Known, auth, encode, model, number, point, set_number, set_text, tolerate};
use crate::auth::Failure;

const EV1: &str = "/engie/ms/ev/customer/v1";
const EV2: &str = "/engie/ms/ev/customer/v2";
const INSIGHTS1: &str = "/engie/ms/energy-insights/customer/v1";
const INSIGHTS2: &str = "/engie/ms/energy-insights/customer/v2";
const AGREEMENTS: &str = "/engie/ms/business-agreements/customer/v1";
const BILLING: &str = "/engie/ms/billing/customer/v1";
const REWARDS: &str = "/engie/ms/rewards/customer/v1";
const EPEX: &str = "/engie/ms/pricing/v1/public/prices/epex";

/// What one contract's slow turn learned that the fast turn keeps using.
#[derive(Clone, Debug, Default)]
pub(crate) struct ContractState {
    pub tariff: Option<[Vec<model::Slot>; 7]>,
    pub happy: Vec<model::Window>,
    pub delivery_point: Option<String>,
}

fn tr(key: &str) -> String {
    moli_i18n::tr!(key)
}

fn text(key: &str, label: &str) -> PointSpec {
    point(key, &tr(label), Kind::Text, false, None)
}

fn binary(key: &str, label: &str, write: bool) -> PointSpec {
    point(key, &tr(label), Kind::Binary, write, None)
}

fn amount(key: &str, label: &str, unit: &str) -> PointSpec {
    point(key, &tr(label), number(), false, Some(unit))
}

fn percent(key: &str, label: &str) -> PointSpec {
    let mut p = point(key, &tr(label), number(), false, None);
    p.unit = Some(Unit::Percent);
    p
}

/// The contract's points besides its prices and peaks.
pub(crate) fn contract_points(index_keys: &[String]) -> Vec<PointSpec> {
    let mut points = vec![
        text("happy_hour_today", "pilotes.engie.hh_aujourdhui"),
        text("happy_hour_tomorrow", "pilotes.engie.hh_demain"),
        binary("happy_hour_now", "pilotes.engie.hh_maintenant", false),
        binary("happy_hours", "pilotes.engie.hh_service", true),
        binary("happy_hour_eligible", "pilotes.engie.hh_possible", false),
        amount("happy_hour_month_kwh", "pilotes.engie.hh_mois_kwh", "kWh"),
        amount(
            "happy_hour_month_count",
            "pilotes.engie.hh_mois_nombre",
            "h",
        ),
        amount("happy_hour_month_reward", "pilotes.engie.hh_mois_gain", "€"),
        amount("yesterday_offtake_kwh", "pilotes.engie.hier_preleve", "kWh"),
        amount(
            "yesterday_injection_kwh",
            "pilotes.engie.hier_injecte",
            "kWh",
        ),
        amount("yesterday_gas_kwh", "pilotes.engie.hier_gaz", "kWh"),
        amount("yesterday_cost", "pilotes.engie.hier_cout", "€"),
        amount("month_offtake_kwh", "pilotes.engie.mois_preleve", "kWh"),
        amount("month_injection_kwh", "pilotes.engie.mois_injecte", "kWh"),
        amount("month_gas_kwh", "pilotes.engie.mois_gaz", "kWh"),
        amount("month_cost", "pilotes.engie.mois_cout", "€"),
        text("solar_surplus_today", "pilotes.engie.surplus_aujourdhui"),
        text(
            "solar_surplus_today_best",
            "pilotes.engie.surplus_aujourdhui_meilleur",
        ),
        text("solar_surplus_tomorrow", "pilotes.engie.surplus_demain"),
        text(
            "solar_surplus_tomorrow_best",
            "pilotes.engie.surplus_demain_meilleur",
        ),
        text("tariff_period", "pilotes.engie.periode"),
        text("tariff_until", "pilotes.engie.periode_jusqua"),
    ];
    for key in index_keys {
        points.push(point(
            &format!("index_{key}"),
            &index_label(key),
            number(),
            false,
            Some(if key == "gas" { "m³" } else { "kWh" }),
        ));
    }
    points
}

fn index_label(key: &str) -> String {
    let word = |part: &str| match part {
        "offtake" => tr("pilotes.engie.prelevement"),
        "injection" => tr("pilotes.engie.injection"),
        "peak" => tr("pilotes.engie.heures_pleines"),
        "offpeak" => tr("pilotes.engie.heures_creuses"),
        "night" => tr("pilotes.engie.exclusif_nuit"),
        "total" => tr("pilotes.engie.total"),
        "gas" => tr("pilotes.engie.gaz"),
        other => other.to_owned(),
    };
    let what = key.split('_').map(word).collect::<Vec<_>>().join(" · ");
    moli_i18n::tr!("pilotes.engie.index", quoi = what)
}

/// The account's points besides its state and rewards balance.
pub(crate) fn account_points() -> Vec<PointSpec> {
    vec![
        amount("epex_now", "pilotes.engie.epex_maintenant", "€/MWh"),
        amount("epex_next", "pilotes.engie.epex_heure_suivante", "€/MWh"),
        amount("epex_min_today", "pilotes.engie.epex_min", "€/MWh"),
        text("epex_min_today_at", "pilotes.engie.epex_min_quand"),
        amount("epex_max_today", "pilotes.engie.epex_max", "€/MWh"),
        amount(
            "charging_month_sessions",
            "pilotes.engie.recharges_mois",
            "",
        ),
        amount(
            "charging_month_kwh",
            "pilotes.engie.recharges_mois_kwh",
            "kWh",
        ),
        amount(
            "charging_month_home_kwh",
            "pilotes.engie.recharges_mois_pilote",
            "kWh",
        ),
        amount(
            "charging_month_cost",
            "pilotes.engie.recharges_mois_cout",
            "€",
        ),
        amount(
            "charging_month_reward",
            "pilotes.engie.recharges_mois_gain",
            "€",
        ),
        amount("payouts_count", "pilotes.engie.versements", ""),
        amount("payouts_total", "pilotes.engie.versements_total", "€"),
        amount("payout_last", "pilotes.engie.versement_dernier", "€"),
        text("payout_last_at", "pilotes.engie.versement_dernier_quand"),
    ]
}

/// The vehicle's points besides its charge state and session.
pub(crate) fn vehicle_points() -> Vec<PointSpec> {
    let mut points: Vec<PointSpec> = model::WEEKDAYS
        .iter()
        .map(|d| {
            text(
                &format!("departure_{d}"),
                &format!("pilotes.engie.depart_{d}"),
            )
        })
        .collect();
    points.extend([
        percent("battery_reserve", "pilotes.engie.reserve"),
        binary(
            "smart_charging",
            "pilotes.engie.recharge_intelligente",
            false,
        ),
        binary("solar_charging", "pilotes.engie.recharge_solaire", false),
    ]);
    points
}

fn hm(tz: &TimeZone, t: Timestamp) -> String {
    t.to_zoned(tz.clone()).strftime("%H:%M").to_string()
}

fn window(tz: &TimeZone, w: Option<model::Window>) -> String {
    w.map_or_else(String::new, |(a, b)| format!("{}–{}", hm(tz, a), hm(tz, b)))
}

/// One contract, every slow turn: happy hours, usage, surplus forecast,
/// tariff, indexes. Returns the index keys the meter gave (the device's
/// points follow them).
#[allow(clippy::too_many_lines)] // one block per reading, in the app's order
pub(crate) async fn contract(
    ctx: &DriverCtx,
    tz: &TimeZone,
    api: &mut Api,
    known: &mut Known,
    ban: &str,
    id: &DeviceId,
    today: Date,
) -> Result<Option<Vec<String>>, Failure> {
    let b = encode::percent(ban);
    let mut state = known.contracts.get(ban).cloned().unwrap_or_default();

    let get = async |api: &mut Api, known: &mut Known, path: String| {
        let r = api.get(ctx, &path, auth::APP_AGENT).await;
        let r = tolerate(ctx, &mut known.last_error, r)?;
        if matches!(r, Some(None)) && known.told_missing.insert(reading(&path)) {
            // A 404: not offered to this account (said once, by its name).
            tracing::info!(instance = %ctx.instance(), reading = reading(&path), "engie: not offered to this account");
        }
        Ok::<_, Failure>(r.flatten())
    };

    // Happy hours.
    if let Some(j) = get(
        api,
        known,
        format!("{INSIGHTS1}/business-agreements/{b}/happy-hour-event"),
    )
    .await?
    {
        let (t, m) = model::happy_hours(&j);
        set_text(ctx, id, "happy_hour_today", &window(tz, t));
        set_text(ctx, id, "happy_hour_tomorrow", &window(tz, m));
        state.happy = [t, m].into_iter().flatten().collect();
    }
    if let Some(j) = get(
        api,
        known,
        format!("{AGREEMENTS}/business-agreements/{b}/happy-hour-service"),
    )
    .await?
        && let Some(on) = model::happy_hour_active(&j)
    {
        ctx.set_state(id, "happy_hours", Value::Bool(on));
    }
    if let Some(j) = get(
        api,
        known,
        format!("{AGREEMENTS}/business-agreements/{b}/happy-hour-eligibility"),
    )
    .await?
        && let Some(ok) = model::happy_hour_eligible(&j)
    {
        ctx.set_state(id, "happy_hour_eligible", Value::Bool(ok));
    }
    let month = format!("{:04}-{:02}", today.year(), today.month());
    if let Some(j) = get(
        api,
        known,
        format!("{INSIGHTS1}/business-agreements/{b}/month-report/{month}"),
    )
    .await?
    {
        let m = model::happy_month(&j);
        set_number(ctx, id, "happy_hour_month_kwh", m.kwh);
        set_number(ctx, id, "happy_hour_month_count", m.hours);
        set_number(ctx, id, "happy_hour_month_reward", m.reward);
    }

    // Yesterday and this month (ENGIE has a day once the meter sent it).
    let first = Date::new(today.year(), today.month(), 1).unwrap_or(today);
    let yesterday = today.yesterday().unwrap_or(today);
    let start = first.min(yesterday);
    let end = today.tomorrow().unwrap_or(today);
    if let Some(j) = get(
        api,
        known,
        format!("{INSIGHTS2}/business-agreements/{b}/usage-details?startDate={start}&endDate={end}&granularity=DAILY&includeSimulation=false"),
    )
    .await?
    {
        let (day, total) = model::usage(&j, yesterday, first);
        // Not known yet: nothing shown, rather than the day before's figures.
        let d = day.map(|d| [d.offtake_kwh, d.injection_kwh, d.gas_kwh, d.cost]);
        for (n, key) in [
            "yesterday_offtake_kwh",
            "yesterday_injection_kwh",
            "yesterday_gas_kwh",
            "yesterday_cost",
        ]
        .into_iter()
        .enumerate()
        {
            match d {
                Some(v) => set_number(ctx, id, key, Some(v[n])),
                None => ctx.set_state(id, key, Value::Null),
            }
        }
        set_number(ctx, id, "month_offtake_kwh", Some(total.offtake_kwh));
        set_number(ctx, id, "month_injection_kwh", Some(total.injection_kwh));
        set_number(ctx, id, "month_gas_kwh", Some(total.gas_kwh));
        set_number(ctx, id, "month_cost", Some(total.cost));
    }

    // The supplier's tariff (it also names the delivery point).
    if let Some(j) = get(
        api,
        known,
        format!("{BILLING}/business-agreements/{b}/tou-schedules"),
    )
    .await?
    {
        if let Some(week) = model::tariff_week(&j) {
            state.tariff = Some(week);
        }
        if let Some(dp) = model::delivery_point(&j) {
            state.delivery_point = Some(dp);
        }
    }

    // The region's solar surplus.
    if let Some(dp) = state.delivery_point.as_deref().map(encode::percent)
        && let Some(j) = get(
            api,
            known,
            format!("{INSIGHTS1}/business-agreements/{b}/solar-surplus/{dp}/forecasts"),
        )
        .await?
    {
        for (day, key) in [
            (today, "today"),
            (today.tomorrow().unwrap_or(today), "tomorrow"),
        ] {
            let s = model::surplus(&j, day).unwrap_or_default();
            set_text(
                ctx,
                id,
                &format!("solar_surplus_{key}"),
                s.level.as_deref().unwrap_or(""),
            );
            set_text(
                ctx,
                id,
                &format!("solar_surplus_{key}_best"),
                &s.best.map(|t| hm(tz, t)).unwrap_or_default(),
            );
        }
    }

    // The meter's indexes.
    let mut keys = None;
    if let Some(j) = get(
        api,
        known,
        format!("{INSIGHTS1}/business-agreements/{b}/meter-reads?latest=true"),
    )
    .await?
    {
        let found = model::indexes(&j);
        keys = Some(found.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>());
        known.indexes.insert(ban.to_owned(), found);
    }
    known.contracts.insert(ban.to_owned(), state);
    Ok(keys)
}

/// A reading's name in a log: its path's last segment without a digit
/// (never an account number).
fn reading(path: &str) -> String {
    path.split('?')
        .next()
        .unwrap_or_default()
        .split('/')
        .rfind(|s| !s.is_empty() && !s.chars().any(|c| c.is_ascii_digit()))
        .unwrap_or("?")
        .to_owned()
}

/// The indexes last read, once the device has their points.
pub(crate) fn publish_indexes(ctx: &DriverCtx, known: &Known, ban: &str, id: &DeviceId) {
    for (key, value) in known.indexes.get(ban).into_iter().flatten() {
        set_number(ctx, id, &format!("index_{key}"), Some(*value));
    }
}

/// Every fast turn: the tariff period now, and whether a happy hour runs.
pub(crate) fn now(ctx: &DriverCtx, tz: &TimeZone, known: &Known) {
    let now = Timestamp::now();
    let zoned = now.to_zoned(tz.clone());
    let weekday = usize::from(zoned.weekday().to_monday_zero_offset().unsigned_abs());
    let minute =
        u32::from(zoned.hour().unsigned_abs()) * 60 + u32::from(zoned.minute().unsigned_abs());
    for (ban, state) in &known.contracts {
        let id = ctx.device_id(&format!("contract-{ban}"));
        if let Some((period, until)) = state
            .tariff
            .as_ref()
            .and_then(|w| model::period_at(&w[weekday % 7], minute))
        {
            set_text(ctx, &id, "tariff_period", &period);
            let until = until.map_or_else(String::new, |m| format!("{:02}:{:02}", m / 60, m % 60));
            set_text(ctx, &id, "tariff_until", &until);
        }
        let running = state.happy.iter().any(|(a, b)| *a <= now && now < *b);
        ctx.set_state(&id, "happy_hour_now", Value::Bool(running));
    }
}

/// The account's and the vehicles' readings of a slow turn, then the
/// figures of now.
pub(crate) async fn rest(
    ctx: &DriverCtx,
    tz: &TimeZone,
    api: &mut Api,
    known: &mut Known,
    today: Date,
) -> Result<(), Failure> {
    account(ctx, tz, api, known, today).await?;
    for (v, id) in known.vehicles.clone() {
        vehicle(ctx, api, known, v, &id).await?;
    }
    now(ctx, tz, known);
    Ok(())
}

/// The account, every slow turn: EPEX, the month's charging, the payouts.
pub(crate) async fn account(
    ctx: &DriverCtx,
    tz: &TimeZone,
    api: &mut Api,
    known: &mut Known,
    today: Date,
) -> Result<(), Failure> {
    let account = ctx.device_id("account");
    // EPEX: today and tomorrow (tomorrow's come out in the early afternoon).
    let (Ok(from), Ok(to)) = (
        today.to_zoned(tz.clone()).map(|z| z.timestamp()),
        today
            .tomorrow()
            .and_then(jiff::civil::Date::tomorrow)
            .unwrap_or(today)
            .to_zoned(tz.clone())
            .map(|z| z.timestamp()),
    ) else {
        return Ok(());
    };
    let iso = |t: Timestamp| t.strftime("%Y-%m-%dT%H:%M:%S.000Z").to_string();
    let path = format!(
        "{EPEX}?from={}&to={}&granularity=HOURLY",
        iso(from),
        iso(to)
    );
    let r = api.get(ctx, &path, super::BROWSER_AGENT).await;
    if let Some(j) = tolerate(ctx, &mut known.last_error, r)?.flatten() {
        known.epex = model::epex(&j);
    }
    epex_now(ctx, tz, known, &account);

    let Some(can) = known.can.as_deref().map(encode::percent) else {
        return Ok(());
    };
    let first = Date::new(today.year(), today.month(), 1).unwrap_or(today);
    let end = today.tomorrow().unwrap_or(today);
    let path = format!(
        "{EV1}/customer-accounts/{can}/charging-sessions-summary?granularity=MONTHLY&startDate={first}&endDate={end}"
    );
    let r = api.get(ctx, &path, auth::APP_AGENT).await;
    if let Some(j) = tolerate(ctx, &mut known.last_error, r)?.flatten() {
        let m = model::charging_month(&j, first).unwrap_or_default();
        set_number(ctx, &account, "charging_month_sessions", Some(m.sessions));
        set_number(ctx, &account, "charging_month_kwh", Some(m.kwh));
        set_number(
            ctx,
            &account,
            "charging_month_home_kwh",
            Some(m.managed_kwh),
        );
        set_number(ctx, &account, "charging_month_cost", Some(m.cost));
        set_number(ctx, &account, "charging_month_reward", Some(m.reward));
    }
    let path = format!("{REWARDS}/customer-accounts/{can}/payouts");
    let r = api.get(ctx, &path, auth::APP_AGENT).await;
    if let Some(j) = tolerate(ctx, &mut known.last_error, r)?.flatten() {
        let p = model::payouts(&j);
        if p.count == 0 && !super::items_empty(&j) && !known.told_payouts {
            // Payouts ENGIE describes otherwise: their shape, once.
            tracing::info!(instance = %ctx.instance(), shape = %super::shape(&j["items"][0]), "engie: payouts not understood");
            known.told_payouts = true;
        }
        #[allow(clippy::cast_precision_loss)]
        set_number(ctx, &account, "payouts_count", Some(p.count as f64));
        set_number(ctx, &account, "payouts_total", Some(p.total));
        if let Some((a, at)) = p.last {
            set_number(ctx, &account, "payout_last", Some(a));
            if let Some(at) = at {
                set_text(
                    ctx,
                    &account,
                    "payout_last_at",
                    super::local(tz, at).get(..10).unwrap_or_default(),
                );
            }
        }
    }
    Ok(())
}

/// The market's price now and next hour, today's lowest (and when) and
/// highest, from the prices last read.
pub(crate) fn epex_now(ctx: &DriverCtx, tz: &TimeZone, known: &Known, account: &DeviceId) {
    let now = Timestamp::now();
    let at = |t: Timestamp| {
        known
            .epex
            .iter()
            .rev()
            .find(|(start, _)| *start <= t)
            .filter(|(start, _)| t.duration_since(*start).as_secs() < 3600)
            .map(|(_, v)| *v)
    };
    set_number(ctx, account, "epex_now", at(now));
    set_number(
        ctx,
        account,
        "epex_next",
        at(now + jiff::SignedDuration::from_hours(1)),
    );
    let today = now.to_zoned(tz.clone()).date();
    let day: Vec<&(Timestamp, f64)> = known
        .epex
        .iter()
        .filter(|(t, _)| t.to_zoned(tz.clone()).date() == today)
        .collect();
    if let Some((t, v)) = day.iter().min_by(|a, b| a.1.total_cmp(&b.1)) {
        set_number(ctx, account, "epex_min_today", Some(*v));
        set_text(ctx, account, "epex_min_today_at", &hm(tz, *t));
    }
    if let Some((_, v)) = day.iter().max_by(|a, b| a.1.total_cmp(&b.1)) {
        set_number(ctx, account, "epex_max_today", Some(*v));
    }
}

/// A vehicle, every slow turn: its weekly settings.
pub(crate) async fn vehicle(
    ctx: &DriverCtx,
    api: &mut Api,
    known: &mut Known,
    vehicle: u64,
    id: &DeviceId,
) -> Result<(), Failure> {
    let path = format!("{EV2}/vehicles/{vehicle}/charge-settings");
    let r = api.get(ctx, &path, auth::APP_AGENT).await;
    let Some(j) = tolerate(ctx, &mut known.last_error, r)?.flatten() else {
        return Ok(());
    };
    let s = model::vehicle_settings(&j);
    for (day, at) in model::WEEKDAYS.iter().zip(&s.departures) {
        if let Some(at) = at {
            set_text(ctx, id, &format!("departure_{day}"), at);
        }
    }
    set_number(ctx, id, "battery_reserve", s.reserve);
    if let Some(b) = s.smart {
        ctx.set_state(id, "smart_charging", Value::Bool(b));
    }
    if let Some(b) = s.solar {
        ctx.set_state(id, "solar_charging", Value::Bool(b));
    }
    Ok(())
}

/// `happy_hours` ✎ on a contract: the service switched on (`_activate`) or
/// off (`DELETE`). ENGIE's answer to an activation may be unreadable while
/// it worked: the status is read again either way.
pub(crate) async fn happy_hours(
    ctx: &DriverCtx,
    api: &mut Api,
    ban: &str,
    id: &DeviceId,
    on: bool,
) -> Result<Result<(), String>, Failure> {
    let b = encode::percent(ban);
    let service = format!("{AGREEMENTS}/business-agreements/{b}/happy-hour-service");
    let sent = if on {
        api.call(
            ctx,
            &http::Method::POST,
            &format!("{service}/_activate"),
            auth::APP_AGENT,
            None,
        )
        .await
    } else {
        api.call(ctx, &http::Method::DELETE, &service, auth::APP_AGENT, None)
            .await
    };
    let failed = match sent {
        Err(Failure::Refused) => return Err(Failure::Refused),
        Err(Failure::Other(e)) => Some(format!("{e:#}")),
        Ok(_) => None,
    };
    let status = api.get(ctx, &service, auth::APP_AGENT).await?;
    let now = status.as_ref().and_then(model::happy_hour_active);
    if let Some(n) = now {
        ctx.set_state(id, "happy_hours", Value::Bool(n));
    }
    Ok(match (now, failed) {
        (Some(n), _) if n == on => Ok(()),
        (_, Some(why)) => Err(why),
        _ => Err(moli_i18n::tr!("pilotes.engie.hh_refuse")),
    })
}

/// The device of the contract `id` is for, if it is one: its agreement.
pub(crate) fn contract_of<'a>(known: &'a Known, ctx: &DriverCtx, id: &DeviceId) -> Option<&'a str> {
    known
        .agreements
        .iter()
        .find(|a| ctx.device_id(&format!("contract-{}", a.number)) == *id)
        .map(|a| a.number.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_is_named_without_its_numbers() {
        assert_eq!(
            reading("/engie/ms/x/v1/business-agreements/0022/happy-hour-event"),
            "happy-hour-event"
        );
        assert_eq!(
            reading("/engie/ms/x/v1/business-agreements/0022/month-report/2026-12"),
            "month-report"
        );
        assert_eq!(
            reading("/engie/ms/x/v2/business-agreements/0022/usage-details?startDate=2026-12-01"),
            "usage-details"
        );
        assert_eq!(
            reading("/engie/ms/x/v1/business-agreements/0022/solar-surplus/5414_ID1/forecasts"),
            "forecasts"
        );
    }
}
