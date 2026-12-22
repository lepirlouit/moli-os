import { test } from 'node:test';
import assert from 'node:assert/strict';
import { chargeView, isModulated, gauge, nudge } from './charge-view.js';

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
