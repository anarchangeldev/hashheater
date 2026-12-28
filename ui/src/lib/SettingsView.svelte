<script lang="ts">
  import { onMount } from 'svelte'
  import { ApiError, fromCore, getConfig, getToken, putConfig, setToken, toCore, tokenFromApp, type CoreConfig } from './api'
  import { resetSettings, saveSettings, settings, DEFAULTS, type Boundary, type BoundaryKind } from './settings.svelte'

  // Typical U-values, W/(m²·K). Rough guides; calibration refines the room later.
  const PRESETS: { group: string; kind: BoundaryKind; name: string; u: number }[] = [
    { group: 'Window', kind: 'outdoor', name: 'Window — single glazing', u: 5.0 },
    { group: 'Window', kind: 'outdoor', name: 'Window — old double glazing', u: 2.8 },
    { group: 'Window', kind: 'outdoor', name: 'Window — modern double glazing', u: 1.3 },
    { group: 'Window', kind: 'outdoor', name: 'Window — triple glazing', u: 0.8 },
    { group: 'Outer wall', kind: 'outdoor', name: 'Outer wall — stone/brick, uninsulated', u: 1.5 },
    { group: 'Outer wall', kind: 'outdoor', name: 'Outer wall — older, some insulation', u: 0.8 },
    { group: 'Outer wall', kind: 'outdoor', name: 'Outer wall — modern insulated', u: 0.3 },
    { group: 'Floor/ceiling', kind: 'unheated', name: 'Floor over cellar — uninsulated', u: 1.2 },
    { group: 'Floor/ceiling', kind: 'unheated', name: 'Floor over cellar — insulated', u: 0.4 },
    { group: 'Floor/ceiling', kind: 'unheated', name: 'Ceiling to cold attic', u: 0.8 },
    { group: 'Floor/ceiling', kind: 'heated', name: 'Ceiling/floor to a heated flat', u: 1.5 },
    { group: 'Inner wall', kind: 'heated', name: 'Wall to a heated room', u: 1.5 },
    { group: 'Inner wall', kind: 'unheated', name: 'Wall to an unheated stairwell', u: 1.2 },
  ]
  const KIND_LABEL: Record<BoundaryKind, string> = { outdoor: 'outdoors', unheated: 'unheated space', heated: 'heated space' }
  let presetPick = $state('')

  function addBoundary() {
    const p = PRESETS.find((x) => x.name === presetPick)
    if (!p) return
    const g = settings.room
    // Sensible first area guesses from the room size; edit them.
    const area = p.group === 'Window' ? 2 : p.group === 'Floor/ceiling' ? g.width_m * g.length_m : g.width_m * g.height_m
    settings.boundaries = [...settings.boundaries, { name: p.name, kind: p.kind, area_m2: Math.round(area * 10) / 10, u_value: p.u }]
    presetPick = ''
    changed()
  }
  function removeBoundary(i: number) {
    settings.boundaries = settings.boundaries.filter((_: Boundary, j: number) => j !== i)
    changed()
  }
  const totalUA = $derived(settings.boundaries.reduce((s: number, b: Boundary) => s + b.area_m2 * b.u_value, 0))
  import { checkUpdate, installUpdate, isDesktop, openDataFolder, openInBrowser } from './desktop'

  // Developer mode: click the version 5 times.
  const DEV_KEY = 'hashheater.dev'
  let devMode = $state(localStorage.getItem(DEV_KEY) === '1')
  let clicks = 0
  let clickTimer: ReturnType<typeof setTimeout> | undefined
  function versionClick() {
    clicks += 1
    clearTimeout(clickTimer)
    clickTimer = setTimeout(() => (clicks = 0), 1500)
    if (clicks >= 5) {
      clicks = 0
      devMode = !devMode
      localStorage.setItem(DEV_KEY, devMode ? '1' : '0')
    }
  }
  function open(path: string) {
    if (isDesktop()) openInBrowser(path)
    else window.open(path, '_blank', 'noopener')
  }
  const DEV_LINKS = [
    { path: '/metrics', label: 'Prometheus metrics' },
    { path: '/api/snapshot', label: 'Snapshot (JSON)' },
    { path: '/api/fleet', label: 'Fleet (JSON)' },
    { path: '/api/config', label: 'Config (JSON)' },
    { path: '/api/events?limit=50', label: 'Event log (JSON)' },
    { path: '/api/history?series=heat_w', label: 'Heat history (JSON)' },
  ]

  let updateMsg = $state('')
  let updateVersion = $state<string | null>(null)
  let checking = $state(false)
  async function check() {
    checking = true
    updateMsg = ''
    try {
      const u = await checkUpdate()
      updateVersion = u.available ? u.version : null
      updateMsg = u.available ? `HashHeater ${u.version} is available.` : `You're up to date (${u.current}).`
    } catch (e) {
      updateMsg = `Couldn't check for updates: ${e}`
    } finally {
      checking = false
    }
  }
  async function install() {
    updateMsg = 'Downloading and verifying…'
    try {
      await installUpdate()
    } catch (e) {
      updateMsg = `Update failed: ${e}`
    }
  }

  import type { Snapshot } from './types'
  let { live, version, snap }: { live: boolean; version: string | null; snap: Snapshot | null } = $props()

  /** Temperature sensors that could stand in for the room (not CPU/GPU dies). */
  const sensorChoices = $derived(
    (snap?.devices ?? [])
      .filter((d) => d.kind === 'board' || d.kind === 'storage')
      .flatMap((d) =>
        (d.sensors ?? [])
          .filter((s) => s.kind === 'temperature')
          .map((s) => ({ id: s.id, label: `${s.label} · ${d.name}`, value: s.value })),
      )
      .sort((a, b) => a.value - b.value),
  )

  const volume = $derived(settings.room.width_m * settings.room.length_m * settings.room.height_m)
  type State = 'idle' | 'saving' | 'saved' | 'local' | 'needs-token' | 'error'
  let saveState = $state<State>('idle')
  let error = $state('')
  let tokenInput = $state('')
  let hasToken = $state(Boolean(getToken()))
  let core: CoreConfig | null = null
  let timer: ReturnType<typeof setTimeout> | undefined
  let flash: ReturnType<typeof setTimeout> | undefined

  async function loadFromCore() {
    try {
      core = await getConfig()
      Object.assign(settings, fromCore(core))
      saveSettings()
    } catch {
      core = null
    }
  }

  onMount(() => {
    if (live) loadFromCore()
  })
  $effect(() => {
    if (live && !core) loadFromCore()
  })

  async function push() {
    if (!live || !core) {
      saveState = 'local'
      return
    }
    if (!getToken()) {
      saveState = 'needs-token'
      return
    }
    saveState = 'saving'
    try {
      core = await putConfig(toCore(settings, core))
      saveState = 'saved'
      clearTimeout(flash)
      flash = setTimeout(() => (saveState = 'idle'), 1500)
    } catch (e) {
      if (e instanceof ApiError && e.status === 401) {
        saveState = 'needs-token'
      } else {
        saveState = 'error'
        error = e instanceof Error ? e.message : String(e)
      }
    }
  }

  function changed() {
    saveSettings()
    clearTimeout(timer)
    timer = setTimeout(push, 400)
  }

  function saveToken() {
    setToken(tokenInput)
    hasToken = Boolean(getToken())
    tokenInput = ''
    push()
  }

  function reset() {
    resetSettings()
    changed()
  }
