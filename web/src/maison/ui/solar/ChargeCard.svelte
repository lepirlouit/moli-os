<script>
  import { hub, nameOf } from '../../lib/home.svelte.js';
  import { command } from '../../../lib/hub.svelte.js';
  import { t } from '../../../lib/i18n.svelte.js';
  import { chargeView, gauge, nudge, smartView, departureBounds, departureValue } from '../../lib/charge-view.js';
  import Icon from '../Icon.svelte';
  import { ico } from './solar-icons.js';
  import { kw } from './format.js';

  /** A car (or any load that takes a current) charged on the panels' surplus:
   *  the car, what Moli does and why, the mode, and the two settings the
   *  family tunes. `load`: the `charges:<id>` device. `gridW`: the grid's
   *  signed power now (W), if known. */
  let { load, gridW = null } = $props();

  const v = $derived(chargeView(load, hub.devices));
  const MODES = ['auto', 'heures_creuses', 'marche', 'arret'];
  // A pending order shows at once (its confirmation comes as a state event).
  const pending = (key, fallback) => hub.pending?.[`${load.id}/${key}`] ?? fallback;
  const mode = $derived(pending('mode', v.mode));
  const max = $derived(pending('max_a', v.max));
  const target = $derived(pending('target_grid_w', v.target));
  const MAX = $derived({ min: v.lowest, max: v.limit, step: 1 });
  const TARGET = { min: -2000, max: 2000, step: 25 };

  const status = $derived(
    v.plugged === false
      ? t('energie.recharge.debranchee')
      : v.charging
        ? t('energie.recharge.en_charge')
        : v.awake === false
          ? t('energie.recharge.endormie')
          : v.plugged
            ? t('energie.recharge.branchee')
            : t('energie.recharge.inconnue'),
  );
  const why = $derived(v.reason ? t(`energie.recharge.raison.${v.reason}`) : '');
  const watts = (w) => t('energie.recharge.watts', { n: Math.round(w) });

  // The smart-charging service (ENGIE) that plans the charge: its next
  // departure, its battery target and « charge now ».
  const plan = $derived(smartView(hub.devices));
  const LEVEL = { min: 0, max: 100, step: 5 };
  const planned = (key, fallback) => (plan ? hub.pending?.[`${plan.id}/${key}`] ?? fallback : fallback);
  const lv = $derived(planned('target_level', plan?.target ?? null));
  const direct = $derived(planned('direct', plan?.direct ?? null));
  let draft = $state('');
  const shown = $derived(draft || plan?.input || '');
  const bounds = $derived(departureBounds());
  function leave() {
    const value = departureValue(draft);
    if (plan && value && draft !== plan.input) command(`${plan.id}/departure`, value);
    draft = '';
  }
</script>

