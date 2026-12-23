//! ENGIE's answers decoded, pure (no I/O). Field names as the ENGIE Smart
//! app's API sends them (documented by aioengiebelgium's parsers); anything
//! missing or malformed is left out rather than guessed.

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::Value as Json;

fn text(v: &Json) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

fn number(v: &Json) -> Option<f64> {
    match v {
        Json::Number(n) => n.as_f64(),
        Json::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n: &f64| n.is_finite())
}

fn time(v: &Json) -> Option<Timestamp> {
    v.as_str()?.parse().ok()
}

fn date(v: &Json) -> Option<Date> {
    let s = v.as_str()?;
    s.get(..10)?.parse().ok()
}

fn items(v: &Json) -> impl Iterator<Item = &Json> {
    v.as_array().into_iter().flatten()
}

/// A contract of the account (`businessAgreement`): what prices and peaks
/// are asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agreement {
    pub number: String,
    pub address: Option<String>,
}

/// The customer account and its active contracts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Account {
    /// `customerAccountNumber`: what the vehicles and sessions are asked by.
    pub number: Option<String>,
    pub agreements: Vec<Agreement>,
}

/// `GET …/customer-account-relations`.
#[must_use]
pub fn account(json: &Json) -> Account {
    let mut account = Account::default();
    for relation in items(&json["items"]) {
        let ca = &relation["customerAccount"];
        let Some(number) = text(&ca["customerAccountNumber"]) else {
            continue;
        };
        account.number.get_or_insert(number);
        for ag in items(&ca["businessAgreements"]) {
            if ag["active"] != Json::Bool(true) {
                continue;
            }
            let Some(number) = text(&ag["businessAgreementNumber"]) else {
                continue;
            };
            account.agreements.push(Agreement {
                number,
                address: address(&ag["consumptionAddress"]),
            });
        }
    }
    account
}

fn address(a: &Json) -> Option<String> {
    let street = [&a["street"], &a["houseNumber"]]
        .into_iter()
        .filter_map(text)
        .collect::<Vec<_>>()
        .join(" ");
    let city = text(&a["city"]).or_else(|| text(&a["municipality"]));
    let parts: Vec<String> = [Some(street).filter(|s| !s.is_empty()), city]
        .into_iter()
        .flatten()
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// One price of a contract: which energy, which way, which time slot.
#[derive(Clone, Debug, PartialEq)]
pub struct Price {
    /// The point: `electricity_offtake_peak`, `gas_offtake`…
    pub key: String,
    /// € per kWh, VAT included.
    pub value: f64,
}

/// The slot's name in a point key: `S_TOU1_OFFTAKE_HIGH_LOAD_HOURS` → `peak`;
/// a single all-day price → empty. `None` for the blended `EN` code, which
/// Home Assistant leaves out too (it is not a price one pays).
fn slot(raw: &str) -> Option<String> {
    let upper = raw.to_ascii_uppercase();
    let rest = ["OFFTAKE_", "INJECTION_"]
        .iter()
        .find_map(|d| upper.find(d).map(|at| &upper[at + d.len()..]))
        .unwrap_or(&upper);
    Some(match rest {
        "EN" => return None,
        "HIGH_LOAD_HOURS" => "peak".to_owned(),
        "LOW_LOAD_HOURS" => "offpeak".to_owned(),
        "" | "TOTAL_HOURS" => String::new(),
        other => other.to_ascii_lowercase(),
    })
}

/// `GET …/supplier-energy-prices`, with what each EAN carries (`ELECTRICITY`,
/// `GAS`, from its service point): the prices of the period covering `today`.
#[must_use]
pub fn prices(json: &Json, today: Date, energy_of: impl Fn(&str) -> Option<String>) -> Vec<Price> {
    let mut out = Vec::new();
    for item in items(&json["items"]) {
        let ean = text(&item["ean"]).unwrap_or_default();
        let energy =
            energy_of(&ean).map_or_else(|| "electricity".to_owned(), |e| e.to_ascii_lowercase());
        let current = items(&item["prices"]).find(|p| {
            date(&p["from"]).is_none_or(|from| from <= today)
                && date(&p["to"]).is_none_or(|to| today <= to)
        });
        let Some(period) = current else { continue };
        let configs = &period["proportionalPriceConfigurations"];
        for direction in ["offtake", "injection"] {
            for s in items(&configs[direction]) {
                let Some(code) = text(&s["timeOfUseSlotCode"]) else {
                    continue;
                };
                let Some(slot) = slot(&code) else { continue };
                let Some(value) =
                    number(&s["priceValueInEuroPerKWH"]).or_else(|| number(&s["priceValue"]))
                else {
                    continue;
                };
                let key = if slot.is_empty() {
                    format!("{energy}_{direction}")
                } else {
                    format!("{energy}_{direction}_{slot}")
                };
                if !out.iter().any(|p: &Price| p.key == key) {
                    out.push(Price { key, value });
                }
            }
        }
    }
    out
}

/// `GET …/service-points/{ean}`: `ELECTRICITY` or `GAS`.
#[must_use]
pub fn division(json: &Json) -> Option<String> {
    text(&json["division"])
}

/// A quarter-hour peak of the capacity tariff.
#[derive(Clone, Debug, PartialEq)]
pub struct Peak {
    pub kw: f64,
    pub kwh: f64,
    pub start: Timestamp,
}

/// The month's peaks: the month's own (none yet on its first day), and the
/// day's highest so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Peaks {
    pub month: Option<Peak>,
    pub previous_month: Option<Peak>,
    pub today: Option<Peak>,
}