</script>

<div class="settings" oninput={changed} onchange={changed}>
  <section class="card">
    <h3>🏠 Room</h3>
    <div class="row">
      <label>Width <span><input type="number" min="0.5" max="50" step="0.1" bind:value={settings.room.width_m} /> m</span></label>
      <label>Length <span><input type="number" min="0.5" max="50" step="0.1" bind:value={settings.room.length_m} /> m</span></label>
      <label>Height <span><input type="number" min="1.5" max="10" step="0.1" bind:value={settings.room.height_m} /> m</span></label>
    </div>
    <p class="muted spaced">{volume.toFixed(1)} m³ of air · {(settings.room.width_m * settings.room.length_m).toFixed(1)} m² floor</p>

    <div class="row">
      <label>Insulation
        <select bind:value={settings.insulation}>
          <option value="poor">Poor — old windows, draughts</option>
          <option value="average">Average</option>
          <option value="good">Good — modern, well sealed</option>
        </select>
      </label>
      <label>Construction
        <select bind:value={settings.construction}>
          <option value="light">Light — drywall, little furniture</option>
          <option value="medium">Medium</option>
          <option value="heavy">Heavy — brick/concrete, lots of stuff</option>
        </select>
      </label>
    </div>
    <p class="muted small">Only a first guess. With calibration HashHeater learns your room from measurements.</p>
  </section>

  <section class="card">
    <h3>🌡️ Temperatures</h3>
    <div class="row">
      {#if settings.boundaries.length}
        <div class="field">Room without the PC <span class="computed">computed from the walls and surroundings below</span></div>
      {:else}
        <label>Room without the PC <span><input type="number" min="-20" max="35" step="0.5" bind:value={settings.base_c} /> °C</span></label>
      {/if}
      <label>Target <span><input type="number" min="5" max="35" step="0.5" bind:value={settings.target_c} /> °C</span></label>
    </div>
    <p class="muted small">"Without the PC" is a starting guess, not a fixed truth. Use <b>📍 Correct</b> on the Room card to tell HashHeater the real temperature right now.</p>
  </section>

  <section class="card">
    <h3>🧱 Walls, windows and surroundings</h3>
    <p class="muted small">Describe what's around the room: windows, outer walls, the floor over a cellar, a heated flat above… HashHeater then works out the heat loss and where the room settles without the PC, instead of the guesses above.</p>
    {#if settings.boundaries.length}
      <table class="bounds">
        <thead><tr><th>Surface</th><th>Behind it</th><th>Area m²</th><th>U W/m²K</th><th></th></tr></thead>
        <tbody>
          {#each settings.boundaries as b, i (i)}
            <tr>
              <td><input class="name" maxlength="60" bind:value={b.name} /></td>
              <td>
                <select bind:value={b.kind}>
                  <option value="outdoor">outdoors</option>
                  <option value="unheated">unheated space</option>
                  <option value="heated">heated space</option>
                </select>
              </td>
              <td><input type="number" min="0" max="500" step="0.1" bind:value={b.area_m2} /></td>
              <td><input type="number" min="0" max="10" step="0.1" bind:value={b.u_value} /></td>
              <td><button class="x" title="Remove" onclick={() => removeBoundary(i)}>✕</button></td>
            </tr>
          {/each}
        </tbody>
      </table>
      <p class="muted small">Loss through these surfaces: {totalUA.toFixed(0)} W/K, plus air exchange.</p>
    {/if}
    <div class="row add">
      <select bind:value={presetPick}>
        <option value="">Add a surface…</option>
        {#each ['Window', 'Outer wall', 'Floor/ceiling', 'Inner wall'] as g (g)}
          <optgroup label={g}>
            {#each PRESETS.filter((p) => p.group === g) as p (p.name)}
              <option value={p.name}>{p.name} (U {p.u}, {KIND_LABEL[p.kind]})</option>
            {/each}
          </optgroup>
        {/each}
      </select>
      <button onclick={addBoundary} disabled={!presetPick}>Add</button>
    </div>
    <div class="row">
      <label>Outdoors <span><input type="number" min="-50" max="50" step="0.5" bind:value={settings.surroundings.outdoor_c} /> °C</span></label>
      <label>Unheated space (cellar…) <span><input type="number" min="-50" max="50" step="0.5" bind:value={settings.surroundings.unheated_c} /> °C</span></label>
      <label>Heated neighbours <span><input type="number" min="-10" max="40" step="0.5" bind:value={settings.surroundings.heated_c} /> °C</span></label>
      <label>Air changes <span><input type="number" min="0" max="20" step="0.1" bind:value={settings.surroundings.air_changes_per_h} /> per h</span></label>
    </div>
    <div class="row">
      <label>Space heater power <span><input type="number" min="0" max="10000" step="50" bind:value={settings.space_heater_w} /> W</span></label>
    </div>
    <p class="muted small">Outdoor temperature from the weather and calibration from your 📍 corrections are coming; until then these are your estimates.</p>
  </section>

  <section class="card">
    <h3>🌡️ Room temperature from a sensor</h3>
    <p class="muted small">No thermometer? Pick a built-in sensor that follows the room (often the coolest board sensor, near the case intake). Every 📍 Correct teaches HashHeater how far it reads from the real room. Always shown as an estimate.</p>
    <div class="row">
      <label>Sensor
        <select class="wide" bind:value={settings.room_sensor_id}>
          <option value={null}>Off</option>
          {#each sensorChoices as c (c.id)}
            <option value={c.id}>{c.label} — {c.value.toFixed(1)} °C now</option>
          {/each}
        </select>
      </label>
    </div>
    {#if !sensorChoices.length}<p class="muted small">No board or drive sensors found. On Windows, run LibreHardwareMonitor with its web server on.</p>{/if}
    {#if snap?.room.sensor_estimate}
      <p class="muted small">{snap.room.sensor_estimate.calibrations ? `Calibrated ${snap.room.sensor_estimate.calibrations}× — reads ${(snap.room.sensor_estimate.sensor_c - (snap.room.sensor_estimate.room_c ?? 0)).toFixed(1)} °C above the room.` : 'Not calibrated yet — use 📍 Correct on the Room card once you know the real temperature.'}</p>
    {/if}
  </section>

  <section class="card">
    <h3>⚡ Electricity</h3>
    <div class="row">
      <label>Price per kWh <span><input type="number" min="0" step="0.01" bind:value={settings.price_per_kwh} /></span></label>
      <label>Currency <input class="short" maxlength="3" bind:value={settings.currency} /></label>
    </div>
    <p class="muted small">Spot prices (ENTSO-E, OTE, aWATTar, Nord Pool…) and time-of-use tariffs are coming.</p>
  </section>

  {#if settings.pc}
    <section class="card">
      <h3>🖥️ This PC</h3>
      <div class="row">
        <label>PSU efficiency <span><input type="number" min="50" max="100" step="1" value={Math.round(settings.pc.psu_efficiency * 100)} oninput={(e) => settings.pc && (settings.pc.psu_efficiency = Number(e.currentTarget.value) / 100)} /> %</span></label>
        <label>Rest of system <span><input type="number" min="0" max="1000" step="5" bind:value={settings.pc.rest_of_system_w} /> W</span></label>
        <label>Case airflow <span><input type="number" min="1" max="2000" step="5" bind:value={settings.pc.case_airflow_cfm} /> CFM</span></label>
      </div>
      <p class="muted small">Detected for this machine. Power supply losses are heat too; "rest" is what no sensor measures (board, RAM, drives, fans). Airflow sets the exhaust air estimate.</p>
    </section>
  {/if}

  {#if live && !tokenFromApp()}
    <section class="card">
      <h3>🔑 API token</h3>
      <p class="muted small">Needed to save settings from a browser. Run <code>hashheater token</code> and paste it here. It stays in this browser only.</p>
      <div class="row">
        <input class="token" type="password" placeholder={hasToken ? 'saved — paste a new one to replace' : 'paste token'} bind:value={tokenInput} oninput={(e) => e.stopPropagation()} />
        <button onclick={saveToken} disabled={!tokenInput}>Save token</button>
      </div>
    </section>
  {/if}

  <section class="card">
    <h3>🌐 Fleet</h3>
    <p class="muted small">See all HashHeaters in your home together. Turn it on or off in the <a href="#fleet">Fleet</a> tab.</p>
  </section>

  <section class="card">
    <h3>ℹ️ About</h3>
    <p class="muted">HashHeater <button class="ver" title={devMode ? 'Developer mode is on' : ''} onclick={versionClick}>{version ?? 'demo'}</button>{#if devMode}<span class="devtag">dev</span>{/if}</p>
    <p class="muted small">Open source (MIT) · <a href="https://github.com/anarchangeldev/hashheater" target="_blank" rel="noreferrer">github.com/anarchangeldev/hashheater</a></p>
    {#if isDesktop()}
      <div class="row upd">
        <button onclick={() => openInBrowser('/')}>Open in browser</button>
      </div>
      <div class="row upd">
        <button onclick={check} disabled={checking}>{checking ? 'Checking…' : 'Check for updates'}</button>
        {#if updateVersion}<button class="go" onclick={install}>Install {updateVersion} and restart</button>{/if}
      </div>
      {#if updateMsg}<p class="muted small">{updateMsg}</p>{/if}
      <p class="muted small">Updates are signed; the app only installs packages signed with the HashHeater key.</p>
    {/if}
  </section>

  {#if devMode}
    <section class="card">
      <h3>🛠️ Developer</h3>
      <div class="row">
        {#each DEV_LINKS as l (l.path)}
          <button onclick={() => open(l.path)}>{l.label}</button>
        {/each}
        {#if isDesktop()}<button onclick={openDataFolder}>Open data folder</button>{/if}
      </div>
      <p class="muted small">Click the version 5 times to hide this again.</p>
    </section>
  {/if}

  <footer>
    <span class={['status', saveState]}>
      {#if saveState === 'saving'}Saving…
      {:else if saveState === 'saved'}Saved ✓
      {:else if saveState === 'local'}Saved in this browser (no HashHeater core running)
      {:else if saveState === 'needs-token'}Not saved to HashHeater — add the API token below
      {:else if saveState === 'error'}Not saved: {error}
      {/if}
    </span>
    <button onclick={reset} disabled={JSON.stringify(settings) === JSON.stringify(DEFAULTS)}>Reset to defaults</button>
  </footer>
</div>

<style>
  .settings { display: grid; gap: 16px; max-width: 760px; padding-top: 16px; }
  .row { display: flex; flex-wrap: wrap; gap: 16px; align-items: flex-end; }
  label { display: flex; flex-direction: column; gap: 6px; font-size: 0.85rem; color: var(--muted); min-width: 150px; }
  label span { display: flex; align-items: center; gap: 6px; color: var(--muted); }
  input, select {
    font: inherit;
    color: var(--text);
    background: var(--panel-2);
    border: 1px solid var(--line);
    border-radius: 10px;
    padding: 8px 10px;
    width: 120px;
  }
  select { width: 260px; }
  input.short { width: 80px; text-transform: uppercase; }
  input.token { width: 340px; }
  input:focus, select:focus { outline: 2px solid var(--ember); outline-offset: 1px; }
  p { margin: 10px 0 0; }
  p.spaced { margin: 10px 0 16px; }
  .small { font-size: 0.8rem; }
  a { color: var(--ember-2); }
  .upd { margin-top: 12px; }
  .bounds { width: 100%; border-collapse: collapse; margin-top: 12px; font-size: 0.85rem; }
  .bounds th { text-align: left; color: var(--muted); font-weight: 500; padding: 0 6px 6px 0; }
  .bounds td { padding: 3px 6px 3px 0; }
  .bounds input, .bounds select { width: 90px; padding: 5px 8px; }
  .bounds input.name { width: 260px; }
  .bounds select { width: 150px; }
  .x { padding: 2px 8px; }
  .computed { color: var(--text); font-size: 0.85rem; padding: 8px 0; }
  .field { display: flex; flex-direction: column; gap: 6px; font-size: 0.85rem; color: var(--muted); }
  .add { margin: 12px 0; }
  .add select { width: 420px; }
  select.wide { width: 460px; }
  button.ver { all: unset; cursor: default; font-weight: 600; font-variant-numeric: tabular-nums; color: var(--text); }
  .devtag { margin-left: 8px; font-size: 0.7rem; color: var(--warn); border: 1px solid #5a4a1f; border-radius: 999px; padding: 1px 8px; }
  button.go { background: linear-gradient(180deg, var(--ember-2), var(--ember)); border: none; color: #1a0e08; font-weight: 600; }
  code { background: var(--panel-2); padding: 1px 6px; border-radius: 6px; }
  footer { display: flex; align-items: center; justify-content: flex-end; gap: 16px; min-height: 32px; }
  button { font: inherit; color: var(--muted); background: none; border: 1px solid var(--line); padding: 6px 14px; border-radius: 999px; cursor: pointer; }
  button:hover:not(:disabled) { color: var(--text); }
  button:disabled { opacity: 0.4; cursor: default; }
  .status { font-size: 0.9rem; }
  .status.saved { color: var(--ok); }
  .status.saving, .status.local { color: var(--muted); }
  .status.needs-token, .status.error { color: var(--warn); }
</style>
