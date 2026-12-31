<script lang="ts">
  import { onDestroy } from 'svelte'
  import { ApiError, getConfig, getToken, setWorkload, startProvider, patchConfig, type CoreConfig } from './api'
  import { settings } from './settings.svelte'
  import { fmtWorkStat } from './fun'
  import { limitEdits, type TypedLimits } from './guard'
  import ScienceSetup from './ScienceSetup.svelte'
  import MiningSetup from './MiningSetup.svelte'
  import WorkHistory from './WorkHistory.svelte'
  import type { DeviceSample, GuardLimits, Snapshot, WorkloadMode } from './types'

  let { snap, live }: { snap: Snapshot | null; live: boolean } = $props()

  const w = $derived(live ? snap?.workload ?? null : null)

  let busy = $state(false)
  let message = $state('')
  /** Slider value while the user drags it; otherwise follows the core. */
  let dragging = $state<number | null>(null)
  const intensity = $derived(dragging ?? w?.intensity_pct ?? 30)

  async function send(change: { mode?: WorkloadMode; intensity_pct?: number }) {
    message = ''
    if (!getToken()) {
      message = 'Add the API token in Settings first.'
      return
    }
    busy = true
    try {
      await setWorkload(change)
    } catch (e) {
      message = e instanceof ApiError ? e.message : String(e)
    } finally {
      busy = false
    }
  }

  async function commitIntensity() {
    if (dragging == null) return
    const v = dragging
    await send({ intensity_pct: v })
    // The core's next numbers take a moment; until then the old value would show again.
    setTimeout(() => { if (dragging === v) dragging = null }, message ? 0 : 2500)
  }

  type Sub = 'overview' | 'heat' | 'science' | 'mining'
  const SUBS: { id: Sub; label: string }[] = [
    { id: 'overview', label: 'Overview' },
    { id: 'heat', label: '🔥 Heat' },
    { id: 'science', label: '🧬 Science' },
    { id: 'mining', label: '⛏️ Mining' },
  ]
  const subFromHash = (): Sub | null => {
    const s = location.hash.slice(1).split('/')[1]
    return SUBS.some((x) => x.id === s) ? (s as Sub) : null
  }
  let picked = $state<Sub | null>(subFromHash())
  /** Without a choice: the running mode's page. */
  const sub = $derived<Sub>(picked ?? (w?.mode === 'science' ? 'science' : w?.mode === 'mining' ? 'mining' : 'overview'))

  const MODES: { mode: WorkloadMode; label: string; icon: string }[] = [
    { mode: 'off', label: 'Off', icon: '⏻' },
    { mode: 'heat', label: 'Heat', icon: '🔥' },
    { mode: 'science', label: 'Science', icon: '🧬' },
    { mode: 'mining', label: 'Mining', icon: '⛏️' },
  ]
  const availability = (m: WorkloadMode) => w?.modes.find((x) => x.mode === m)?.availability
  const modeInfo = (m: WorkloadMode) => w?.modes.find((x) => x.mode === m)
  /** Nothing behind the mode in this build (older cores, --sim). */
  const notBuilt = (m: WorkloadMode) => {
    const a = availability(m)
    return a?.state === 'unavailable' && (a.reason === 'not built yet' || a.reason === 'not available here')
  }
  const blockedFor = (m: WorkloadMode) => {
    if (w?.mode === m) return null
    const info = modeInfo(m)
    if (info && 'blocked' in info) return info.blocked ?? null
    return m === 'heat' ? (w?.blocked ?? null) : null
  }
  const curBlocked = $derived(w ? (w.mode === 'off' ? blockedFor('heat') : (modeInfo(w.mode)?.blocked ?? null)) : null)
  const modeReady = (m: WorkloadMode) => availability(m)?.state === 'available' && !blockedFor(m)
  /** Not ready, but one click away: start its program, or open its setup. */
  const modeFixable = (m: WorkloadMode) => !blockedFor(m) && availability(m)?.state === 'unavailable' && !notBuilt(m) && m !== 'heat'
  let startingMode = $state<WorkloadMode | null>(null)
  async function pickMode(m: WorkloadMode) {
    // Any other choice (Off above all) cancels a pending start-and-switch.
    startingMode = null
    if (modeReady(m)) return send({ mode: m })
    const action = modeInfo(m)?.action
    if (action?.kind !== 'start') {
      location.hash = `#workload/${m}`
      return
    }
    message = ''
    if (!getToken()) {
      message = 'Add the API token in Settings first.'
      return
    }
    startingMode = m
    try {
      await startProvider(m === 'science' ? 'fah' : m)
      // Wait (up to 30 s) until HashHeater sees the program, then switch.
      for (let i = 0; i < 30 && !modeReady(m) && startingMode === m; i++) await new Promise((r) => setTimeout(r, 1000))
      if (startingMode !== m) return // cancelled by another choice
      if (modeReady(m)) await send({ mode: m })
      else message = `${action.label}: started, but HashHeater doesn't see it yet — try again in a moment.`
    } catch (e) {
      message = e instanceof ApiError ? e.message : String(e)
    } finally {
      if (startingMode === m) startingMode = null
    }
  }
  // Nor does it start behind the back of someone who left this page.
  onDestroy(() => (startingMode = null))
  const modeHint = (m: WorkloadMode) => {
    const b = blockedFor(m)
    if (b) return b.message
    const a = availability(m)
    return a && a.state === 'unavailable' ? (a.hint ?? a.reason) : ''
  }

  const added = $derived(w?.added_w?.value ?? null)
  const costPerHour = (watts: number) => (watts / 1000) * electricity.price_per_kwh
  const fmtMoney = (v: number) => `${v < 1 ? v.toFixed(2) : v.toFixed(1)} ${electricity.currency}`
  const since = (ts: number | null) => {
    if (!ts) return ''
    const s = Math.max(0, Date.now() / 1000 - ts)
    return s < 90 ? `${Math.round(s)} s` : s < 5400 ? `${Math.round(s / 60)} min` : `${(s / 3600).toFixed(1)} h`
  }
  const when = (ts: number) => new Date(ts * 1000).toLocaleTimeString()

  // Guarded parts with their limits.
  const limitFor = (d: DeviceSample, l: GuardLimits) =>
    d.kind === 'gpu' ? l.gpu_stop_c : d.kind === 'cpu' ? l.cpu_stop_c : d.kind === 'storage' ? l.drive_stop_c : null
  const guarded = $derived(
    w && snap
      ? snap.devices
          .filter((d) => d.temp_c && limitFor(d, w.limits) != null)
          .map((d) => ({ d, t: d.temp_c!.value, limit: limitFor(d, w.limits)! }))
      : [],
  )

  // ---- guard limits editor ----
  let core = $state<CoreConfig | null>(null)
  // From the core; the browser's copy only until it answers (and in the demo).
  const electricity = $derived(core?.electricity ?? settings)
  /** What the core has; only what is typed over it is kept here. */
  const limits = $derived(core?.workload?.guard)
  let typedLimits = $state<TypedLimits>({})
  let saved = $state('')
  async function loadLimits() {
    try {
      core = await getConfig()
    } catch {
      core = null
    }
  }
  $effect(() => {
    if (live && !core) loadLimits()
  })
  /** The menu shows what is saved, also when saving failed. */
  async function setOnStart(menu: HTMLSelectElement) {
    if (!core?.workload) return
    message = ''
    try {
      core = await patchConfig({ workload: { on_start: menu.value } })
    } catch (e) {
      menu.value = core.workload?.on_start ?? 'off'
      message = e instanceof ApiError ? e.message : String(e)
    }
  }

  async function saveLimits() {
    if (!limits) return
    saved = ''
    message = ''
    try {
      const sent = { ...typedLimits }
      const guard = limitEdits(limits, sent)
      if (guard) core = await patchConfig({ workload: { guard } })
      // What was typed meanwhile stays.
      for (const { key } of LIMIT_FIELDS) if (typedLimits[key] === sent[key]) delete typedLimits[key]
      saved = 'Saved.'
    } catch (e) {
      message = e instanceof ApiError ? e.message : String(e)
    }
  }
  const LIMIT_FIELDS: { key: keyof GuardLimits; label: string; unit: string; min: number; max: number; step: number }[] = [
    { key: 'cpu_stop_c', label: 'CPU stops at', unit: '°C', min: 40, max: 95, step: 1 },
    { key: 'gpu_stop_c', label: 'GPU stops at', unit: '°C', min: 40, max: 90, step: 1 },
    { key: 'drive_stop_c', label: 'Drives stop at', unit: '°C', min: 35, max: 75, step: 1 },
    { key: 'rearm_drop_c', label: 'Resume when cooler by', unit: '°C', min: 3, max: 30, step: 1 },
    { key: 'stale_after_s', label: 'Stop if sensors are silent for', unit: 's', min: 2, max: 60, step: 1 },
  ]
