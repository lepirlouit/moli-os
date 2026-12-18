import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readGif } from './gif.js';
import { frameAt, frameTimes, placeOn, radarMap, radarUrl, rainRows, rainUrl, rainWords } from './radar.js';

// Two frames of 2 × 2: red, blue / blue, red; then one green pixel over it,
// its other colour left see-through.
const GIF = [
  ...Buffer.from('GIF89a'), 2, 0, 2, 0, 0x81, 0, 0, 255, 0, 0, 0, 0, 255, 0, 255, 0, 0, 0, 0,
  0x2c, 0, 0, 0, 0, 2, 0, 2, 0, 0, 2, 3, 0x44, 0x02, 0x05, 0,
  0x21, 0xf9, 4, 1, 0, 0, 3, 0, 0x2c, 1, 0, 1, 0, 1, 0, 1, 0, 0, 2, 2, 0x54, 0x01, 0,
  0x3b,
];
const pixels = (f) => Array.from({ length: f.length / 4 }, (_, i) => [...f.slice(i * 4, i * 4 + 3)].join());

test('a GIF comes apart, each frame over the one before', () => {
  const g = readGif(new Uint8Array(GIF).buffer);
  assert.deepEqual([g.width, g.height, g.frames.length], [2, 2, 2]);
  const [R, B, G] = ['255,0,0', '0,0,255', '0,255,0'];
  assert.deepEqual(pixels(g.frames[0]), [R, B, B, R]);
  assert.deepEqual(pixels(g.frames[1]), [R, B, B, G]);
});

test('what is not a GIF is refused', () => {
  assert.throws(() => readGif(new TextEncoder().encode('<html>not a picture</html>').buffer));
  assert.throws(() => readGif(new Uint8Array(GIF.slice(0, 20)).buffer));
});

test('the frames say their hour, from the address they came from', () => {
  const times = frameTimes('https://x/Animation/202612181310__550x512_run202612181305.gif', 3);
  assert.deepEqual(times.map((v) => new Date(v).toISOString().slice(11, 16)), ['13:00', '13:10', '13:20']);
  assert.equal(frameTimes('https://x/nothing.gif', 3), null);
  assert.equal(frameAt(times, Date.UTC(2026, 11, 18, 13, 12)), 1);
});

test('a place falls where the map has it', () => {
  const be = radarMap('be');
  const [x, y] = placeOn(be, 50.85, 4.35);
  assert.ok(Math.abs(x - 0.56) < 0.01 && Math.abs(y - 0.485) < 0.015, `${x} ${y}`);
  assert.equal(placeOn(be, 45, 4), null);
  assert.equal(radarMap('nowhere'), null);
  assert.match(radarUrl(be), /^https:\/\/image\.buienradar\.nl\//);
});

const quarter = (levels) => ({ forecasts: levels.map((percentageValue, i) => ({ utcDateTime: new Date(Date.UTC(2026, 11, 18, 13, i * 15)).toISOString().slice(0, 19), dataValue: percentageValue / 10, percentageValue })) });
const hour = (ts) => new Date(ts).toISOString().slice(11, 16);

test('the rain to come is said in one sentence', () => {
  assert.deepEqual(rainWords(rainRows(quarter([0, 0, 0]))), { kind: 'dry' });
  const from = rainWords(rainRows(quarter([0, 0, 10, 50, 0, 90])));
  assert.deepEqual([from.kind, from.force, hour(from.at)], ['from', 'medium', '13:30'], 'the first shower, not a later one');
  const now = rainWords(rainRows(quarter([20, 20, 0, 0])));
  assert.deepEqual([now.kind, now.force, hour(now.until)], ['now', 'light', '13:30']);
  assert.equal(rainWords(rainRows(quarter([70, 80]))).until, null);
});

test('an answer that is not one gives nothing; the house is only named roughly', () => {
  for (const bad of [null, {}, { forecasts: [] }, { forecasts: [{ utcDateTime: 'x' }, {}] }]) assert.equal(rainRows(bad), null);
  assert.match(rainUrl(50.8512, 4.3478), /lat=50\.85&lon=4\.35$/);
  assert.equal(rainUrl(50.84, 4.36), rainUrl(50.86, 4.34));
});