fn peak(v: &Json) -> Option<Peak> {
    Some(Peak {
        kw: number(&v["peakKW"])?,
        kwh: number(&v["peakKWh"]).unwrap_or(0.0),
        start: time(&v["start"])?,
    })
}

/// `GET …/energy-insights/peaks?year=&month=`; `today_start` is the start of
/// the day in the house's zone.
#[must_use]
pub fn peaks(json: &Json, today_start: Timestamp) -> Peaks {
    Peaks {
        month: peak(&json["peakOfTheMonth"]),
        previous_month: peak(&json["previousPeakOfTheMonth"]),
        today: items(&json["dailyPeaks"])
            .filter_map(peak)
            .filter(|p| p.start >= today_start)
            .max_by(|a, b| a.kw.total_cmp(&b.kw)),
    }
}

/// A vehicle linked to the account's smart charging.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vehicle {
    pub id: u64,
    pub name: String,
    pub model: Option<String>,
    pub brand: Option<String>,
    pub reachable: Option<bool>,
    /// `unplugged`, `plugged_in`, `charging`… (lowercase, as ENGIE says it).
    pub status: Option<String>,
    pub battery: Option<f64>,
    pub range_km: Option<f64>,
    pub power_kw: Option<f64>,
}

/// `GET …/customer-accounts/{can}/vehicles`: the active ones.
#[must_use]
pub fn vehicles(json: &Json) -> Vec<Vehicle> {
    items(&json["items"])
        .filter(|v| v["active"] != Json::Bool(false))
        .filter_map(|v| {
            let id = v["id"].as_u64()?;
            let state = &v["chargeState"];
            let brand = text(&v["brandName"]);
            let model = text(&v["modelName"]);
            let name = text(&v["displayName"])
                .or_else(|| {
                    Some(
                        [brand.clone(), model.clone()]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" "),
                    )
                    .filter(|n| !n.is_empty())
                })
                .unwrap_or_else(|| format!("{id}"));
            Some(Vehicle {
                id,
                name,
                model,
                brand,
                reachable: v["reachable"].as_bool(),
                status: text(&state["status"]).map(|s| s.to_ascii_lowercase()),
                battery: number(&state["batteryLevel"]),
                range_km: number(&state["range"]),
                power_kw: number(&state["chargePower"]),
            })
        })
        .collect()
}

/// The last charging session of a vehicle.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub kwh: Option<f64>,
    pub cost: Option<f64>,
    /// What smart charging earned on it, in €.
    pub reward: Option<f64>,
    pub status: Option<String>,
    /// `on_target`, `off_target`: whether the car was ready in time.
    pub outcome: Option<String>,
}

/// `GET …/vehicles/{id}/charging-sessions/latest`.
#[must_use]
pub fn session(json: &Json) -> Option<Session> {
    let s = json.get("session").filter(|s| s.is_object())?;
    Some(Session {
        kwh: number(&s["totalConsumptionKwh"]),
        cost: number(&s["cost"]),
        reward: number(&s["reward"]),
        status: text(&s["status"]).map(|v| v.to_ascii_lowercase()),
        outcome: text(&s["smartChargeOutcome"]["state"]).map(|v| v.to_ascii_lowercase()),
    })
}

/// What the current session aims for: when the car leaves, how full, and
/// whether it charges at once instead of at the cheapest hours.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub departure: Option<Timestamp>,
    pub target: Option<u8>,
    pub direct: Option<bool>,
}

/// `GET`/`PUT …/charging-sessions/latest/charge-settings`.
#[must_use]
pub fn settings(json: &Json) -> Settings {
    Settings {
        departure: time(&json["departureTimeOverride"]),
        target: json["targetBatteryLevel"]
            .as_u64()
            .and_then(|t| u8::try_from(t).ok())
            .filter(|t| *t <= 100),
        direct: json["direct"].as_bool(),
    }
}

/// The body of a `PUT …/latest/charge-settings`: all three, always.
#[must_use]
pub fn settings_body(departure: Timestamp, target: u8, direct: bool) -> Json {
    serde_json::json!({
        "departureTimeOverride": departure.strftime("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "targetBatteryLevel": target,
        "direct": direct,
    })
}

/// What smart charging earned for one vehicle over the sessions counted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rewards {
    pub total: f64,
    pub sessions: u64,
}