</script>

<svelte:window onhashchange={() => (picked = subFromHash())} />

<div class="workload">
  {#if !w}
    <section class="card empty">
      <h3>Workload</h3>
      <p class="muted">Connect to a running HashHeater to control the heat load. Nothing runs from demo data.</p>
    </section>
  {:else}
    <section class="hero">
      <div>
        {#if w.state === 'running'}
          <div class="big num">{added != null ? `+${Math.round(added)} W` : w.mode === 'science' ? 'Folding' : w.mode === 'mining' ? 'Mining' : 'Heating'}</div>
          <p class="muted">
            {w.workload} · {Math.round(w.effective_pct)} %{#if Math.abs(w.effective_pct - w.intensity_pct) >= 1}<span> → {Math.round(w.intensity_pct)} %</span>{/if}
            {#if w.since} · for {since(w.since)}{/if}
            {#if w.added_w?.quality === 'estimated'}<span class="est">estimated</span>{/if}
          </p>
        {:else if w.state === 'paused'}
          <div class="big paused">Paused</div>
          <p class="warn">Guard: {describeGuard(w.guard)}</p>
        {:else if w.state === 'waiting'}
          <div class="big paused">Waiting</div>
          <p class="muted">{w.workload} is on, but nothing is running right now.</p>
        {:else if w.state === 'failed'}
          <div class="big paused">Failed</div>
          <p class="warn">{w.stopped?.reason}</p>
          <p class="muted">Tries again every 30 seconds.</p>
        {:else}
          <div class="big off">Off</div>
          {#if curBlocked}
            <p class="warn">The heat load can't start on this machine — see below.</p>
          {:else}
            <p class="muted">Nothing is running. Pick Heat to turn spare power into warmth.</p>
          {/if}
        {/if}
      </div>
      <div class="state">
        <span class={['dot', { on: w.running }]}></span>
        <span class="muted small">{w.running ? 'load running' : 'no load'}</span>
      </div>
    </section>

    <section class="card">
      <h3>Mode</h3>
      <div class="modes">
        {#each MODES as m (m.mode)}
          <button
            class={['mode', { active: w.mode === m.mode }]}
            disabled={busy || (startingMode != null && m.mode !== 'off') || !(modeReady(m.mode) || modeFixable(m.mode))}
            title={modeInfo(m.mode)?.action?.kind === 'start' ? `${modeInfo(m.mode)?.action?.label} and switch to ${m.label}` : modeHint(m.mode) || modeInfo(m.mode)?.workload || m.label}
            onclick={() => pickMode(m.mode)}
          >
            <span class="icon">{m.icon}</span>{m.label}{#if startingMode === m.mode}<small>starting…</small>{:else if availability(m.mode)?.state === 'unavailable'}<small>{notBuilt(m.mode) ? 'n/a' : modeInfo(m.mode)?.action?.kind === 'start' ? 'start' : 'set up'}</small>{/if}
          </button>
        {/each}
      </div>

      {#if curBlocked}
        <div class="blocked" role="status">⚠ {curBlocked.message}</div>
      {/if}

      {#if w.stats?.length && sub !== w.mode}
        <ul class="stats">
          {#each w.stats as st (st.id)}
            <li><span class="muted small">{st.label}</span><b class="num">{fmtWorkStat(st.id, st.value, st.unit).value} <small>{fmtWorkStat(st.id, st.value, st.unit).unit}</small></b></li>
          {/each}
        </ul>
      {/if}

      {#if w.adjustable === false}
        <p class="muted small">{w.workload ?? 'This workload'} runs at full power when on; the guard still stops it if a part gets too hot.</p>
      {:else}
      <label class="slider">
        <span>Intensity <b class="num">{Math.round(intensity)} %</b></span>
        <input
          type="range"
          min="0"
          max="100"
          step="5"
          value={intensity}
          disabled={busy}
          oninput={(e) => (dragging = Number(e.currentTarget.value))}
          onchange={commitIntensity}
        />
      </label>
      <p class="muted small">
        {#if w.hint_max_w != null}At {Math.round(intensity)} % this adds roughly {Math.round((w.hint_max_w * intensity) / 100)} W
          ≈ {fmtMoney(costPerHour((w.hint_max_w * intensity) / 100))} per hour (estimate).{/if}
        Changes ramp smoothly over a few seconds; turning off is immediate.
        {#if w.threads}Uses {w.threads} CPU threads at the lowest priority.{/if}
      </p>
      {/if}
      {#if core?.workload}
        <label class="onstart">
          <span>When HashHeater starts</span>
          <select value={core.workload.on_start ?? 'off'} onchange={(e) => setOnStart(e.currentTarget)}>
            <option value="off">heating stays off</option>
            <option value="resume">resume the last mode</option>
          </select>
        </label>
      {/if}
      {#if message}<p class="warn">{message}</p>{/if}
    </section>

    <nav class="subs" aria-label="Workload pages">
      {#each SUBS as s (s.id)}
        <a class={['sub', { active: sub === s.id }]} href="#workload/{s.id}">{s.label}{#if s.id !== 'overview' && w.mode === s.id}<span class="live-dot" title="running"></span>{/if}</a>
      {/each}
    </nav>

    {#if sub === 'science'}
      <ScienceSetup {snap} {live} />
    {:else if sub === 'mining'}
      <MiningSetup {snap} {live} />
    {:else if sub === 'overview'}
    <div class="grid">
      <section class="card">
        <h3>Status</h3>
        <ul class="kv">
          <li><span>State</span><b>{w.state}</b></li>
          <li><span>Adds now</span><b class="num">{added != null ? `${Math.round(added)} W` : '—'}{#if w.added_w?.quality === 'estimated'}<span class="est">est.</span>{/if}</b></li>
          {#if added != null}<li><span>Costs</span><b class="num">{fmtMoney(costPerHour(added))} / h</b></li>{/if}
          <li><span>Total heat</span><b class="num">{Math.round(snap?.heat.heat_w.value ?? 0)} W</b></li>
          {#if w.stopped}<li><span>Last stop</span><b>{when(w.stopped.ts)} — {w.stopped.reason}</b></li>{/if}
        </ul>
        <p class="muted small">“Adds now” = heat now minus heat just before the load started{#if w.added_w?.quality === 'estimated'}; without a CPU power sensor (LibreHardwareMonitor) it's an estimate from CPU load{/if}.</p>
      </section>

      <section class="card">
        <h3>Component guard</h3>
        {#if curBlocked && w.guard.state === 'ok'}
          <p class="warn">⚠ A temperature this mode needs is missing ({curBlocked.code}) — blocked.</p>
        {:else}
          <p class={w.guard.state === 'ok' ? 'ok' : 'warn'}>{w.guard.state === 'ok' ? '✓ ' : '⚠ '}{describeGuard(w.guard)}</p>
        {/if}
        <ul class="temps">
          {#each guarded as g (g.d.id)}
            <li>
              <span>{g.d.name}</span>
              <span class="bar"><span style:width="{Math.min(100, (g.t / g.limit) * 100)}%" class={{ hot: g.t >= g.limit - 5 }}></span></span>
              <b class="num">{g.t.toFixed(0)} / {g.limit.toFixed(0)} °C</b>
            </li>
          {:else}
            <li class="muted">No temperatures — the heat load won't start without a CPU temperature.</li>
          {/each}
        </ul>
        {#if limits}
          <details>
            <summary>Limits</summary>
            <div class="limits" oninput={() => (saved = '')}>
              {#each LIMIT_FIELDS as f (f.key)}
                <label>
                  <span>{f.label}</span>
                  <input type="number" min={f.min} max={f.max} step={f.step} bind:value={() => (f.key in typedLimits ? typedLimits[f.key] : limits[f.key]), (v) => (typedLimits[f.key] = v)} />
                  <span class="muted">{f.unit}</span>
                </label>
              {/each}
            </div>
            <button class="ghost" onclick={saveLimits}>Save limits</button> <span class="ok small">{saved}</span>
          </details>
        {/if}
      </section>
    </div>
    {:else}
    <section class="card"><WorkHistory mode="heat" {live} /></section>
    <section class="card note">
      <h3>What the heat load does — honestly</h3>
      <ul>
        <li><b>It burns electricity on purpose.</b> Your CPU does pointless maths; every watt it draws ends up as heat in the room — exactly like a space heater, watt for watt. It does no useful work: for that, pick Science (Folding@home) or Mining, which turn the same watts into protein research or crypto.</li>
        <li><b>It costs money.</b> Heat from electricity costs the same per kWh whether it comes from a PC or a heater. A heat pump or gas is usually cheaper.</li>
        <li><b>Your fans will spin up</b> and the PC gets warm — that's the point. It runs at the lowest priority, so your own programs still get the CPU first.</li>
        <li><b>It stops on its own</b> when HashHeater closes or crashes, when a part reaches its limit (and resumes only {w.limits.rearm_drop_c.toFixed(0)} °C below it), and when sensors go silent for {w.limits.stale_after_s.toFixed(0)} s. After a restart it stays off unless you chose “resume the last mode” — and even then only after a fresh temperature check.</li>
        <li><b>It never touches your hardware settings:</b> no overclocking, no raised power limits, firmware throttling stays on.</li>
      </ul>
    </section>
    {/if}
  {/if}
</div>

<script lang="ts" module>
  import type { GuardState } from './types'
  export function describeGuard(g: GuardState): string {
    switch (g.state) {
      case 'ok':
        return 'all temperatures fine'
      case 'tripped':
        return `${g.name} at ${g.temp_c.toFixed(0)} °C (limit ${g.stop_c.toFixed(0)} °C) — resumes below ${g.rearm_c.toFixed(0)} °C`
      case 'stale':
        return `no fresh sensor data for ${g.age_s.toFixed(0)} s`
      case 'missing_sensor':
        return g.what
    }
  }
</script>

<style>
  .workload { padding-top: 16px; display: grid; grid-template-columns: minmax(0, 1fr); gap: 16px; }
  .empty { max-width: 640px; }
  .small { font-size: 0.8rem; }
  .warn { color: var(--warn); }
  .ok { color: var(--ok); }
  .hero { display: flex; align-items: flex-end; gap: 28px; padding: 8px 8px 0; flex-wrap: wrap; }
  .hero p { margin: 4px 0 0; }
  .big { font-size: 4rem; font-weight: 800; line-height: 1.05; padding-bottom: 0.12em; background: linear-gradient(180deg, var(--ember-2), var(--ember)); -webkit-background-clip: text; background-clip: text; color: transparent; }
  .big.off { background: none; color: var(--muted); }
  .big.paused { background: none; color: var(--warn); }
  .state { margin-left: auto; display: flex; align-items: center; gap: 8px; }
  .dot { width: 10px; height: 10px; border-radius: 50%; background: var(--muted); display: inline-block; }
  .dot.on { background: var(--ember); box-shadow: 0 0 10px var(--ember); }
  .modes { display: flex; gap: 10px; flex-wrap: wrap; }
  .subs { display: flex; gap: 4px; flex-wrap: wrap; border-bottom: 1px solid var(--line); padding: 0 4px; }
  .sub { color: var(--muted); text-decoration: none; padding: 8px 14px; border-bottom: 2px solid transparent; margin-bottom: -1px; display: flex; align-items: center; gap: 6px; }
  .sub:hover { color: var(--text); }
  .sub.active { color: var(--text); border-bottom-color: var(--ember); }
  .live-dot { width: 7px; height: 7px; border-radius: 50%; background: var(--ember); box-shadow: 0 0 6px var(--ember); }
  .stats { list-style: none; padding: 0; margin: 14px 0 0; display: flex; gap: 22px; flex-wrap: wrap; }
  .stats li { display: flex; flex-direction: column; gap: 2px; }
  .stats b { font-size: 1.3rem; }
  button { font: inherit; border-radius: 999px; padding: 7px 16px; cursor: pointer; border: 1px solid var(--line); background: none; color: var(--muted); }
  button:hover:not(:disabled) { color: var(--text); }
  button:disabled { opacity: 0.45; cursor: default; }
  .mode { display: flex; align-items: center; gap: 8px; padding: 10px 20px; font-size: 1rem; }
  .mode small { font-size: 0.65rem; border: 1px solid var(--line); border-radius: 6px; padding: 0 5px; }
  .mode.active { background: linear-gradient(180deg, var(--ember-2), var(--ember)); border-color: transparent; color: #1a0e08; font-weight: 600; }
  .slider { display: grid; gap: 8px; margin-top: 18px; max-width: 520px; }
  .slider input { accent-color: var(--ember); width: 100%; }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(320px, 100%), 1fr)); gap: 16px; align-items: start; }
  .kv, .temps { list-style: none; padding: 0; margin: 0; display: grid; gap: 6px; font-size: 0.9rem; }
  .kv li { display: flex; justify-content: space-between; gap: 12px; border-bottom: 1px dashed var(--panel-2); padding: 2px 0; }
  .kv li span { color: var(--muted); }
  .kv li b { text-align: right; font-weight: 500; }
  .temps li { display: grid; grid-template-columns: 1fr 120px auto; gap: 10px; align-items: center; }
  .bar { height: 6px; border-radius: 3px; background: var(--panel-2); overflow: hidden; }
  .bar span { display: block; height: 100%; background: var(--ok); }
  .bar span.hot { background: var(--warn); }
  details { margin-top: 12px; }
  summary { cursor: pointer; color: var(--muted); font-size: 0.85rem; }
  .limits { display: grid; gap: 6px; margin: 10px 0; }
  .limits label { display: grid; grid-template-columns: 1fr 80px 24px; gap: 8px; align-items: center; font-size: 0.9rem; }
  .limits input { font: inherit; background: var(--panel-2); color: var(--text); border: 1px solid var(--line); border-radius: 8px; padding: 4px 8px; }
  .blocked { margin-top: 14px; padding: 12px 14px; border: 1px solid #5a4a1f; border-radius: 12px; background: rgba(255, 204, 77, 0.06); color: var(--warn); font-size: 0.9rem; line-height: 1.5; }
  .onstart { display: flex; gap: 10px; align-items: center; font-size: 0.9rem; color: var(--muted); margin-top: 10px; }
  .onstart select { font: inherit; background: var(--panel-2); color: var(--text); border: 1px solid var(--line); border-radius: 8px; padding: 4px 8px; }
  .note { border-color: #5a4a1f; background: linear-gradient(180deg, rgba(255, 204, 77, 0.05), var(--panel)); }
  .note ul { margin: 0; padding-left: 18px; display: grid; gap: 8px; line-height: 1.5; }
</style>
