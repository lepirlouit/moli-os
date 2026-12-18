// The rain radar of Buienradar (home.json `outdoor.radar`): which picture to
// ask, the hour of each of its frames, where the house is on it.

const AHEAD = 13;
const BEFORE = 2;
/** Minutes from one frame to the next. */
export const STEP = 10;

/** The maps offered: their picture, its size, and what it shows (degrees),
 *  read off the coast and the borders. */
const MAPS = {
  be: { name: 'RadarMapRainBE', width: 550, height: 512, west: 1.03, east: 6.91, north: 52.46, south: 49.04 },
};

export const radarMap = (id) => (Object.hasOwn(MAPS, id ?? '') ? MAPS[id] : null);

export const radarUrl = (m) =>
  `https://image.buienradar.nl/2.0/image/animation/${m.name}?width=${m.width}&height=${m.height}&history=${BEFORE}&forecast=${AHEAD}&skip=1&renderBackground=True&renderBranding=False&renderText=False`;

/** When each frame is for (ms): the address the answer really came from
 *  names the radar's latest picture, in UTC. */
export function frameTimes(url, count) {
  const m = /\/(\d{4})(\d\d)(\d\d)(\d\d)(\d\d)__/.exec(url ?? '');
  if (!m) return null;
  const now = Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5]);
  return Array.from({ length: count }, (_, i) => now + (i - BEFORE + 1) * STEP * 60_000);
}

const north = (lat) => Math.log(Math.tan(Math.PI / 4 + (lat * Math.PI) / 360));

/** A place on the picture, in fractions; `null` outside it. */
export function placeOn(m, lat, lon) {
  const x = (lon - m.west) / (m.east - m.west);
  const y = (north(m.north) - north(lat)) / (north(m.north) - north(m.south));
  return x >= 0 && x <= 1 && y >= 0 && y <= 1 ? [x, y] : null;
}

/** The frame closest to a moment. */
export const frameAt = (times, at) => times.reduce((best, v, i) => (Math.abs(v - at) < Math.abs(times[best] - at) ? i : best), 0);

/** The rain to come at a place, by quarter of an hour over eight hours. The
 *  place is rounded (0.05°, some 5 km): the house is nobody's business. */
export function rainUrl(lat, lon) {
  const near = (v) => (Math.round(v * 20) / 20).toFixed(2);
  return `https://graphdata.buienradar.nl/3.0/forecast/geo/Rain8Hour?lat=${near(lat)}&lon=${near(lon)}`;
}

/** Its rows, `{ at, mm, level }`: `level` from 0 (dry) to 1 (pouring). */
export function rainRows(answer) {
  const rows = (Array.isArray(answer?.forecasts) ? answer.forecasts : []).map((f) => ({
    at: Date.parse(`${f.utcDateTime}Z`),
    mm: Number(f.dataValue) || 0,
    level: Math.min(1, Math.max(0, (Number(f.percentageValue) || 0) / 100)),
  }));
  return rows.length > 1 && rows.every((r) => Number.isFinite(r.at)) ? rows : null;
}

/** What to say of them: dry all along (`dry`), rain from an hour on
 *  (`from`, how hard at its worst: `light`, `medium`, `heavy`), or rain now
 *  and until when (`until`, null when it does not stop). */
export function rainWords(rows) {
  const wet = (r) => r.level > 0;
  const start = rows.findIndex(wet);
  if (start < 0) return { kind: 'dry' };
  const after = rows.slice(start);
  const stop = after.findIndex((r) => !wet(r));
  const worst = Math.max(...after.slice(0, stop < 0 ? undefined : stop).map((r) => r.level));
  const force = worst < 0.4 ? 'light' : worst < 0.65 ? 'medium' : 'heavy';
  if (start === 0) return { kind: 'now', force, until: stop < 0 ? null : after[stop].at };
  return { kind: 'from', force, at: rows[start].at };
}