/// One page of `GET …/customer-accounts/{can}/charging-sessions`: the
/// rewards of each session started in `[start, end)` added to its vehicle's
/// (by name, lowercase: sessions carry no vehicle number), and the number
/// of pages. Counting by start, a session the API gives in two ranges is
/// counted once.
pub fn add_rewards(
    json: &Json,
    start: Option<Timestamp>,
    end: Option<Timestamp>,
    by_vehicle: &mut std::collections::HashMap<String, Rewards>,
) -> u64 {
    for s in items(&json["items"]) {
        let Some(name) = text(&s["vehicleName"]) else {
            continue;
        };
        let at = time(&s["start"]);
        let inside = at.is_some_and(|t| start.is_none_or(|s| t >= s) && end.is_none_or(|e| t < e));
        if !inside {
            continue;
        }
        let r = by_vehicle.entry(name.to_lowercase()).or_default();
        r.total += number(&s["reward"]).unwrap_or(0.0);
        r.sessions += 1;
    }
    json["page"]["totalPages"].as_u64().unwrap_or(1)
}

/// `GET …/rewards/customer/v1/customer-accounts/{can}/reward-balance-details`:
/// what the account's rewards add up to, not paid out yet, and from how much
/// ENGIE pays them out.
#[must_use]
pub fn reward_balance(json: &Json) -> (Option<f64>, Option<f64>) {
    (
        number(&json["openAmount"]),
        number(&json["payoutThreshold"]),
    )
}

/// The smart-charging settings of a vehicle (not of one session): the
/// departure of each weekday, the battery kept in reserve, whether smart
/// and solar charging are on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VehicleSettings {
    /// Monday first: `07:00`.
    pub departures: [Option<String>; 7],
    pub reserve: Option<f64>,
    pub target: Option<f64>,
    pub smart: Option<bool>,
    pub solar: Option<bool>,
}

pub const WEEKDAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

/// `GET …/ev/customer/v2/vehicles/{id}/charge-settings`.
#[must_use]
pub fn vehicle_settings(json: &Json) -> VehicleSettings {
    let days = &json["departureTimes"]["currentValue"];
    VehicleSettings {
        departures: WEEKDAYS.map(|d| {
            text(&days[d])
                .filter(|t| t.len() >= 5 && t.as_bytes()[2] == b':')
                .map(|t| t[..5].to_owned())
        }),
        reserve: number(&json["batteryReserve"]["currentValue"]),
        target: number(&json["targetBatteryLevel"]["currentValue"]),
        smart: json["smartChargingEnabled"].as_bool(),
        solar: json["solarChargingEnabled"].as_bool(),
    }
}

/// One month of charging, all vehicles of the account together.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChargingMonth {
    pub sessions: f64,
    pub kwh: f64,
    /// Charged at home under smart charging (the rest: public chargers).
    pub managed_kwh: f64,
    pub cost: f64,
    pub reward: f64,
}

/// `GET …/ev/customer/v1/customer-accounts/{can}/charging-sessions-summary`:
/// the month that starts on `first`.
#[must_use]
pub fn charging_month(json: &Json, first: Date) -> Option<ChargingMonth> {
    let m = items(&json["items"]).find(|i| date(&i["start"]) == Some(first))?;
    Some(ChargingMonth {
        sessions: number(&m["sessionCount"]).unwrap_or(0.0),
        kwh: number(&m["totalConsumptionKwh"]).unwrap_or(0.0),
        managed_kwh: number(&m["managedConsumptionKwh"]).unwrap_or(0.0),
        cost: number(&m["cost"]).unwrap_or(0.0),
        reward: number(&m["reward"]).unwrap_or(0.0),
    })
}

/// A happy hour: from, to.
pub type Window = (Timestamp, Timestamp);

/// `GET …/happy-hour-event`: today's and tomorrow's windows (an empty
/// answer: none announced).
#[must_use]
pub fn happy_hours(json: &Json) -> (Option<Window>, Option<Window>) {
    let window = |w: &Json| Some((time(&w["startTime"])?, time(&w["endTime"])?));
    (window(&json["today"]), window(&json["tomorrow"]))
}

/// `GET …/happy-hour-service`: whether the service runs (`ACTIVE`).
#[must_use]
pub fn happy_hour_active(json: &Json) -> Option<bool> {
    text(&json["status"]).map(|s| s.eq_ignore_ascii_case("ACTIVE"))
}

/// `GET …/happy-hour-eligibility`: whether it may be activated.
#[must_use]
pub fn happy_hour_eligible(json: &Json) -> Option<bool> {
    json["eligible"].as_bool()
}

/// This month's happy hours: what was used in them, how many there were,
/// what they earned.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HappyMonth {
    pub kwh: Option<f64>,
    pub hours: Option<f64>,
    pub reward: Option<f64>,
}

