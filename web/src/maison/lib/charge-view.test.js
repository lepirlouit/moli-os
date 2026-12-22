import { test } from 'node:test';
import assert from 'node:assert/strict';
import { chargeView, isModulated, gauge, nudge, smartView, departureBounds, departureValue } from './charge-view.js';

const load = {
  id: 'charges:voiture',
  state: {
    mode: { value: 'auto' },
    reason: { value: 'surplus_solaire' },
    amps: { value: 6 },
    target_grid_w: { value: -75 },
    max_a: { value: 8 },
    drives: { value: 'tesla:1' },
  },
  points: [{ key: 'max_a', kind: { min: 1, max: 9, step: 1 } }],
};
const car = {
  id: 'tesla:1',
  online: true,
  state: {
    soc: { value: 62 },
    plugged_in: { value: true },
    charging: { value: true },
    charge_amps: { value: 6 },
    charge_power: { value: 1.4 },
  },
  points: [{ key: 'charge_amps', access: { read: true, write: true } }],
};

test('a modulated load shows its car next to its settings', () => {
  assert.equal(isModulated(load), true);
  assert.equal(isModulated({ state: { mode: { value: 'auto' } } }), false);
  const v = chargeView(load, { 'tesla:1': car });
  assert.equal(v.carId, 'tesla:1');
  assert.equal(v.soc, 62);
  assert.equal(v.amps, 6);
  assert.equal(v.max, 8);
  assert.equal(v.limit, 9);
  assert.equal(v.target, -75);
  assert.equal(v.writable, true);
  assert.equal(v.online, true);
});

test('a car that does not charge runs at nothing, whatever it is set to', () => {
  const idle = { ...car, state: { ...car.state, charging: { value: false } } };
  const v = chargeView(load, { 'tesla:1': idle });
  assert.equal(v.amps, 0);
  assert.equal(v.set, 6);
});

test('a car not yet known shows nothing rather than a guess', () => {
  const v = chargeView(load, {});
  assert.equal(v.soc, null);
  assert.equal(v.plugged, null);
  assert.equal(v.online, null);
  assert.equal(v.writable, false);
});

test('the gauge and the steppers stay within their bounds', () => {
  assert.equal(gauge(4.5, 9), 0.5);
  assert.equal(gauge(12, 9), 1);
  assert.equal(gauge(null, 9), 0);
  assert.equal(nudge(8, 1, { min: 1, max: 9, step: 1 }), 9);
  assert.equal(nudge(9, 1, { min: 1, max: 9, step: 1 }), 9);
  assert.equal(nudge(-75, 1, { min: -2000, max: 2000, step: 25 }), -50);
  assert.equal(nudge(null, -1, { min: -2000, max: 2000, step: 25 }), -25);
});

const smart = (id) => ({
  id,
  online: true,
  state: {
    departure: { value: '2026-12-23 07:00' },
    target_level: { value: 80 },
    direct: { value: false },
    charge_status: { value: 'plugged_in_charging' },
  },
  points: ['departure', 'target_level', 'direct'].map((key) => ({ key, access: { read: true, write: true } })),
});

test('the smart-charging service shows its departure, target and charge-now', () => {
  const s = smartView({ 'tesla:1': car, 'svc:v1': smart('svc:v1') });
  assert.equal(s.id, 'svc:v1');
  assert.equal(s.departure, '2026-12-23 07:00');
  assert.equal(s.input, '2026-12-23T07:00');
  assert.equal(s.target, 80);
  assert.equal(s.direct, false);
  // None, or two (which car would it plan?): nothing shown.
  assert.equal(smartView({ 'tesla:1': car }), null);
  assert.equal(smartView({ a: smart('a'), b: smart('b') }), null);
  // Read-only: not one to plan with.
  const ro = smart('svc:v1');
  ro.points = ro.points.map((p) => ({ ...p, access: { read: true, write: false } }));
  assert.equal(smartView({ x: ro }), null);
});

test('a departure is asked between now and seven days ahead', () => {
  const b = departureBounds(new Date(2026, 11, 22, 18, 30));
  assert.equal(b.min, '2026-12-22T18:30');
  assert.equal(b.max, '2026-12-29T18:29');
  assert.equal(departureValue('2026-12-27T07:00'), '2026-12-27 07:00');
  assert.equal(departureValue(''), '');
});
