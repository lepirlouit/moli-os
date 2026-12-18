<script>
  // The rain of the next eight hours at the house (Buienradar, with the
  // radar map): one sentence, and its curve from light to heavy.
  import { sky } from '../lib/sky.svelte.js';
  import { home } from '../lib/home.svelte.js';
  import { rainNow, watchRain } from '../lib/radar.svelte.js';
  import { rainWords } from '../lib/radar.js';
  import { t, locale } from '../../lib/i18n.svelte.js';

  const W = 360;
  const H = 70;
  const place = $derived.by(() => {
    const { area, house } = sky.map ?? {};
    if (!area || !house) return null;
    return [area.north - house[1] * (area.north - area.south), area.west + house[0] * (area.east - area.west)].join();
  });
  $effect(() => {
    if (place) return watchRain(...place.split(',').map(Number));
  });

  // From now on: a quarter of an hour gone by is no forecast.
  const rows = $derived((rainNow() ?? []).filter((r) => r.at > home.now - 15 * 60_000));
  const hhmm = (at) => new Date(at).toLocaleTimeString(locale(), { hour: '2-digit', minute: '2-digit' });
  const words = $derived.by(() => {
    if (rows.length < 2) return '';
    const w = rainWords(rows);
    if (w.kind === 'dry') return t('maison.meteo.pluie8.sec');
    const force = t(`maison.meteo.pluie8.${w.force}`);
    if (w.kind === 'from') return t('maison.meteo.pluie8.apres', { force, h: hhmm(w.at) });
    return w.until ? t('maison.meteo.pluie8.jusque', { force, h: hhmm(w.until) }) : t('maison.meteo.pluie8.continue', { force });
  });
  const x = $derived((i) => (i / (rows.length - 1)) * W);
  const area = $derived(rows.length > 1 ? `M0,${H} ${rows.map((r, i) => `L${x(i).toFixed(1)},${(H - r.level * H).toFixed(1)}`).join(' ')} L${W},${H}Z` : '');
  // An hour mark every two hours, the first one said « now ».
  const marks = $derived(rows.map((r, i) => ({ i, at: r.at })).filter(({ i }) => i % 8 === 0 && i < rows.length - 3));
</script>

{#if rows.length > 1}
  <section class="rain" aria-label={words}>
    <h3>{words}</h3>
    <div class="plot">
      <svg viewBox="0 0 {W} {H}" preserveAspectRatio="none" aria-hidden="true">
        {#each [0, 1 / 3, 2 / 3, 1] as f (f)}<line x1="0" x2={W} y1={H * f} y2={H * f} />{/each}
        {#each rows as r, i (r.at)}{#if i % 4 === 0}<line x1={x(i)} x2={x(i)} y1="0" y2={H} />{/if}{/each}
        <path d={area} />
      </svg>
      <span class="force top">{t('maison.meteo.pluie8.fort')}</span>
      <span class="force low">{t('maison.meteo.pluie8.faible')}</span>
    </div>
    <div class="hours num" aria-hidden="true">
      {#each marks as m (m.at)}<span class:first={m.i === 0} style="left:{(m.i / (rows.length - 1)) * 100}%">{m.i === 0 ? t('maison.meteo.maintenant') : hhmm(m.at)}</span>{/each}
    </div>
  </section>
{/if}

<style>
  .rain {
    display: grid;
    gap: 6px;
    margin-top: 10px;
    padding: 12px 16px;
    border-radius: var(--r-lg);
    background: var(--surface);
  }

  h3 {
    margin: 0;
    font-size: 14.5px;
    font-weight: 650;
  }

  .plot {
    position: relative;
    height: 70px;
  }

  svg {
    display: block;
    width: 100%;
    height: 100%;
  }

  line {
    stroke: var(--surface-3);
    stroke-width: 1;
    vector-effect: non-scaling-stroke;
  }

  path {
    fill: var(--cool);
    opacity: 0.75;
  }

  .force {
    position: absolute;
    right: 4px;
    font-size: 11px;
    font-weight: 650;
    color: var(--ink-3);
  }

  .top {
    top: 2px;
  }

  .low {
    bottom: 2px;
  }

  .hours {
    position: relative;
    height: 15px;
    font-size: 12px;
    color: var(--ink-2);
  }

  .hours span {
    position: absolute;
    transform: translateX(-50%);
  }

  .hours .first {
    transform: none;
  }
</style>