/// `GET …/month-report/{yyyy-mm}`.
#[must_use]
pub fn happy_month(json: &Json) -> HappyMonth {
    let h = &json["month"]["happyHour"];
    HappyMonth {
        kwh: number(&h["consumptionKWh"]),
        hours: number(&h["numberOfEligibleHappyHours"]),
        reward: number(&h["rewardEuros"]),
    }
}

/// What the home took, sent out and paid over some days.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub offtake_kwh: f64,
    pub injection_kwh: f64,
    pub gas_kwh: f64,
    pub cost: f64,
}

impl Usage {
    fn empty(item: &Json) -> bool {
        let mut u = Self::default();
        u.add(item);
        u == Self::default()
    }

    fn add(&mut self, item: &Json) {
        let e = &item["energy"];
        self.offtake_kwh += number(&e["electricity"]["offtake"]["kWhSum"]).unwrap_or(0.0);
        self.injection_kwh += number(&e["electricity"]["injection"]["kWhSum"]).unwrap_or(0.0);
        self.gas_kwh += number(&e["gas"]["kWh"]).unwrap_or(0.0);
        self.cost += number(&item["costs"]["gasAndElectricitySum"]).unwrap_or(0.0);
    }
}

/// `GET …/usage-details?granularity=DAILY`: the day `day` alone, and the
/// days from `first` on (the month). A day ENGIE has no data for yet is
/// not there: `None`.
#[must_use]
pub fn usage(json: &Json, day: Date, first: Date) -> (Option<Usage>, Usage) {
    let (mut one, mut month) = (None, Usage::default());
    for item in items(&json["items"]) {
        let Some(start) = date(&item["start"]) else {
            continue;
        };
        // A day ENGIE has only part of (the meter sends it later), or
        // nothing at all of yet: not that day's figures.
        let partial = item["partialData"] == Json::Bool(true);
        if start == day && !partial && !Usage::empty(item) {
            one.get_or_insert_with(Usage::default).add(item);
        }
        if start >= first {
            month.add(item);
        }
    }
    (one, month)
}

/// A day's solar surplus, as ENGIE forecasts it for the region: `high`,
/// `low`, `minimal`… (lowercase, without `_surplus`), and its strongest
/// stretch's start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Surplus {
    pub level: Option<String>,
    pub best: Option<Timestamp>,
}

/// `GET …/solar-surplus/{ean}/forecasts`: `day`'s forecast.
#[must_use]
pub fn surplus(json: &Json, day: Date) -> Option<Surplus> {
    let f = items(&json["forecasts"]).find(|f| date(&f["forecastDate"]) == Some(day))?;
    let level = text(&f["level"]).map(|l| {
        l.to_ascii_lowercase()
            .trim_end_matches("_surplus")
            .to_owned()
    });
    let known = level.as_deref().is_some_and(|l| l != "no_data");
    let best = items(&f["details"])
        .filter(|_| known)
        .filter_map(|d| Some((number(&d["value"])?, time(&d["startTime"])?)))
        .filter(|(v, _)| *v > 0.0)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, t)| t);
    Some(Surplus { level, best })
}

/// The electricity delivery point with its suffix (`…_ID1`), what the
/// forecasts are asked by: the first of the answer's items that has one.
#[must_use]
pub fn delivery_point(json: &Json) -> Option<String> {
    items(&json["items"]).find_map(|i| text(&i["eanWithSuffix"]))
}

/// One stretch of the supplier's tariff: from, to (minutes of the day; the
/// end `0` is midnight), and its period (`peak`, `offpeak`, `superoffpeak`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub from: u32,
    pub to: u32,
    pub period: String,
}

