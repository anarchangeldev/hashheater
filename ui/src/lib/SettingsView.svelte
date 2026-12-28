<script lang="ts">
  import { onMount } from 'svelte'
  import { ApiError, fromCore, getConfig, getToken, putConfig, setToken, toCore, tokenFromApp, type CoreConfig } from './api'
  import { resetSettings, saveSettings, settings, DEFAULTS } from './settings.svelte'
  import { checkUpdate, installUpdate, isDesktop } from './desktop'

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

  let { live, version }: { live: boolean; version: string | null } = $props()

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
      <label>Room without the PC <span><input type="number" min="-20" max="35" step="0.5" bind:value={settings.base_c} /> °C</span></label>
      <label>Target <span><input type="number" min="5" max="35" step="0.5" bind:value={settings.target_c} /> °C</span></label>
    </div>
    <p class="muted small">"Without the PC" is a starting guess, not a fixed truth. Use <b>📍 Correct</b> on the Room card to tell HashHeater the real temperature right now.</p>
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
    <p class="muted">HashHeater <b class="num">{version ?? 'demo'}</b></p>
    <p class="muted small">Open source (MIT) · <a href="https://github.com/anarchangeldev/hashheater" target="_blank" rel="noreferrer">github.com/anarchangeldev/hashheater</a></p>
    {#if isDesktop()}
      <div class="row upd">
        <button onclick={check} disabled={checking}>{checking ? 'Checking…' : 'Check for updates'}</button>
        {#if updateVersion}<button class="go" onclick={install}>Install {updateVersion} and restart</button>{/if}
      </div>
      {#if updateMsg}<p class="muted small">{updateMsg}</p>{/if}
      <p class="muted small">Updates are signed; the app only installs packages signed with the HashHeater key.</p>
    {/if}
  </section>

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
