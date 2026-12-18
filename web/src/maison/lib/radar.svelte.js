// The radar's frames, read once for every place that shows them, again
// every five minutes while the page is seen.
import { readGif } from './gif.js';
import { frameTimes, radarMap, radarUrl, rainRows, rainUrl } from './radar.js';

const EVERY = 5 * 60_000;

/** `pictures`: one ImageData a frame; `times`: what each is for. */
let current = $state.raw(null);
let failed = $state(false);
export const radarNow = () => current;
export const radarFailed = () => failed;

let watchers = 0;
let timer = null;
let read = 0;

async function load(id) {
  const m = radarMap(id);
  if (!m || document.hidden || Date.now() - read < EVERY) return;
  read = Date.now();
  try {
    const res = await fetch(radarUrl(m), { referrerPolicy: 'no-referrer', credentials: 'omit' });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const { width, height, frames } = readGif(await res.arrayBuffer());
    const times = frameTimes(res.url, frames.length);
    if (!times) throw new Error('no time');
    current = { width, height, times, pictures: frames.map((f) => new ImageData(f, width, height)) };
    failed = false;
  } catch {
    // The last frames stay until they are too old to mean anything.
    if (!current || current.times.at(-1) < Date.now()) {
      current = null;
      failed = true;
    }
    read = Date.now() - EVERY + 60_000;
  }
}

export function watchRadar(id) {
  const look = () => load(id);
  look();
  watchers += 1;
  timer ??= setInterval(look, 30_000);
  document.addEventListener('visibilitychange', look);
  return () => {
    document.removeEventListener('visibilitychange', look);
    watchers -= 1;
    if (!watchers) {
      clearInterval(timer);
      timer = null;
    }
  };
}

// ---- the rain to come at the house ----
let rows = $state.raw(null);
export const rainNow = () => rows;
let asked = { url: null, at: 0 };

/** Keeps the eight hours to come fresh for a place while a page shows them. */
export function watchRain(lat, lon) {
  const url = rainUrl(lat, lon);
  const look = async () => {
    if (document.hidden || (asked.url === url && Date.now() - asked.at < EVERY)) return;
    asked = { url, at: Date.now() };
    try {
      const res = await fetch(url, { referrerPolicy: 'no-referrer', credentials: 'omit' });
      const got = res.ok ? rainRows(await res.json()) : null;
      if (!got) throw new Error('no rain');
      rows = got;
    } catch {
      if (rows && rows.at(-1).at < Date.now()) rows = null;
      asked.at = Date.now() - EVERY + 60_000;
    }
  };
  look();
  const again = setInterval(look, 30_000);
  document.addEventListener('visibilitychange', look);
  return () => {
    clearInterval(again);
    document.removeEventListener('visibilitychange', look);
  };
}
