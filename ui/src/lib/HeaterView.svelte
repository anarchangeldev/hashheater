<script lang="ts">
  import Flame from './Flame.svelte'
  import { comparisons, fmtDuration, fmtWorkStat } from './fun'
  import type { ProviderStatus, Reading, Snapshot } from './types'

  import { ApiError, getToken, observeRoom, setActivity, startProvider } from './api'

  let { snap, baseC, live }: { snap: Snapshot | null; baseC: number; live: boolean } = $props()

  const MODE_ICON: Record<string, string> = { heat: '🔥', science: '🧬', mining: '⛏️' }
  /** What the workload is doing right now, for a line under the big number. */
  const working = $derived.by(() => {
    const wl = snap?.workload
    if (!wl || wl.mode === 'off') return null
    const mi = wl.modes?.find((x) => x.mode === wl.mode)
    const first = (wl.stats ?? mi?.stats ?? [])[0]
    const parts = [`${MODE_ICON[wl.mode] ?? ''} ${wl.workload ?? (wl.mode === 'heat' ? 'Heat load' : wl.mode)}`.trim()]
    if (wl.state !== 'running') parts.push(wl.state)
    else if (first) {
      const f = fmtWorkStat(first.id, first.value, first.unit)
      parts.push(`${f.value} ${f.unit}`.trim())
    } else if (wl.mode === 'heat') parts.push(`${wl.intensity_pct} %`)
    return { mode: wl.mode, state: wl.state, text: parts.join(' · ') }
  })

  // Clicking an unavailable sensor source offers to start or install it.
  let provOpen = $state<string | null>(null)
  let provBusy = $state(false)
  let provMsg = $state<{ ok: boolean; text: string } | null>(null)
  async function startProv(id: string) {
    provBusy = true
    provMsg = null
    try {
      if (!getToken()) throw new ApiError(401, 'open HashHeater on this machine to start it')
      await startProvider(id)
      provMsg = { ok: true, text: 'Started — its sensors show up within about 30 seconds.' }
    } catch (e) {
      provMsg = { ok: false, text: e instanceof ApiError ? e.message : String(e) }
    } finally {
      provBusy = false
    }
  }
  const isOff = (p: ProviderStatus) => p.availability.state !== 'available'
  const provTip = (p: ProviderStatus) =>
    p.availability.state === 'unavailable'
      ? `${p.availability.reason}${p.availability.hint ? ' — ' + p.availability.hint : ''}${p.action ? ' (click for options)' : ''}`
      : 'available'
  const openProv = $derived(snap?.providers.find((p) => p.id === provOpen && isOff(p)) ?? null)
  $effect(() => {
    // Close the panel once the source is available.
    if (provOpen && snap?.providers.find((p) => p.id === provOpen)?.availability.state === 'available') provOpen = null
  })

  // "It's actually X °C in here" — a one-off correction, not a setting.
  let correcting = $state(false)
  let observed = $state<number | null>(null)
  let correctMsg = $state('')

  function startCorrect() {
    observed = snap ? Math.round(snap.room.current_c * 10) / 10 : 21
    correctMsg = ''
    correcting = true
  }

  let activityBusy = $state(false)
  async function toggleActivity(key: 'airing' | 'space_heater' | 'cat') {
    if (!snap?.room.activity) return
    await changeActivity({ [key]: !snap.room.activity[key] })
  }
  const watts = (src: string) => snap?.room.heat_sources?.find((h) => h.source === src)?.watts ?? 0
  async function changeActivity(change: Parameters<typeof setActivity>[0]) {
    if (!snap?.room.activity || !getToken()) {
      correctMsg = 'Add the API token in Settings first.'
      return
    }
    activityBusy = true
    correctMsg = ''
    try {
      await setActivity(change)
    } catch (e) {
      correctMsg = `Failed: ${e}`
    } finally {
      activityBusy = false
    }
  }

  async function sendCorrect() {
    if (observed == null || !Number.isFinite(observed)) return
    if (!getToken()) {
      correctMsg = 'Add the API token in Settings first.'
      return
    }
    try {
      await observeRoom(observed)
      correcting = false
      correctMsg = `Thanks — set to ${observed.toFixed(1)} °C. The model learns from one typed a few hours after the last, or after a change to the room or its weather.`
      setTimeout(() => (correctMsg = ''), 4000)
    } catch (e) {
      correctMsg = e instanceof ApiError && e.status === 401 ? 'Wrong API token — check Settings.' : `Failed: ${e}`
    }
  }

  const w = (r: Reading | null | undefined) => (r ? Math.round(r.value) : null)
  const est = (r: Reading | null | undefined) => r?.quality === 'estimated'
  const tempClass = (c: number | undefined) => (c == null ? '' : c >= 85 ? 'hot' : c >= 75 ? 'warm' : '')

  const heatW = $derived(snap?.heat.heat_w.value ?? 0)
  const intensity = $derived(heatW / 500)
  const exhaustC = $derived(snap && snap.heat.exhaust_delta_k != null ? snap.room.current_c + snap.heat.exhaust_delta_k : null)
  const progress = $derived.by(() => {
    if (!snap) return 0
    const { current_c, target_c } = snap.room
    const span = target_c - baseC
    return span <= 0 ? 1 : Math.max(0, Math.min(1, (current_c - baseC) / span))
  })
