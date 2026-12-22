/** What the « Recharge » card shows of a modulated driven load
 *  (`charges:<id>` with `max_a`) and of the device it drives (a car):
 *  plain values, no formatting, so it is tested without a browser. */

const num = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
const bool = (v) => (typeof v === 'boolean' ? v : null);

/** Whether a load is followed ampere by ampere (it carries `max_a`). */
export const isModulated = (load) => num(load?.state?.max_a?.value) != null;

/** The card's view of `load`, `devices` being the hub's devices by id. */
export function chargeView(load, devices) {
  const s = load?.state ?? {};
  const carId = typeof s.drives?.value === 'string' ? s.drives.value : '';
  const car = carId ? devices?.[carId] : undefined;
  const c = car?.state ?? {};
  const point = (car?.points ?? []).find((p) => p.key === 'charge_amps');
  // The line's limit: what `max_a` may be raised to.
  const spec = (load?.points ?? []).find((p) => p.key === 'max_a');
  const limit = num(spec?.kind?.max) ?? num(s.max_a?.value) ?? 0;
  const lowest = num(spec?.kind?.min) ?? 1;
  const charging = bool(c.charging?.value);
  return {
    carId,
    mode: typeof s.mode?.value === 'string' ? s.mode.value : 'auto',
    reason: typeof s.reason?.value === 'string' ? s.reason.value : '',
    wanted: num(s.amps?.value),
    target: num(s.target_grid_w?.value),
    max: num(s.max_a?.value),
    limit,
    lowest,
    soc: num(c.soc?.value),
    range: num(c.range?.value),
    plugged: bool(c.plugged_in?.value),
    charging,
    awake: bool(c.awake?.value),
    // A car that does not charge runs at nothing, whatever it is set to.
    amps: charging === false ? 0 : num(c.charge_amps?.value),
    set: num(c.charge_amps?.value),
    powerKw: num(c.charge_power?.value),
    online: car ? car.online !== false : null,
    writable: Boolean(point?.access?.write),
  };
}

/** Where `amps` sits on a gauge to `limit`, 0..1. */
export const gauge = (amps, limit) =>
  amps == null || !(limit > 0) ? 0 : Math.min(1, Math.max(0, amps / limit));

/** The next value of a setting moved by `delta` steps, within its bounds. */
export function nudge(value, delta, { min, max, step }) {
  const next = Math.round(((value ?? 0) + delta * step) / step) * step;
  return Math.min(max, Math.max(min, next));
}
