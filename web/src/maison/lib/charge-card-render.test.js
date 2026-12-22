import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

let vite, render, Card, home, words;
const storage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
const document = Object.getOwnPropertyDescriptor(globalThis, 'document');

before(async () => {
  delete globalThis.localStorage;
  globalThis.document = { querySelector: () => null, documentElement: {} };
  vite = await createServer({
    root: fileURLToPath(new URL('../../../', import.meta.url)),
    server: { middlewareMode: true, watch: null, hmr: false }, logLevel: 'error',
  });
  ({ render } = await vite.ssrLoadModule('svelte/server'));
  words = await vite.ssrLoadModule('/src/lib/i18n.svelte.js');
  home = await vite.ssrLoadModule('/src/maison/lib/home.svelte.js');
  Card = (await vite.ssrLoadModule('/src/maison/ui/solar/ChargeCard.svelte')).default;
  await words.setLanguage('fr');
});

after(async () => {
  await vite?.close();
  delete globalThis.document;
  if (document) Object.defineProperty(globalThis, 'document', document);
  if (storage) Object.defineProperty(globalThis, 'localStorage', storage);
});

const st = (o) => Object.fromEntries(Object.entries(o).map(([k, value]) => [k, { value, ts: 1 }]));
const load = {
  id: 'charges:voiture', instance: 'charges', native_name: 'Synthetic car load', label: {}, online: true,
  points: [{ key: 'max_a', kind: { type: 'numeric', min: 1, max: 9, step: 1 }, access: { read: true, write: true } }],
  state: st({ mode: 'auto', reason: 'surplus_solaire', amps: 7, target_grid_w: -75, max_a: 8, drives: 'synthetic:car' }),
};
const car = {
  id: 'synthetic:car', instance: 'synthetic', native_name: 'Synthetic car', label: {}, online: true,
  points: [{ key: 'charge_amps', kind: { type: 'numeric' }, access: { read: true, write: true } }],
  state: st({ soc: 62, range: 280, plugged_in: true, charging: true, charge_amps: 6, charge_power: 1.4, awake: true }),
};
const text = (html) => html.replace(/<!--[\s\S]*?-->/g, '').replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ').trim();

test('the card shows the car, what Moli does, the modes and the two settings', () => {
  home.hub.devices = { [car.id]: car, [load.id]: load };
  const html = render(Card, { props: { load, gridW: -320 } }).body;
  const words = text(html);
  assert.match(words, /Synthetic car/);
  assert.match(words, /en charge/);
  assert.match(words, /62/);
  assert.match(words, /280 km/);
  assert.match(words, /Charge au soleil · Moli vise 7 A/);
  assert.match(words, /sur 8 A au plus/);
  assert.match(words, /La maison envoie 320 W sur le réseau/);
  assert.match(words, /-75 W/);
  assert.equal((html.match(/role="radio"/g) ?? []).length, 4);
  assert.match(html, /aria-checked="true"[^>]*>\s*<b[^>]*>Soleil/);
  assert.doesNotMatch(words, /reconnectez/);
  assert.doesNotMatch(words, /Réveiller/, 'an awake car needs no waking');
});

test('an unplugged car says so and nothing is aimed at', () => {
  const idle = { ...car, state: st({ plugged_in: false, charging: false, charge_amps: 6, awake: false }) };
  home.hub.devices = { [car.id]: idle, [load.id]: load };
  const words = text(render(Card, { props: { load: { ...load, state: { ...load.state, reason: { value: 'debranchee' } } } } }).body);
  assert.match(words, /débranchée/);
  assert.match(words, /Réveiller/);
  assert.match(words, /Débranchée : rien à faire/);
  assert.doesNotMatch(words, /Moli vise/);
});

test('the smart-charging service plans the next departure from the card', () => {
  const plan = {
    id: 'synthetic:plan', instance: 'synthetic', native_name: 'Synthetic plan', label: {}, online: true,
    points: ['departure', 'target_level', 'direct'].map((key) => ({ key, kind: { type: 'text' }, access: { read: true, write: true } })),
    state: st({ departure: '2026-12-23 07:00', target_level: 80, direct: false }),
  };
  home.hub.devices = { [car.id]: car, [load.id]: load, [plan.id]: plan };
  const html = render(Card, { props: { load, gridW: 0 } }).body;
  const words = text(html);
  assert.match(words, /Recharge intelligente/);
  assert.match(words, /Prochain départ/);
  assert.match(html, /type="datetime-local"[^>]*value="2026-12-23T07:00"/);
  assert.match(words, /80 %|80%/);
  assert.match(words, /Charger tout de suite/);
  assert.match(html, /aria-pressed="false"/);
  home.hub.devices = { [car.id]: car, [load.id]: load };
  assert.doesNotMatch(text(render(Card, { props: { load, gridW: 0 } }).body), /Recharge intelligente/);
});