</script>

<div>
  {#if snap}
    <section class="hero">
      <Flame {intensity} />
      <div class="hero-text">
        <div class="label">Heating your room with</div>
        <div class="big num">{Math.round(heatW)}<span class="unit">W</span>{#if est(snap.heat.heat_w)}<span class="est">est.</span>{/if}</div>
        <div class="breakdown muted num">
          {#if snap.heat.rest_w.quality === 'measured'}whole computer {w(snap.heat.components_w)} W{:else}components {w(snap.heat.components_w)} W · rest ~{w(snap.heat.rest_w)} W{/if} · PSU loss ~{w(snap.heat.psu_loss_w)} W
        </div>
        {#if working}
          <a class="working" href="#workload/{working.mode}">
            <span class={['dot', working.state]}></span>{working.text}
          </a>
        {/if}
      </div>
    </section>

    <section class="grid">
      <article class="card">
        <h3>💨 Exhaust air</h3>
        {#if exhaustC != null}
          <div class="value num">{exhaustC.toFixed(1)} °C</div>
          <div class="muted">+{snap.heat.exhaust_delta_k?.toFixed(1)} °C above room{snap.heat.airflow_cfm ? ` · ~${Math.round(snap.heat.airflow_cfm)} CFM` : ''}</div>
        {:else}
          <div class="muted">airflow unknown</div>
        {/if}
      </article>

      <article class="card room">
        <h3>🏠 Room</h3>
        <div class="value num">{snap.room.current_c.toFixed(1)}{#if snap.room.doubt_c != null}<span class="muted small" title="An estimate: nine times out of ten the room is within this. A 📍 Correct makes it smaller.">&nbsp;± {snap.room.doubt_c.toFixed(1)}</span>{/if} °C <span class="muted small">→ {snap.room.target_c.toFixed(1)} °C</span></div>
        <div class="bar"><div class="fill" style="width: {progress * 100}%"></div></div>
        <div class="muted">
          {#if snap.forecast.time_to_target_s == null && snap.room.current_c > snap.forecast.equilibrium_c + 0.3}
            At this power the room cools to {snap.forecast.equilibrium_c.toFixed(1)} °C — below the target. Get a blanket 🧣
          {:else if snap.forecast.time_to_target_s == null}
            Can't reach target at this power — max {snap.forecast.equilibrium_c.toFixed(1)} °C. Get a blanket 🧣
          {:else if snap.forecast.time_to_target_s === 0}
            Target reached 🎉
          {:else}
            Target in <b>{fmtDuration(snap.forecast.time_to_target_s)}</b> · max {snap.forecast.equilibrium_c.toFixed(1)} °C
          {/if}
        </div>
        <div class="muted small">
          {snap.room.width_m} × {snap.room.length_m} × {snap.room.height_m} m ·
          {(snap.room.width_m * snap.room.length_m * snap.room.height_m).toFixed(1)} m³ · τ {snap.forecast.time_constant_h.toFixed(1)} h{snap.room.name ? ` · ${snap.room.name}` : ''} · <a class="edit" href="#room/walls" title="Walls, windows and what's behind them">edit room</a>
        </div>
        {#if snap.room.sensor_estimate}
          <div class="muted small est-line">
            {#if snap.room.sensor_estimate.room_c != null}
              ≈ {snap.room.sensor_estimate.room_c.toFixed(1)} °C from {snap.room.sensor_estimate.label} (estimate, calibrated {snap.room.sensor_estimate.calibrations}×)
            {:else}
              Sensor {snap.room.sensor_estimate.label} reads {snap.room.sensor_estimate.sensor_c.toFixed(1)} °C — calibrate it with 📍 Correct
            {/if}
          </div>
        {/if}
        {#if live}
          {#if correcting}
            <form class="correct" onsubmit={(e) => { e.preventDefault(); sendCorrect() }}>
              <span class="muted small">It's actually</span>
              <input type="number" step="0.1" min="-30" max="50" bind:value={observed} />
              <span class="muted small">°C</span>
              <button type="submit">Set</button>
              <button type="button" class="ghost" onclick={() => (correcting = false)}>Cancel</button>
            </form>
          {:else}
            <button class="link" onclick={startCorrect} title="Tell HashHeater the real room temperature right now">📍 Correct</button>
          {/if}
          {#if correctMsg}<div class="small note">{correctMsg}</div>{/if}
          {#if snap.room.uncertain_after_h != null}
            <div class="small note">≈ A guess: HashHeater was off or asleep for {Math.round(snap.room.uncertain_after_h)} h. A 📍 Correct sets it right and teaches the model.</div>
          {:else if snap.room.ask_correction}
            <div class="small muted">A 📍 Correct now would help the model learn your room.</div>
          {/if}
          {#if snap.room.learned && Math.abs(snap.room.learned.offset_c) >= 0.1}
            <div class="small muted" title="Each 📍 correction teaches the model; the forecast includes this">
              Learned from {snap.room.learned.corrections} correction{snap.room.learned.corrections === 1 ? '' : 's'}: the room settles
              {Math.abs(snap.room.learned.offset_c).toFixed(1)} °C {snap.room.learned.offset_c > 0 ? 'warmer' : 'colder'} than its description suggests.
            </div>
          {/if}
          {#if snap.room.outdoor_source === 'weather' && snap.room.outdoor_c != null}
            <div class="small muted">Outdoors {snap.room.outdoor_c.toFixed(1)} °C (weather)</div>
          {/if}
          {#if snap.room.away}
            <div class="small muted">Away: this machine heats no room right now (Settings → Room).</div>
          {:else if snap.room.peers?.length}
            <div class="small muted">Also heating this room: {snap.room.peers.map((p) => `${p.name} ${Math.round(p.heat_w)} W`).join(', ')}</div>
          {:else if watts('fleet') >= 1}
            <div class="small muted">🖥️ Other computers in this room +{Math.round(watts('fleet'))} W</div>
          {/if}
          {#if snap.room.activity}
            <div class="acts">
              <button class={['act', { on: snap.room.activity.airing }]} disabled={activityBusy} onclick={() => toggleActivity('airing')} title="A window is wide open — the model counts the extra heat loss and the log notes it for calibration">🪟 {snap.room.activity.airing ? 'Airing…' : 'Airing'}</button>
              <button class={['act', { on: snap.room.activity.space_heater }]} disabled={activityBusy} onclick={() => toggleActivity('space_heater')} title="Your portable heater is running — its power is added to the room's heat">🔥 Space heater{snap.room.activity.space_heater && watts('space_heater') ? ` +${Math.round(watts('space_heater'))} W` : ''}</button>
              <span class="people" title="People in the room warm it too (~70 W each, sitting). Only your fleet sees it: not in metrics, hidden from other computers on the network.">
                🧑
                {#each [0, 1, 2, 3] as n}
                  <button class={['act', 'num', { on: (snap.room.activity.people ?? 0) === n || (n === 3 && (snap.room.activity.people ?? 0) > 3) }]} disabled={activityBusy} onclick={() => changeActivity({ people: n === 3 ? Math.max(3, snap?.room.activity?.people ?? 0) : n })}>{n === 3 ? '3+' : n}</button>
                {/each}
              </span>
              <button class={['cat-toggle', { on: snap.room.activity.cat }]} disabled={activityBusy} onclick={() => toggleActivity('cat')} aria-label="Cat in the room" title={snap.room.activity.cat ? 'Cat counted in the model — click to remove' : 'Is the cat here? (it counts, a little)'}>🐈</button>
            </div>
            {#if snap.room.activity.cat}
              <div class="small cat-line">🐈 Cat +{Math.round(watts('cat'))} W (counted in the model)</div>
            {/if}
            {#if (snap.room.activity.people ?? 0) > 0}
              <div class="small muted">🧑 {snap.room.activity.people} {snap.room.activity.people === 1 ? 'person' : 'people'} +{Math.round(watts('people'))} W</div>
            {/if}
          {/if}
        {/if}
      </article>

      <article class="card">
        <h3>✨ That's like…</h3>
        <ul class="fun">
          {#each comparisons(heatW) as c}
            <li><span>{c.icon}</span>{c.text}</li>
          {/each}
        </ul>
      </article>
    </section>

    <section class="devices">
      {#each snap.devices.filter((d) => d.kind === 'cpu' || d.kind === 'gpu') as d (d.id)}
        <article class="card device">
          <div class="dev-head">
            <span class="kind">{d.kind.toUpperCase()}</span>
            <span class="name">{d.name}</span>
          </div>
          <div class="stats num">
            {#if d.power_w}<div><small>power</small><b>{w(d.power_w)} W</b>{#if est(d.power_w)}<span class="est">est.</span>{/if}</div>{/if}
            {#if d.temp_c}<div class={tempClass(d.temp_c.value)}><small>temp</small><b>{w(d.temp_c)} °C</b></div>{/if}
            {#if d.load_pct != null}<div><small>load</small><b>{Math.round(d.load_pct)} %</b></div>{/if}
            {#if d.fan_pct != null}<div><small>fan</small><b>{Math.round(d.fan_pct)} %</b></div>{/if}
          </div>
          {#if d.power_limit_w && d.power_w}
            <div class="bar thin"><div class="fill" style="width: {Math.min(100, (d.power_w.value / d.power_limit_w) * 100)}%"></div></div>
            <div class="muted small">{Math.round(d.power_w.value)} / {Math.round(d.power_limit_w)} W limit</div>
          {/if}
        </article>
      {/each}
    </section>

    <section class="providers">
      {#each snap.providers as p (p.id)}
        {#if isOff(p) && p.action && live}
          <button class={['prov', 'off', 'fix', { open: provOpen === p.id }]} title={provTip(p)} onclick={() => (provOpen = provOpen === p.id ? null : p.id)}>
            ○ {p.label}
          </button>
        {:else}
          <span class={['prov', { off: isOff(p) }]} title={provTip(p)}>{isOff(p) ? '○' : '●'} {p.label}</span>
        {/if}
      {/each}
    </section>
    {#if openProv?.action}
      <div class="prov-panel" role="dialog" aria-label={openProv.label}>
        <p>{openProv.availability.state === 'unavailable' ? openProv.availability.reason : ''}.</p>
        {#if openProv.action.kind === 'start'}
          <button class="primary" disabled={provBusy} onclick={() => startProv(openProv!.id)}>{provBusy ? 'Waiting for Windows…' : openProv.action.label}</button>
          {#if openProv.action.note}<p class="muted small">{openProv.action.note}</p>{/if}
        {:else}
          <a class="primary" href={openProv.action.url} target="_blank" rel="noopener noreferrer">{openProv.action.label} ↗</a>
        {/if}
        {#if provMsg}<p class={provMsg.ok ? 'good small' : 'bad small'}>{provMsg.text}</p>{/if}
      </div>
    {/if}
  {/if}
</div>

<style>
  .hero { display: flex; align-items: flex-end; gap: 32px; padding: 32px 8px 24px; }
  .label { color: var(--muted); }
  .big { font-size: 5rem; font-weight: 800; line-height: 1; background: linear-gradient(180deg, var(--ember-2), var(--ember)); -webkit-background-clip: text; background-clip: text; color: transparent; }
  .unit { font-size: 2rem; margin-left: 6px; }
  .big .est { font-size: 0.9rem; font-weight: 500; -webkit-text-fill-color: var(--muted); color: var(--muted); margin-left: 10px; vertical-align: super; }
  .breakdown { margin-top: 8px; font-size: 0.9rem; }
  .working { display: inline-flex; align-items: center; gap: 8px; margin-top: 10px; padding: 4px 12px; border-radius: 999px; border: 1px solid var(--line); color: var(--text); text-decoration: none; font-size: 0.9rem; }
  .working:hover { border-color: var(--ember); }
  .working .dot { width: 8px; height: 8px; border-radius: 50%; background: var(--muted); }
  .working .dot.running { background: #4caf50; }
  .working .dot.paused { background: #e0a030; }
  .working .dot.failed { background: #e05050; }
  .edit { color: var(--muted); }
  .edit:hover { color: var(--ember); }

  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(260px, 100%), 1fr)); gap: 16px; }
  .value { font-size: 1.9rem; font-weight: 700; margin-bottom: 4px; }
  .small { font-size: 0.8rem; }
  .room .muted { margin-top: 6px; }
  .room { position: relative; }
  .link { position: absolute; top: 14px; right: 16px; font: inherit; font-size: 0.8rem; color: var(--muted); background: none; border: 1px solid var(--line); border-radius: 999px; padding: 3px 10px; cursor: pointer; }
  .link:hover { color: var(--text); }
  .correct { display: flex; align-items: center; gap: 6px; margin-top: 10px; flex-wrap: nowrap; }
  .correct button { white-space: nowrap; }
  .correct input { width: 64px; min-width: 0; font: inherit; color: var(--text); background: var(--panel-2); border: 1px solid var(--line); border-radius: 8px; padding: 4px 8px; }
  .correct button { font: inherit; font-size: 0.85rem; color: var(--text); background: var(--panel-2); border: 1px solid var(--line); border-radius: 999px; padding: 4px 12px; cursor: pointer; }
  .correct button.ghost { background: none; color: var(--muted); }
  .note { color: var(--ok); margin-top: 6px; }
  .est-line { margin-top: 6px; }
  .people { display: inline-flex; align-items: center; gap: 4px; }
  .act.num { min-width: 34px; padding-left: 8px; padding-right: 8px; }
  .cat-toggle { background: none; border: 1px solid transparent; border-radius: 8px; padding: 2px 6px; font-size: 1.05rem; opacity: 0.3; cursor: pointer; filter: grayscale(1); }
  .cat-toggle:hover { opacity: 0.7; }
  .cat-toggle.on { opacity: 1; filter: none; border-color: var(--ember-2); }
  .cat-line { color: var(--ember-2); margin-top: 6px; }
  .acts { display: flex; gap: 8px; margin-top: 12px; flex-wrap: wrap; }
  .act { font: inherit; font-size: 0.8rem; color: var(--muted); background: none; border: 1px solid var(--line); border-radius: 999px; padding: 4px 12px; cursor: pointer; }
  .act:hover { color: var(--text); }
  .act.on { color: #1a0e08; background: var(--ember-2); border-color: var(--ember-2); font-weight: 600; }

  .bar { height: 8px; border-radius: 99px; background: var(--panel-2); overflow: hidden; margin: 10px 0 4px; }
  .bar.thin { height: 5px; }
  .fill { height: 100%; background: linear-gradient(90deg, var(--cold), var(--ember-2), var(--ember)); transition: width 1s ease; }

  .fun { list-style: none; margin: 0; padding: 0; display: grid; gap: 6px; }
  .fun span { display: inline-block; width: 1.6em; }

  .devices { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(320px, 100%), 1fr)); gap: 16px; margin-top: 16px; }
  .dev-head { display: flex; align-items: center; gap: 10px; margin-bottom: 12px; }
  .kind { font-size: 0.7rem; font-weight: 700; letter-spacing: 0.08em; color: var(--ember); border: 1px solid var(--line); padding: 2px 8px; border-radius: 6px; }
  .name { font-weight: 600; }
  .stats { display: flex; gap: 22px; }
  .stats div { display: flex; flex-direction: column; }
  .stats small { color: var(--muted); font-size: 0.75rem; }
  .stats b { font-size: 1.3rem; }
  .stats .warm b { color: var(--warn); }
  .stats .hot b { color: #ff5a5a; }

  .providers { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 20px; }
  button.prov { font: inherit; cursor: pointer; }
  .prov.fix { border-style: dashed; cursor: pointer; }
  .prov.fix:hover, .prov.fix.open { border-color: var(--ember-2); color: var(--text); }
  .prov-panel { margin-top: 10px; padding: 12px 14px; background: var(--panel); border: 1px solid var(--line); border-radius: 12px; max-width: 520px; }
  .prov-panel .primary { display: inline-block; font: inherit; font-weight: 600; text-decoration: none; background: linear-gradient(180deg, var(--ember-2), var(--ember)); border: none; color: #1a0e08; border-radius: 999px; padding: 6px 16px; cursor: pointer; }
  .prov-panel .primary:disabled { opacity: 0.6; cursor: default; }
  .good { color: var(--ok); }
  .bad { color: var(--warn, #ffcc4d); }
  .prov-panel p { margin: 0 0 10px; }
  .prov-panel .small { margin: 10px 0 0; }
  .prov { font-size: 0.8rem; color: var(--ok); background: var(--panel); border: 1px solid var(--line); padding: 4px 10px; border-radius: 999px; cursor: help; }
  .prov.off { color: var(--muted); }

  @media (max-width: 640px) {
    .hero { flex-direction: column; align-items: center; text-align: center; }
    .big { font-size: 3.5rem; }
  }
</style>