<article class="charge" aria-label={t('energie.recharge.titre', { name: nameOf(v.carId || load.id) })}>
  <header>
    <h3><Icon path={ico('car')} size={20} />{nameOf(v.carId || load.id)}</h3>
    <div class="head-end">
      {#if v.awake === false && v.carId}
        <button type="button" class="wake" disabled={hub.pending?.[`${v.carId}/awake`] === true}
          onclick={() => command(`${v.carId}/awake`, true)}>{t('energie.recharge.reveiller')}</button>
      {/if}
      <span class="chip" class:good={v.charging} class:off={v.plugged === false}>{status}</span>
    </div>
  </header>

  <div class="now">
    <div class="soc">
      <div class="bar" role="meter" aria-valuemin="0" aria-valuemax="100" aria-valuenow={v.soc ?? undefined}
        aria-label={t('energie.recharge.batterie')}>
        <span style:width={`${v.soc ?? 0}%`}></span>
      </div>
      <p>
        <b>{v.soc == null ? '–' : t('energie.pct', { n: Math.round(v.soc) })}</b>
        {#if v.range != null}<span class="muted">{t('energie.recharge.autonomie', { n: Math.round(v.range) })}</span>{/if}
      </p>
    </div>
    <div class="amps">
      <div class="dial" style:--fill={gauge(v.amps, v.limit)}>
        <b>{v.amps == null ? '–' : v.amps}</b><small>A</small>
      </div>
      <p class="muted small">
        {t('energie.recharge.sur', { max: max ?? '–' })}{v.charging && v.powerKw != null ? ` · ${kw(v.powerKw)}` : ''}
      </p>
    </div>
  </div>

  <p class="why">
    {why}{v.wanted != null && v.wanted !== v.amps && v.plugged !== false ? ` · ${t('energie.recharge.vise', { n: v.wanted })}` : ''}
  </p>
  {#if gridW != null}
    <p class="muted small">
      {gridW < 0 ? t('energie.recharge.injecte', { w: watts(-gridW) }) : t('energie.recharge.achete', { w: watts(gridW) })}
    </p>
  {/if}

  <div class="modes" role="radiogroup" aria-label={t('energie.solaire.reel.mode')}>
    {#each MODES as m (m)}
      <button type="button" role="radio" aria-checked={mode === m} class:on={mode === m}
        onclick={() => command(`${load.id}/mode`, m)}>
        <b>{t(`energie.recharge.modes.${m}`)}</b>
        <small>{t(`energie.recharge.modes_aide.${m}`)}</small>
      </button>
    {/each}
  </div>

  <div class="settings">
    <div class="setting">
      <span>{t('energie.recharge.max')}</span>
      <div class="stepper">
        <button type="button" aria-label={t('energie.recharge.moins')} disabled={max == null || max <= MAX.min}
          onclick={() => command(`${load.id}/max_a`, nudge(max, -1, MAX))}>−</button>
        <b>{max ?? '–'} A</b>
        <button type="button" aria-label={t('energie.recharge.plus')} disabled={max == null || max >= MAX.max}
          onclick={() => command(`${load.id}/max_a`, nudge(max, 1, MAX))}>+</button>
      </div>
      <small class="muted">{t('energie.recharge.max_aide', { limit: v.limit })}</small>
    </div>
    <div class="setting">
      <span>{t('energie.recharge.cible')}</span>
      <div class="stepper">
        <button type="button" aria-label={t('energie.recharge.moins')} disabled={target == null || target <= TARGET.min}
          onclick={() => command(`${load.id}/target_grid_w`, nudge(target, -1, TARGET))}>−</button>
        <b>{target == null ? '–' : watts(target)}</b>
        <button type="button" aria-label={t('energie.recharge.plus')} disabled={target == null || target >= TARGET.max}
          onclick={() => command(`${load.id}/target_grid_w`, nudge(target, 1, TARGET))}>+</button>
      </div>
      <small class="muted">{t('energie.recharge.cible_aide')}</small>
    </div>
  </div>

  {#if plan}
    <section class="plan" aria-label={t('energie.recharge.plan.titre')}>
      <h4>{t('energie.recharge.plan.titre')}</h4>
      <div class="settings">
        <label class="setting">
          <span>{t('energie.recharge.plan.depart')}</span>
          <span class="when">
            <input type="datetime-local" value={shown} min={bounds.min} max={bounds.max} disabled={!plan.online}
              oninput={(e) => (draft = e.currentTarget.value)} />
            <button type="button" class="save" disabled={!draft || draft === plan.input} onclick={leave}>
              {t('energie.recharge.plan.enregistrer')}
            </button>
          </span>
          <small class="muted">{t('energie.recharge.plan.depart_aide')}</small>
        </label>
        <div class="setting">
          <span>{t('energie.recharge.plan.objectif')}</span>
          <div class="stepper">
            <button type="button" aria-label={t('energie.recharge.moins')} disabled={lv == null || lv <= LEVEL.min}
              onclick={() => command(`${plan.id}/target_level`, nudge(lv, -1, LEVEL))}>−</button>
            <b>{lv == null ? '–' : t('energie.pct', { n: Math.round(lv) })}</b>
            <button type="button" aria-label={t('energie.recharge.plus')} disabled={lv == null || lv >= LEVEL.max}
              onclick={() => command(`${plan.id}/target_level`, nudge(lv, 1, LEVEL))}>+</button>
          </div>
          <small class="muted">{t('energie.recharge.plan.objectif_aide')}</small>
        </div>
      </div>
      <button type="button" class="direct" class:on={direct === true} aria-pressed={direct === true}
        onclick={() => command(`${plan.id}/direct`, direct !== true)}>
        <b>{t('energie.recharge.plan.maintenant')}</b>
        <small>{t(direct ? 'energie.recharge.plan.maintenant_on' : 'energie.recharge.plan.maintenant_off')}</small>
      </button>
    </section>
  {/if}

  {#if !v.writable}
    <p class="muted small">{t('energie.recharge.sans_commande')}</p>
  {/if}
</article>

<style>
  .charge {
    display: grid;
    gap: 12px;
    padding-top: 14px;
    border-top: 1px solid var(--line, color-mix(in srgb, var(--ink) 10%, transparent));
  }

  header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .head-end {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .wake {
    padding: 5px 12px;
    border: 0;
    border-radius: 999px;
    background: var(--surface-2, var(--surface));
    box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--ink) 14%, transparent);
    color: var(--ink);
    font: inherit;
    font-size: 13px;
    font-weight: 650;
    cursor: pointer;
  }

  .wake:disabled {
    opacity: 0.5;
    cursor: default;
  }

  h3 {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 0;
    font-size: 16px;
  }

  .chip.good {
    background: color-mix(in srgb, var(--good) 16%, var(--surface));
    color: var(--good);
    font-weight: 700;
  }

  .chip.off {
    color: var(--ink-2);
  }

  .now {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    gap: 18px;
    align-items: center;
  }

  .soc p {
    display: flex;
    gap: 10px;
    align-items: baseline;
    margin: 6px 0 0;
  }

  .soc b {
    font-size: 22px;
    font-variant-numeric: tabular-nums;
  }

  .bar {
    height: 14px;
    border-radius: 999px;
    background: color-mix(in srgb, var(--ink) 8%, transparent);
    overflow: hidden;
  }

  .bar span {
    display: block;
    height: 100%;
    border-radius: inherit;
    background: var(--good);
    transition: width 0.4s;
  }

  .amps {
    display: grid;
    justify-items: center;
    gap: 4px;
  }

  .dial {
    --fill: 0;
    display: grid;
    place-content: center;
    grid-auto-flow: column;
    align-items: baseline;
    gap: 2px;
    width: 84px;
    aspect-ratio: 1;
    border-radius: 50%;
    background:
      radial-gradient(closest-side, var(--surface) 78%, transparent 80%),
      conic-gradient(var(--pv, var(--sun)) calc(var(--fill) * 1turn), color-mix(in srgb, var(--ink) 8%, transparent) 0);
  }

  .dial b {
    font-size: 26px;
    font-variant-numeric: tabular-nums;
  }

  .why {
    margin: 0;
    font-weight: 600;
  }

  .modes {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(130px, 1fr));
    gap: 8px;
  }

  .modes button {
    display: grid;
    gap: 2px;
    padding: 9px 12px;
    border: 0;
    border-radius: 12px;
    background: var(--surface-2, var(--surface));
    box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--ink) 14%, transparent);
    color: var(--ink-2);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  .modes button b {
    font-size: 14px;
  }

  .modes button small {
    font-size: 12px;
  }

  .modes button.on {
    background: color-mix(in srgb, var(--pv, var(--sun)) 22%, var(--surface));
    color: var(--ink);
  }

  .settings {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(200px, 1fr));
    gap: 14px;
  }

  .setting {
    display: grid;
    gap: 4px;
  }

  .setting > span {
    font-size: 13.5px;
    color: var(--ink-2);
  }

  .stepper {
    display: flex;
    align-items: center;
    gap: 12px;
  }

  .stepper b {
    min-width: 72px;
    text-align: center;
    font-variant-numeric: tabular-nums;
  }

  .stepper button {
    width: 36px;
    height: 36px;
    border: 0;
    border-radius: 50%;
    background: var(--surface-2, var(--surface));
    box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--ink) 14%, transparent);
    color: var(--ink);
    font: inherit;
    font-size: 18px;
    cursor: pointer;
  }

  .stepper button:disabled {
    opacity: 0.4;
    cursor: default;
  }

  .plan {
    display: grid;
    gap: 10px;
    padding-top: 12px;
    border-top: 1px dashed color-mix(in srgb, var(--ink) 12%, transparent);
  }

  h4 {
    margin: 0;
    font-size: 14px;
  }

  .when {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
  }

  .when input {
    padding: 7px 10px;
    border: 0;
    border-radius: 10px;
    background: var(--surface-2, var(--surface));
    box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--ink) 14%, transparent);
    color: var(--ink);
    font: inherit;
  }

  .save,
  .direct {
    padding: 7px 14px;
    border: 0;
    border-radius: 999px;
    background: var(--surface-2, var(--surface));
    box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--ink) 14%, transparent);
    color: var(--ink);
    font: inherit;
    font-weight: 650;
    cursor: pointer;
  }

  .save:disabled {
    opacity: 0.45;
    cursor: default;
  }

  .direct {
    display: grid;
    gap: 2px;
    justify-self: start;
    border-radius: 12px;
    text-align: left;
    color: var(--ink-2);
  }

  .direct.on {
    background: color-mix(in srgb, var(--pv, var(--sun)) 22%, var(--surface));
    color: var(--ink);
  }

  .direct small {
    font-size: 12px;
    font-weight: 500;
  }

  @media (max-width: 480px) {
    .now {
      grid-template-columns: minmax(0, 1fr);
      justify-items: start;
    }
  }
</style>