fn minutes(v: &Json) -> Option<u32> {
    let t = v.as_str()?;
    let h: u32 = t.get(..2)?.parse().ok()?;
    let m: u32 = t.get(3..5)?.parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn period(code: &str) -> Option<String> {
    let c = code.to_ascii_uppercase();
    let p = if c.ends_with("SUPEROFFPEAK") {
        "superoffpeak"
    } else if c.ends_with("OFFPEAK") {
        "offpeak"
    } else if c.ends_with("PEAK") {
        "peak"
    } else {
        return None;
    };
    Some(p.to_owned())
}

/// `GET …/tou-schedules`: the supplier's offtake stretches of each weekday
/// (Monday first) of the first meter.
#[must_use]
pub fn tariff_week(json: &Json) -> Option<[Vec<Slot>; 7]> {
    let s = json["items"][0]["gridMeterTimeOfUseSchedules"][0]["supplierSchedule"]["offtake"]
        .as_object()?;
    let day = |d: &str| -> Vec<Slot> {
        items(s.get(d).unwrap_or(&Json::Null))
            .filter_map(|slot| {
                Some(Slot {
                    from: minutes(&slot["startTime"])?,
                    to: minutes(&slot["endTime"])?,
                    period: period(slot["slotCode"].as_str()?)?,
                })
            })
            .collect()
    };
    let week = WEEKDAYS.map(day);
    week.iter().any(|d| !d.is_empty()).then_some(week)
}

/// The period at `minute` of a day's stretches, and the minute it ends
/// (`None`: it lasts the day).
#[must_use]
pub fn period_at(day: &[Slot], minute: u32) -> Option<(String, Option<u32>)> {
    day.iter().find_map(|s| {
        let to = if s.to == 0 { 1440 } else { s.to };
        let whole = s.from == 0 && to == 1440;
        (s.from <= minute && minute < to).then(|| (s.period.clone(), (!whole).then_some(to % 1440)))
    })
}

/// The meter's latest indexes (kWh; gas in its own unit): `offtake_peak`,
/// `injection_offpeak`, `gas`…
#[must_use]
pub fn indexes(json: &Json) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    for item in items(&json["items"]) {
        let division = text(&item["division"])
            .unwrap_or_default()
            .to_ascii_lowercase();
        for r in items(&item["registers"]) {
            if r["active"] == Json::Bool(false) {
                continue;
            }
            let Some(value) = number(&r["indexRead"]) else {
                continue;
            };
            let key = if division == "gas" {
                "gas".to_owned()
            } else {
                let direction = text(&r["direction"])
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let slot = match text(&r["registerType"]).unwrap_or_default().as_str() {
                    "HIGH_LOAD_HOURS" => "peak",
                    "LOW_LOAD_HOURS" => "offpeak",
                    "EXCLUSIVE_NIGHT" | "NIGHT" => "night",
                    _ => "total",
                };
                if direction.is_empty() {
                    continue;
                }
                format!("{direction}_{slot}")
            };
            if !out.iter().any(|(k, _)| *k == key) {
                out.push((key, value));
            }
        }
    }
    out
}

/// The day-ahead market's hourly prices (€/MWh), by the hour they start.
#[must_use]
pub fn epex(json: &Json) -> Vec<(Timestamp, f64)> {
    let mut v: Vec<(Timestamp, f64)> = items(&json["timeSeries"])
        .filter_map(|p| Some((time(&p["period"])?, number(&p["value"])?)))
        .collect();
    v.sort_by_key(|(t, _)| *t);
    v
}

/// What the account's rewards paid out: how many payouts, their sum, the
/// last one's amount and date. ENGIE's fields are not documented: the
/// amount is the first of `amount`, `payoutAmount`, `totalAmount`, `value`;
/// the date the first of `payoutDate`, `paymentDate`, `executionDate`,
/// `date`, `createdAt`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Payouts {
    pub count: usize,
    pub total: f64,
    pub last: Option<(f64, Option<Timestamp>)>,
}

