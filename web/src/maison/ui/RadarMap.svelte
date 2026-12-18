<script>
  // The rain radar (lib/radar.js): the rain of the last minutes and of the
  // two hours to come, played in a loop. `controls`: pause, and the moment
  // to choose. Fills its box, the map centred.
  import { onMount } from 'svelte';
  import { home } from '../lib/home.svelte.js';
  import { sky } from '../lib/sky.svelte.js';
  import { radarNow, radarFailed, watchRadar } from '../lib/radar.svelte.js';
  import { frameAt, placeOn, radarMap } from '../lib/radar.js';
  import { t, locale } from '../../lib/i18n.svelte.js';
  import Icon from './Icon.svelte';

  let { id, controls = false } = $props();

  let canvas = $state();
  let playing = $state(true);
  let index = $state(null);
  const m = $derived(radarMap(id));
  const got = $derived(radarNow());
  const present = $derived(got ? frameAt(got.times, home.now) : 0);
  const shown = $derived(got ? Math.min(index ?? present, got.times.length - 1) : 0);
  const label = $derived(got ? new Date(got.times[shown]).toLocaleTimeString(locale(), { hour: '2-digit', minute: '2-digit' }) : '');
  const pin = $derived.by(() => {
    const { area, house } = sky.map ?? {};
    if (!m || !area || !house) return null;
    return placeOn(m, area.north - house[1] * (area.north - area.south), area.west + house[0] * (area.east - area.west));
  });

  onMount(() => {
    playing = !window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    // Half a second a frame, and a rest on the last one.
    let rest = 0;
    const timer = setInterval(() => {
      if (!playing || !got || document.hidden) return;
      if (shown < got.times.length - 1) index = shown + 1;
      else if (++rest > 3) {
        rest = 0;
        index = 0;
      }
    }, 500);
    return () => clearInterval(timer);
  });
  $effect(() => watchRadar(id));
  $effect(() => {
    if (!canvas || !got) return;
    canvas.width = got.width;
    canvas.height = got.height;
  });
  $effect(() => {
    if (canvas && got) canvas.getContext('2d').putImageData(got.pictures[shown], 0, 0);
  });
</script>

<div class="radar" class:controls>
  {#if m}
    <div class="plan" style:aspect-ratio="{m.width} / {m.height}">
      <canvas bind:this={canvas}></canvas>
      {#if got && pin}<span class="dot" style="left:{pin[0] * 100}%; top:{pin[1] * 100}%" aria-hidden="true"></span>{/if}
    </div>
  {/if}
  {#if got}
    <span class="when num" class:ahead={shown > present}>{label}</span>
  {:else if radarFailed()}
    <span class="when">{t('maison.meteo.radar_panne')}</span>
  {/if}
</div>
{#if controls && got}
  <div class="bar">
    <button class="play" onclick={() => (playing = !playing)} aria-label={playing ? t('maison.meteo.pause') : t('maison.meteo.lecture')}>
      <Icon name={playing ? 'pause' : 'play'} size={20} />
    </button>
    <div class="line">
      <input
        type="range"
        min="0"
        max={got.times.length - 1}
        step="1"
        value={shown}
        oninput={(e) => {
          playing = false;
          index = Number(e.currentTarget.value);
        }}
        aria-label={t('maison.meteo.moment')}
        aria-valuetext={label}
      />
      <div class="hours num" aria-hidden="true">
        {#each got.times as at, i (at)}
          {#if i % 3 === 0}<span style="left:{(i / (got.times.length - 1)) * 100}%">{new Date(at).toLocaleTimeString(locale(), { hour: '2-digit', minute: '2-digit' })}</span>{/if}
        {/each}
      </div>
    </div>
  </div>
{/if}

<style>
  .radar {
    position: absolute;
    inset: 0;
    overflow: hidden;
    background: #00007f;
  }

  .radar.controls {
    position: relative;
    inset: auto;
    border-radius: var(--r-md);
  }

  /* As wide as the box; what is too tall goes above and below. */
  .plan {
    position: absolute;
    left: 0;
    top: 50%;
    width: 100%;
    transform: translateY(-52%);
  }

  .controls .plan {
    position: relative;
    top: 0;
    transform: none;
  }

  canvas {
    display: block;
    width: 100%;
    height: 100%;
  }

  .dot {
    position: absolute;
    width: 12px;
    height: 12px;
    margin: -6px 0 0 -6px;
    border-radius: 50%;
    border: 2px solid #fff;
    background: var(--warm);
    box-shadow: 0 1px 4px rgb(0 0 0 / 60%);
  }

  .when {
    position: absolute;
    right: 12px;
    bottom: 10px;
    z-index: 1;
    padding: 3px 10px;
    border-radius: 999px;
    background: rgb(8 16 28 / 72%);
    color: #fff;
    font-size: 14px;
    font-weight: 700;
  }

  .controls .when {
    right: auto;
    bottom: auto;
    left: 12px;
    top: 10px;
    font-size: 17px;
  }

  .when.ahead {
    color: #ffd75e;
  }

  .bar {
    display: grid;
    grid-template-columns: auto 1fr;
    align-items: center;
    gap: 12px;
    margin-top: 10px;
  }

  .play {
    display: grid;
    place-items: center;
    width: 44px;
    height: 44px;
    border: 0;
    border-radius: 50%;
    background: var(--ink);
    color: var(--surface);
    cursor: pointer;
  }

  .line {
    padding-right: 14px;
  }

  .line input {
    width: 100%;
    margin: 0;
    accent-color: var(--warm);
  }

  .hours {
    position: relative;
    height: 16px;
    margin: 0 8px;
    font-size: 12px;
    color: var(--ink-2);
  }

  .hours span {
    position: absolute;
    transform: translateX(-50%);
  }
</style>
