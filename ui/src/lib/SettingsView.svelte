<script lang="ts">
  // Everything that is this machine's own, not the room's.
  import { ApiError, getToken, setToken, tokenFromApp, why } from './api'
  import { isDesktop, openDataFolder, openInBrowser } from './desktop'
  import { form } from './form.svelte'
  import MqttCard from './MqttCard.svelte'
  import SettingsForm from './SettingsForm.svelte'
  import { settings, type Settings } from './settings.svelte'
  import StartWithComputer from './StartWithComputer.svelte'
  import { read, write } from './stored'
  import { check, install, update } from './update.svelte'

  let { live, version }: { live: boolean; version: string } = $props()

  const askToken = $derived(live && !tokenFromApp())
  const cards = $derived([
    { id: 'power', label: 'Electricity' },
    ...(settings.pc ? [{ id: 'pc', label: 'This PC' }] : []),
    ...(askToken ? [{ id: 'token', label: 'Token' }] : []),
    { id: 'fleet', label: 'Fleet' },
    ...(live ? [{ id: 'mqtt', label: 'Home Assistant' }] : []),
    { id: 'about', label: 'About' },
  ])
  /** The same as in the terminal; one set elsewhere stays. */
  const CURRENCIES = ['CZK', 'EUR', 'USD', 'GBP', 'PLN', 'CHF', 'SEK', 'HUF']
  const currencies = $derived(CURRENCIES.includes(settings.currency) ? CURRENCIES : [settings.currency, ...CURRENCIES])
  // Not `pc`: that is what was detected on this machine.
  const EDITS: (keyof Settings)[] = ['price_per_kwh', 'currency']

  // Developer mode: click the version 5 times.
  const DEV_KEY = 'hashheater.dev'
  let devMode = $state(read(DEV_KEY) === '1')
  let clicks = 0
  let clickTimer: ReturnType<typeof setTimeout> | undefined
  function versionClick() {
    clicks += 1
    clearTimeout(clickTimer)
    clickTimer = setTimeout(() => (clicks = 0), 1500)
    if (clicks >= 5) {
      clicks = 0
      devMode = !devMode
      write(DEV_KEY, devMode ? '1' : '0')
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

  let checked = $state('')
  const updateMsg = $derived(update.installing ? 'Downloading and verifying…' : update.error ? `Update failed: ${update.error}` : checked)
  let checking = $state(false)
  async function checkNow() {
    checking = true
    checked = update.error = ''
    try {
      const u = await check()
      checked = u.available ? `HashHeater ${u.version} is available.` : `You're up to date (${u.current}).`
    } catch (e) {
      checked = `Couldn't check for updates: ${e}`
    } finally {
      checking = false
    }
  }

  let tokenInput = $state('')
  let hasToken = $state(Boolean(getToken()))
  let tokenMsg = $state('')
  /** Try the token before relying on it; a wrong one doesn't replace the one that works. */
  async function saveToken() {
    const before = getToken()
    setToken(tokenInput)
    tokenInput = ''
    tokenMsg = 'Checking…'
    try {
      await form.patch({})
      tokenMsg = 'The token works ✓'
      form.push()
    } catch (e) {
      const wrong = e instanceof ApiError && e.status === 401
      if (wrong) setToken(before ?? '')
      tokenMsg = wrong ? e.message : `Saved, but it couldn't be checked: ${why(e)}`
    }
    hasToken = Boolean(getToken())
  }
</script>

<SettingsForm {cards} edits={EDITS} what="electricity">
  <fieldset disabled={!form.ready}>
  <section class="card" id="set-power">
    <h3>⚡ Electricity</h3>
    <div class="row">
      <label>Price per kWh <span><input type="number" step="0.01" bind:value={settings.price_per_kwh} /></span></label>
      <label>Currency
        <select class="short" bind:value={settings.currency}>
          {#each currencies as c (c)}<option>{c}</option>{/each}
        </select>
      </label>
    </div>
  </section>

  {#if settings.pc}
    <section class="card" id="set-pc">
      <h3>🖥️ This PC</h3>
      <div class="row">
        <label>PSU efficiency <span><input type="number" step="1" value={Math.round(settings.pc.psu_efficiency * 100)} oninput={(e) => settings.pc && e.currentTarget.value.trim() && (settings.pc.psu_efficiency = Number(e.currentTarget.value) / 100)} /> %</span></label>
        <label>Rest of system <span><input type="number" step="5" bind:value={settings.pc.rest_of_system_w} /> W</span></label>
        <label>Case airflow <span><input type="number" step="5" bind:value={settings.pc.case_airflow_cfm} /> CFM</span></label>
      </div>
      <p class="muted small">Detected for this machine. Power supply losses are heat too; "rest" is what no sensor measures (board, RAM, drives, fans), and doesn't count where the whole computer is measured, like on a Mac. Airflow sets the exhaust air estimate.</p>
    </section>
  {/if}

  </fieldset>

  {#if askToken}
    <section class="card" id="set-token">
      <h3>🔑 API token</h3>
      <p class="muted small">Needed to save settings from a browser. Run <code>hashheater token</code> and paste it here. It stays in this browser only.</p>
      <div class="row">
        <!-- Not a setting: it must not clear what the last save said. -->
        <input class="token" type="password" placeholder={hasToken ? 'saved — paste a new one to replace' : 'paste token'} bind:value={tokenInput} onchange={(e) => e.stopPropagation()} />
        <button onclick={saveToken} disabled={!tokenInput.trim()}>Save token</button>
      </div>
      {#if tokenMsg}<p class="muted small" role="status">{tokenMsg}</p>{/if}
    </section>
  {/if}

  <section class="card" id="set-fleet">
    <h3>🌐 Fleet</h3>
    <p class="muted small">See all HashHeaters in your home together. Turn it on or off in the <a href="#fleet">Fleet</a> tab.</p>
  </section>

  {#if live}<MqttCard {live} />{/if}

  <section class="card" id="set-about">
    <h3>ℹ️ About</h3>
    <p class="muted">HashHeater <button class="ver" title={devMode ? 'Developer mode is on' : ''} onclick={versionClick}>{version || 'version unknown'}</button>{#if devMode}<span class="devtag">dev</span>{/if}</p>
    <p class="muted small">Open source (MIT) · <a href="https://github.com/anarchangeldev/hashheater" target="_blank" rel="noreferrer">github.com/anarchangeldev/hashheater</a></p>
    {#if isDesktop()}
      <StartWithComputer />
      <div class="row upd">
        <button onclick={() => openInBrowser('/')}>Open in browser</button>
        <button onclick={openDataFolder}>Open data folder</button>
      </div>
      <div class="row upd">
        <button onclick={checkNow} disabled={checking}>{checking ? 'Checking…' : 'Check for updates'}</button>
        {#if update.info?.available}<button class="ember" disabled={update.installing} onclick={install}>Install {update.info.version} and restart</button>{/if}
      </div>
      {#if updateMsg}<p class="muted small">{updateMsg}</p>{/if}
      <p class="muted small">Updates are signed; the app only installs packages signed with the HashHeater key.</p>
    {/if}
  </section>

  {#if devMode}
    <section class="card" id="set-dev">
      <h3>🛠️ Developer</h3>
      <div class="row">
        {#each DEV_LINKS as l (l.path)}
          <button onclick={() => open(l.path)}>{l.label}</button>
        {/each}
      </div>
      <p class="muted small">Click the version 5 times to hide this again.</p>
    </section>
  {/if}
</SettingsForm>

<style>
  select.short { width: 100px; }
  input.token { width: 340px; }
  .upd { margin-top: 12px; }
  button.ver { all: unset; cursor: default; font-weight: 600; font-variant-numeric: tabular-nums; color: var(--text); }
  .devtag { margin-left: 8px; font-size: 0.7rem; color: var(--warn); border: 1px solid #5a4a1f; border-radius: 999px; padding: 1px 8px; }
</style>