/// `GET …/rewards/customer/v1/customer-accounts/{can}/payouts`.
#[must_use]
pub fn payouts(json: &Json) -> Payouts {
    let amount = |p: &Json| {
        ["amount", "payoutAmount", "totalAmount", "value"]
            .iter()
            .find_map(|k| number(&p[*k]).or_else(|| number(&p[*k]["value"])))
    };
    let when = |p: &Json| {
        [
            "payoutDate",
            "paymentDate",
            "executionDate",
            "date",
            "createdAt",
        ]
        .iter()
        .find_map(|k| {
            time(&p[*k]).or_else(|| {
                date(&p[*k])
                    .and_then(|d| d.to_zoned(jiff::tz::TimeZone::UTC).ok())
                    .map(|z| z.timestamp())
            })
        })
    };
    let mut out = Payouts::default();
    for p in items(&json["items"]) {
        let Some(a) = amount(p) else { continue };
        out.count += 1;
        out.total += a;
        let at = when(p);
        // The latest dated one; an undated one only when nothing else is.
        let later = out.last.as_ref().is_none_or(|(_, prev)| match (prev, at) {
            (Some(prev), Some(t)) => t > *prev,
            (None, Some(_)) => true,
            (_, None) => false,
        });
        if later {
            out.last = Some((a, at));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Json {
        let path = format!(
            "{}/../../integrations/engie/fixtures/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn the_reward_balance() {
        assert_eq!(
            reward_balance(&fixture("reward-balance")),
            (Some(4.24), Some(25.0))
        );
    }

    #[test]
    fn the_account_and_its_active_contracts() {
        let a = account(&fixture("customer-account-relations"));
        assert_eq!(a.number.as_deref(), Some("000000000001"));
        assert_eq!(
            a.agreements,
            [Agreement {
                number: "000000000002".into(),
                address: Some("Rue Exemple 1, Exempleville".into()),
            }]
        );
    }

    #[test]
    fn prices_of_the_current_period_by_slot() {
        let today: Date = "2026-11-11".parse().unwrap();
        let energy = |ean: &str| {
            Some(
                if ean.ends_with('9') {
                    "GAS"
                } else {
                    "ELECTRICITY"
                }
                .into(),
            )
        };
        let p = prices(&fixture("supplier-energy-prices"), today, energy);
        let get = |k: &str| p.iter().find(|p| p.key == k).map(|p| p.value);
        assert_eq!(get("electricity_offtake_peak"), Some(0.1452));
        assert_eq!(get("electricity_offtake_offpeak"), Some(0.1189));
        assert_eq!(get("electricity_injection_peak"), Some(0.0251));
        assert_eq!(get("gas_offtake"), Some(0.0613));
        assert_eq!(get("electricity_offtake_en"), None, "EN is left out");
        // October's period is over: its prices are not today's.
        assert!(p.iter().all(|p| (p.value - 0.99).abs() > 1e-9));
        assert_eq!(p.len(), 5);
    }

    #[test]
    fn slots_are_named_like_home_assistants() {
        assert_eq!(
            slot("S_TOU1_OFFTAKE_HIGH_LOAD_HOURS").as_deref(),
            Some("peak")
        );
        assert_eq!(slot("INJECTION_LOW_LOAD_HOURS").as_deref(), Some("offpeak"));
        assert_eq!(
            slot("OFFTAKE_SUPEROFFPEAK").as_deref(),
            Some("superoffpeak")
        );
        assert_eq!(slot("TOTAL_HOURS").as_deref(), Some(""));
        assert_eq!(slot("OFFTAKE_EN"), None);
    }

    #[test]
    // Read from the fixture's JSON as written: the same decimal, the same f64.
    #[allow(clippy::float_cmp)]
    fn the_months_peak_and_todays() {
        let today: Timestamp = "2026-11-10T23:00:00Z".parse().unwrap();
        let p = peaks(&fixture("peaks"), today);
        let month = p.month.unwrap();
        assert_eq!((month.kw, month.kwh), (4.23, 1.0575));
        assert_eq!(p.today.unwrap().kw, 2.1);
        assert_eq!(p.previous_month.unwrap().kw, 5.02);
        assert_eq!(peaks(&serde_json::json!({}), today), Peaks::default());
    }

    #[test]
    fn vehicles_sessions_and_settings() {
        let v = vehicles(&fixture("vehicles"));
        assert_eq!(v.len(), 1, "the inactive one is left out");
        let car = &v[0];
        assert_eq!((car.id, car.name.as_str()), (101, "Ma voiture"));
        assert_eq!(car.status.as_deref(), Some("plugged_in"));
        assert_eq!((car.battery, car.power_kw), (Some(62.0), Some(0.0)));

        let s = session(&fixture("latest-session")).unwrap();
        assert_eq!((s.kwh, s.reward), (Some(18.4), Some(0.87)));
        assert_eq!(s.outcome.as_deref(), Some("on_target"));
        assert_eq!(session(&serde_json::json!({})), None);

        let set = settings(&fixture("charge-settings"));
        assert_eq!((set.target, set.direct), (Some(80), Some(false)));
        let departure = set.departure.unwrap();
        assert_eq!(
            settings_body(departure, 90, true),
            serde_json::json!({
                "departureTimeOverride": "2026-11-12T06:30:00Z",
                "targetBatteryLevel": 90,
                "direct": true,
            })
        );
    }

    #[test]
    fn rewards_by_vehicle_this_month_and_before() {
        let month: Timestamp = "2026-10-31T23:00:00Z".parse().unwrap();
        let mut now = std::collections::HashMap::new();
        assert_eq!(
            add_rewards(&fixture("sessions"), Some(month), None, &mut now),
            2
        );
        let mine = now["ma voiture"];
        assert!((mine.total - 0.87).abs() < 1e-9);
        assert_eq!(mine.sessions, 1);
        let mut before = std::collections::HashMap::new();
        add_rewards(&fixture("sessions"), None, Some(month), &mut before);
        assert!((before["ma voiture"].total - 0.5).abs() < 1e-9);
        assert!(
            (before["autre voiture"].total - 4.0).abs() < 1e-9,
            "kept apart"
        );
        // The same page read for both ranges: each session counted once.
        let mut all = std::collections::HashMap::new();
        add_rewards(&fixture("sessions"), None, None, &mut all);
        assert_eq!(all["ma voiture"].sessions, 2);
    }
    #[test]
    fn a_vehicle_has_a_departure_per_weekday_and_its_switches() {
        let s = vehicle_settings(&serde_json::json!({
            "departureTimes": {"enable": "NATIVE", "currentValue": {
                "monday": "07:00", "tuesday": "07:30:00", "wednesday": "7h", "sunday": "09:15"}},
            "smartChargingEnabled": true,
            "batteryReserve": {"currentValue": 20},
            "targetBatteryLevel": {"currentValue": 80},
            "solarChargingEnabled": false
        }));
        assert_eq!(s.departures[0].as_deref(), Some("07:00"));
        assert_eq!(s.departures[1].as_deref(), Some("07:30"));
        assert_eq!(s.departures[2], None, "not a time");
        assert_eq!(s.departures[6].as_deref(), Some("09:15"));
        assert_eq!(
            (s.reserve, s.target, s.smart, s.solar),
            (Some(20.0), Some(80.0), Some(true), Some(false))
        );
    }

    #[test]
    fn the_month_of_charging_is_this_month_s_item() {
        let json = serde_json::json!({"items": [
            {"start": "2026-12-01T00:00:00+01:00", "sessionCount": 3, "totalConsumptionKwh": 40.5,
             "managedConsumptionKwh": 30.0, "cost": 6.1, "reward": 0.4},
            {"start": "2026-11-01T00:00:00+01:00", "sessionCount": 9}
        ]});
        let m = charging_month(&json, "2026-12-01".parse().unwrap()).unwrap();
        assert_eq!(
            (m.sessions, m.kwh, m.managed_kwh, m.cost, m.reward),
            (3.0, 40.5, 30.0, 6.1, 0.4)
        );
        assert!(charging_month(&json, "2026-10-01".parse().unwrap()).is_none());
    }

    #[test]
    fn happy_hours_their_service_and_their_month() {
        let (today, tomorrow) = happy_hours(&serde_json::json!({
            "today": {"startTime": "2026-07-30T14:00:00+02:00", "endTime": "2026-07-30T16:00:00+02:00"}
        }));
        assert_eq!(
            today.unwrap().0,
            "2026-07-30T12:00:00Z".parse::<Timestamp>().unwrap()
        );
        assert!(tomorrow.is_none());
        assert_eq!(happy_hours(&serde_json::json!({})), (None, None));
        assert_eq!(
            happy_hour_active(&serde_json::json!({"status": "ACTIVE"})),
            Some(true)
        );
        assert_eq!(
            happy_hour_active(&serde_json::json!({"status": "NOT_ACTIVATED"})),
            Some(false)
        );
        assert_eq!(
            happy_hour_eligible(&serde_json::json!({"eligible": false, "reasons": ["OTHER"]})),
            Some(false)
        );
        let m = happy_month(&serde_json::json!({"month": {"happyHour": {
            "consumptionKWh": 12.3, "numberOfEligibleHappyHours": 3, "rewardEuros": 4.5}}}));
        assert_eq!(
            (m.kwh, m.hours, m.reward),
            (Some(12.3), Some(3.0), Some(4.5))
        );
    }

    #[test]
    fn usage_is_yesterday_alone_and_the_month_s_days() {
        let day = |d: &str, off: f64, inj: f64, gas: f64, cost: f64| {
            serde_json::json!({
                "start": format!("{d}T00:00:00+01:00"),
                "energy": {"electricity": {"offtake": {"kWhSum": off}, "injection": {"kWhSum": inj}}, "gas": {"kWh": gas}},
                "costs": {"gasAndElectricitySum": cost}
            })
        };
        let json = serde_json::json!({"items": [
            day("2026-11-30", 9.0, 0.0, 30.0, 5.0),
            day("2026-12-01", 8.0, 1.0, 20.0, 4.0),
            day("2026-12-02", 7.0, 2.0, 10.0, 3.0)
        ]});
        let (one, month) = usage(
            &json,
            "2026-12-02".parse().unwrap(),
            "2026-12-01".parse().unwrap(),
        );
        let one = one.unwrap();
        assert_eq!(
            (one.offtake_kwh, one.injection_kwh, one.gas_kwh, one.cost),
            (7.0, 2.0, 10.0, 3.0)
        );
        assert_eq!(
            (
                month.offtake_kwh,
                month.injection_kwh,
                month.gas_kwh,
                month.cost
            ),
            (15.0, 3.0, 30.0, 7.0)
        );
        // A day ENGIE has only part of, or only zeros of: not that day's figures.
        let mut partial = day("2026-12-03", 1.0, 0.0, 0.0, 0.5);
        partial["partialData"] = Json::Bool(true);
        let odd = serde_json::json!({"items": [partial, day("2026-12-04", 0.0, 0.0, 0.0, 0.0)]});
        let first: Date = "2026-12-01".parse().unwrap();
        assert!(
            usage(&odd, "2026-12-03".parse().unwrap(), first)
                .0
                .is_none()
        );
        assert!(
            usage(&odd, "2026-12-04".parse().unwrap(), first)
                .0
                .is_none()
        );
        // No data for the day yet.
        assert!(
            usage(
                &json,
                "2026-12-03".parse().unwrap(),
                "2026-12-01".parse().unwrap()
            )
            .0
            .is_none()
        );
    }

    #[test]
    fn the_solar_surplus_of_a_day_and_its_best_stretch() {
        let json = serde_json::json!({"forecasts": [{"forecastDate": "2026-07-08", "level": "HIGH_SURPLUS", "details": [
            {"startTime": "2026-07-08T06:00:00+02:00", "value": 0.2},
            {"startTime": "2026-07-08T12:00:00+02:00", "value": 2.4},
            {"startTime": "2026-07-08T18:00:00+02:00", "value": 0.1}]}]});
        let s = surplus(&json, "2026-07-08".parse().unwrap()).unwrap();
        assert_eq!(s.level.as_deref(), Some("high"));
        assert_eq!(s.best, Some("2026-07-08T10:00:00Z".parse().unwrap()));
        assert!(surplus(&json, "2026-07-09".parse().unwrap()).is_none());
        let none = serde_json::json!({"forecasts": [{"forecastDate": "2026-12-23", "level": "NO_DATA", "details": [
            {"startTime": "2026-12-23T20:00:00+01:00", "value": 0.0}]}]});
        let s = surplus(&none, "2026-12-23".parse().unwrap()).unwrap();
        assert_eq!((s.level.as_deref(), s.best), (Some("no_data"), None));
        assert_eq!(
            delivery_point(
                &serde_json::json!({"items": [{"ean": "5414"}, {"eanWithSuffix": "5414_ID1"}]})
            )
            .as_deref(),
            Some("5414_ID1")
        );
    }

    #[test]
    fn the_tariff_period_now_and_when_it_ends() {
        let slot = |a: &str, b: &str, c: &str| serde_json::json!({"startTime": a, "endTime": b, "slotCode": c});
        let weekday = serde_json::json!([
            slot("00:00:00", "06:00:00", "S_TOU1_OFFTAKE_OFFPEAK"),
            slot("06:00:00", "21:00:00", "S_TOU1_OFFTAKE_PEAK"),
            slot("21:00:00", "00:00:00", "S_TOU1_OFFTAKE_OFFPEAK")
        ]);
        let json = serde_json::json!({"items": [{"gridMeterTimeOfUseSchedules": [{"supplierSchedule": {"offtake": {
            "monday": weekday, "sunday": [slot("00:00:00", "00:00:00", "S_TOU1_OFFTAKE_OFFPEAK")]}}}]}]});
        let week = tariff_week(&json).unwrap();
        assert_eq!(
            period_at(&week[0], 7 * 60),
            Some(("peak".into(), Some(21 * 60)))
        );
        assert_eq!(
            period_at(&week[0], 22 * 60),
            Some(("offpeak".into(), Some(0)))
        );
        assert_eq!(
            period_at(&week[0], 60),
            Some(("offpeak".into(), Some(6 * 60)))
        );
        assert_eq!(
            period_at(&week[6], 12 * 60),
            Some(("offpeak".into(), None)),
            "all day"
        );
        assert!(week[1].is_empty());
        assert!(tariff_week(&serde_json::json!({"items": []})).is_none());
    }

    #[test]
    fn the_meter_indexes_by_direction_and_period() {
        let reg = |v: f64, t: &str, d: &str| serde_json::json!({"indexRead": v, "registerType": t, "direction": d, "active": true});
        let json = serde_json::json!({"items": [
            {"division": "ELECTRICITY", "registers": [
                reg(1037.1, "HIGH_LOAD_HOURS", "OFFTAKE"), reg(2037.1, "LOW_LOAD_HOURS", "OFFTAKE"),
                reg(3037.1, "HIGH_LOAD_HOURS", "INJECTION"),
                {"indexRead": 1.0, "registerType": "HIGH_LOAD_HOURS", "direction": "OFFTAKE", "active": false}]},
            {"division": "GAS", "registers": [{"indexRead": 512.0, "registerType": "TOTAL_HOURS", "active": true}]}
        ]});
        assert_eq!(
            indexes(&json),
            vec![
                ("offtake_peak".into(), 1037.1),
                ("offtake_offpeak".into(), 2037.1),
                ("injection_peak".into(), 3037.1),
                ("gas".into(), 512.0),
            ]
        );
    }

    #[test]
    fn epex_prices_in_order_and_payouts_added_up() {
        let p = epex(&serde_json::json!({"timeSeries": [
            {"value": 106.2, "period": "2026-05-04T01:00:00+02:00"},
            {"value": -5.5, "period": "2026-05-04T00:00:00+02:00"}]}));
        assert_eq!(p.iter().map(|x| x.1).collect::<Vec<_>>(), vec![-5.5, 106.2]);
        assert_eq!(
            payouts(&serde_json::json!({"items": []})),
            Payouts::default()
        );
        let paid = payouts(&serde_json::json!({"items": [
            {"amount": 5.2, "payoutDate": "2026-03-01T10:00:00+01:00"},
            {"payoutAmount": {"value": 6.0}, "date": "2026-09-01"},
            {"note": "no amount"}]}));
        assert_eq!(paid.count, 2);
        assert!((paid.total - 11.2).abs() < 1e-9);
        assert_eq!(paid.last.map(|l| l.0), Some(6.0));
    }
}
