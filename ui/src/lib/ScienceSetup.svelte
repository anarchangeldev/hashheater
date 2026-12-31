<script lang="ts">
  import WorkHistory from './WorkHistory.svelte'
  import {
    ApiError,
    getConfig,
    getScienceStatus,
    getToken,
    patchConfig,
    startProvider,
    type CoreConfig,
    type FoldingDetails,
    type FoldDevices,
    type FoldingSettings,
    type FoldingUnit,
  } from './api'
  import type { Snapshot } from './types'
  import { fmtWorkStat } from './fun'

  let { snap, live }: { snap: Snapshot | null; live: boolean } = $props()

  const DOWNLOAD_URL = 'https://foldingathome.org/start-folding/'
  /** Mirrors HASHHEATER_TEAM in crates/core/src/workload/folding.rs. */
  const HASHHEATER_TEAM = 1068802
  const teamUrl = (t: number) => `https://stats.foldingathome.org/team/${t}`
  const projectUrl = (p: number) => `https://stats.foldingathome.org/project/${p}`
  let editTeam = $state(false)
  let teamOpen = $state(false)

  const w = $derived(live ? (snap?.workload ?? null) : null)
  const info = $derived(w?.modes.find((m) => m.mode === 'science') ?? null)
  /** Only when Science mode is Folding@home (not in --sim or older cores). */
  const shown = $derived(!!info?.workload?.startsWith('Folding@home'))
  const ready = $derived(info?.availability.state === 'available')
  const active = $derived(w?.mode === 'science')
  const stats = $derived(info?.stats ?? [])

  // ---- client details (units, resources) ----
  let fd = $state<FoldingDetails | null>(null)
  async function refresh() {
    try {
      fd = await getScienceStatus()
    } catch {
      fd = null
    }
  }
  $effect(() => {
    if (!live || !shown) return
    refresh()
    const t = setInterval(refresh, 5000)
    return () => clearInterval(t)
  })

  const dur = (s: number | null) => {
    if (s == null) return '—'
    const m = Math.round(s / 60)
    if (m < 60) return `${m} min`
    const h = Math.floor(m / 60)
    return h < 48 ? `${h} h ${m % 60} min` : `${Math.round(h / 24)} d`
  }
  const big = (v: number) => (v >= 1e6 ? `${(v / 1e6).toFixed(2)} M` : v >= 1e4 ? `${(v / 1e3).toFixed(1)} k` : v.toFixed(0))
  const STATE: Record<string, string> = {
    RUN: 'folding',
    DOWNLOAD: 'downloading',
    UPLOAD: 'uploading',
    CORE: 'getting the core',
    ASSIGN: 'getting work',
    WAIT: 'waiting',
    PAUSE: 'paused',
    DONE: 'done',
    CLEAN: 'cleaning up',
    DUMP: 'dropped',
  }
  /** Total compute time: the client's count covers earlier runs; add the current one since its core started. */
  const ranFor = (u: FoldingUnit) => {
    const now = u.state === 'RUN' && !u.pause_reason && u.start_time ? (Date.now() - Date.parse(u.start_time)) / 1000 : 0
    const total = (u.run_time_s ?? 0) + Math.max(0, now)
    return total > 0 ? total : null
  }
  const stateText = (u: FoldingUnit) => (u.pause_reason ? `paused: ${u.pause_reason}` : (STATE[u.state] ?? u.state.toLowerCase()))

  // Client installed but not running: start it from here.
  let starting = $state(false)
  let startMsg = $state<{ ok: boolean; text: string } | null>(null)
  async function startClient() {
    starting = true
    startMsg = null
    try {
      if (!getToken()) throw new ApiError(401, 'open HashHeater on this machine to start it')
      await startProvider('fah')
      startMsg = { ok: true, text: 'Started — HashHeater finds it within a few seconds.' }
    } catch (e) {
      startMsg = { ok: false, text: e instanceof ApiError ? e.message : String(e) }
    } finally {
      starting = false
    }
  }

  // ---- identity ----
  let core = $state<CoreConfig | null>(null)
  let form = $state<FoldingSettings>({ user: '', team: null, passkey: '', set_on_client: false })
  let message = $state('')
  let saved = $state('')
  let busy = $state(false)

  async function load() {
    try {
      core = await getConfig()
      if (core.workload?.folding) form = { ...core.workload.folding }
    } catch {
      core = null
    }
  }
  $effect(() => {
    if (live && shown && !core) load()
  })

  // What the client itself has; fills an empty form once.
  const client = $derived(info?.client ?? null)
  let prefilled = false
  $effect(() => {
    if (prefilled || !core || !client) return
    prefilled = true
    const empty = !form.user && !form.passkey && form.team == null
    if (!empty) return
    if (client.user && client.user !== 'Anonymous') form.user = client.user
    if (client.team && client.team !== HASHHEATER_TEAM) form.team = client.team
  })

  // ---- what folds ----
  const devices = $derived<FoldDevices>(core?.workload?.folding?.devices ?? 'client')
  const hasGpu = $derived(fd?.gpus.some((g) => g.supported) ?? false)
  let devMsg = $state('')
  async function setDevices(d: FoldDevices) {
    if (!core?.workload) return
    devMsg = ''
    if (!getToken()) {
      devMsg = 'Add the API token in Settings first.'
      return
    }
    try {
      core = await patchConfig({ workload: { folding: { devices: d } } })
      devMsg = d === 'client' ? 'Saved.' : 'Saved — the client follows within a few seconds while Science is on.'
    } catch (e) {
      devMsg = e instanceof ApiError ? e.message : String(e)
    }
  }

  async function save() {
    if (!core?.workload) return
    message = ''
    saved = ''
    if (!getToken()) {
      message = 'Add the API token in Settings first.'
      return
    }
    const team = form.team == null || String(form.team) === '' ? null : Number(form.team)
    if (team != null && !(Number.isInteger(team) && team >= 0)) {
      message = 'The team is a whole number (empty for HashHeater, 0 for none).'
      return
    }
    busy = true
    try {
      // Who folds; what folds has its own switch above.
      const { devices: _, ...who } = form
      core = await patchConfig({ workload: { folding: { ...who, user: form.user.trim(), passkey: form.passkey.trim(), team } } })
      if (core.workload?.folding) form = { ...core.workload.folding }
      saved = 'Saved.'
    } catch (e) {
      message = e instanceof ApiError ? e.message : String(e)
    } finally {
      busy = false
    }
  }
</script>

{#if !shown || !info}
  <section class="card">
    <h3>🧬 Science</h3>
    <p class="muted">Science needs Folding@home on this machine (not available with simulated hardware).</p>
    <p><a href={DOWNLOAD_URL} target="_blank" rel="noopener noreferrer">Download Folding@home ↗</a></p>
  </section>
{:else}
  <section class="card science">
    <div class="head">
      <h3>🧬 Folding@home</h3>
      <div class="links">
        {#if fd?.connected}<a class="btn" href={fd.web_control} target="_blank" rel="noopener noreferrer">Open Folding@home web control ↗</a>{/if}
        <a class="btn ghostlink" href={teamUrl(client?.team || HASHHEATER_TEAM)} target="_blank" rel="noopener noreferrer">Team stats ↗</a>
      </div>
    </div>
    {#if ready}
      <p class="ok">
        ✓ {info.workload} found{' — '}{#if active && w?.running}folding{:else if active}waiting for the guard{:else}paused until you pick Science{/if}.
      </p>
      {#if stats.length}
        <ul class="stats">
          {#each stats as st (st.id)}
            <li><span class="muted small">{st.label}</span><b class="num">{fmtWorkStat(st.id, st.value, st.unit).value} <small>{fmtWorkStat(st.id, st.value, st.unit).unit}</small></b></li>
          {/each}
          {#if fd?.points_done}<li><span class="muted small">Points earned (log)</span><b class="num">{big(fd.points_done)}</b></li>{/if}
        </ul>
      {/if}
    {:else if info.availability.state === 'unavailable'}
      <p class="warn">⚠ {info.availability.reason}</p>
      {#if info.action?.kind === 'start'}
        <p><button class="start" disabled={starting} onclick={startClient}>{starting ? 'Starting…' : info.action.label}</button></p>
        {#if info.action.note}<p class="muted small">{info.action.note}</p>{/if}
        {#if startMsg}<p class={startMsg.ok ? 'muted small' : 'warn small'}>{startMsg.text}</p>{/if}
      {:else}
        {#if info.availability.hint}<p class="muted small">{info.availability.hint}</p>{/if}
        <p><a href={DOWNLOAD_URL} target="_blank" rel="noopener noreferrer">Download Folding@home ↗</a></p>
      {/if}
    {/if}
  </section>

  {#if fd?.connected}
    <section class="card">
      <h3>Work units</h3>
      {#if fd.units.length}
        <div class="wide"><table>
          <thead>
            <tr><th>Project</th><th>On</th><th>State</th><th class="prog">Progress</th><th class="r">PPD</th><th class="r">ETA</th><th class="r">Credit</th><th class="r" title="Time the unit has been computed, all runs together">Computed for</th></tr>
          </thead>
          <tbody>
            {#each fd.units as u, i (u.number ?? i)}
              <tr class={{ run: u.state === 'RUN' && !u.pause_reason }}>
                <td>
                  {#if u.project}<a href={projectUrl(u.project)} target="_blank" rel="noopener noreferrer">{u.project}</a>{:else}—{/if}
                  {#if u.prcg}<div class="muted small">RCG {u.prcg}</div>{/if}
                </td>
                <td><span class="dev">{u.gpu ? 'GPU' : 'CPU'}</span>{#if !u.gpu && u.cpus}<div class="muted small">{u.cpus} threads</div>{/if}</td>
                <td>{stateText(u)}</td>
                <td class="prog">
                  <span class="bar"><span style:width="{Math.min(100, (u.progress ?? 0) * 100)}%"></span></span>
                  <span class="num small">{u.progress != null ? `${(u.progress * 100).toFixed(1)} %` : '—'}</span>
                </td>
                <td class="r num">{u.ppd ? big(u.ppd) : '—'}</td>
                <td class="r num">{dur(u.eta_s)}</td>
                <td class="r num">{u.credit != null ? big(u.credit) : '—'}</td>
                <td class="r num">{dur(ranFor(u))}</td>
              </tr>
            {/each}
          </tbody>
        </table></div>
        <p class="muted small">Project numbers open what the unit researches. Credit is the base points; finishing early adds a bonus (with a passkey).</p>
      {:else}
        <p class="muted">No work units right now{#if active} — the client is asking for work{/if}.</p>
      {/if}
    </section>

    <div class="grid">
      <section class="card">
        <h3>Client</h3>
        <ul class="kv">
          <li><span>Version</span><b>{fd.version || '—'}</b></li>
          <li>
            <span>Fold on</span>
            <select value={devices} disabled={!core} onchange={(e) => setDevices(e.currentTarget.value as FoldDevices)}>
              <option value="client">as set in the Folding@home web control</option>
              <option value="auto">everything this machine has{hasGpu ? ' (CPU + GPU)' : ' (CPU)'}</option>
              {#if hasGpu}<option value="gpu">graphics card only</option>{/if}
              <option value="cpu">processor only</option>
            </select>
          </li>
          <li><span>Folding</span><b>{fd.folding ? 'on' : 'paused'}</b></li>
          <li><span>CPU threads</span><b class="num">{fd.cpus} / {fd.cpus_total}</b></li>
          {#each fd.gpus as g (g.id)}
            <li><span>GPU</span><b>{g.description} · {g.supported ? (g.enabled ? 'folding' : 'off') : 'not supported'}</b></li>
          {:else}
            <li><span>GPU</span><b class="muted">none found</b></li>
          {/each}
          <li><span>Units done</span><b class="num">{fd.units_done ?? '—'}</b></li>
        </ul>
        {#if devMsg}<p class="muted small">{devMsg}</p>{/if}
        <p class="muted small">HashHeater sets this when Science turns on. “As set in the web control” leaves the client alone — unless nothing is set there, then everything folds. The thread count stays as you set it (turning the CPU back on uses all threads but one).</p>
      </section>

      <section class="card">
        <h3>Who gets the points</h3>
        {#if client?.team === HASHHEATER_TEAM}
          <p class="small">🔥 Folding for team HashHeater · <a href={teamUrl(HASHHEATER_TEAM)} target="_blank" rel="noopener noreferrer">leaderboard ↗</a> · <button class="linkish" onclick={() => { teamOpen = true; editTeam = true }}>change</button></p>
        {/if}
        {#if client}
          <p class="muted small">
            The client now credits: <b>{client.user || 'Anonymous'}</b>, team {client.team === HASHHEATER_TEAM ? 'HashHeater' : (client.team ?? 0)},
            passkey {client.passkey_set ? 'set' : 'not set'}.
          </p>
        {/if}
        <details bind:open={teamOpen}>
          <summary>Change</summary>
          <div class="fields">
            <label><span>User name</span><input type="text" maxlength="100" placeholder="Anonymous" bind:value={form.user} /></label>
            <div class="team">
              <span>Team</span>
              {#if editTeam}
                <input type="number" min="0" step="1" placeholder="{HASHHEATER_TEAM} (HashHeater)" bind:value={form.team} />
                <span class="muted small">Empty = HashHeater, 0 = no team.</span>
              {:else}
                <span>
                  {#if form.team == null || form.team === HASHHEATER_TEAM}🔥 HashHeater{:else if form.team === 0}no team{:else}team {form.team}{/if}
                  · <button class="linkish" onclick={() => (editTeam = true)}>change</button>
                </span>
              {/if}
            </div>
            <label>
              <span>Passkey</span>
              <input type="password" autocomplete="off" maxlength="32" placeholder="32 characters, optional" bind:value={form.passkey} />
            </label>
            <label class="check"><input type="checkbox" bind:checked={form.set_on_client} /><span>Set these in the Folding@home client</span></label>
          </div>
          <p class="muted small">
            The first time you turn Science on, a client in no team joins the HashHeater team; one already in a team keeps it (set
            team 0 here to stay in none). With “Set these in the Folding@home client” ticked, HashHeater writes user, team and passkey into the client.
            None of this is shown to other machines. An empty user name or passkey leaves the client's own alone.
          </p>
          <button class="ghost" disabled={busy || !core} onclick={save}>Save</button> <span class="ok small">{saved}</span>
          {#if message}<p class="warn">{message}</p>{/if}
        </details>
      </section>
    </div>
  {/if}

  <!-- Also with the client closed: what it did before is still ours. -->
  <section class="card"><WorkHistory mode="science" {live} /></section>

  <p class="muted small foot">
    HashHeater only tells the client to fold or pause. Turning Science off — or HashHeater closing, crashing or the guard
    tripping — pauses it; the current work unit continues later.
  </p>
{/if}

<style>
  .science { display: grid; gap: 8px; }
  .science p { margin: 0; }
  .head { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; }
  .head h3 { margin: 0; }
  .links { margin-left: auto; display: flex; gap: 8px; flex-wrap: wrap; }
  a.btn { font-size: 0.85rem; text-decoration: none; border-radius: 999px; padding: 6px 14px; background: linear-gradient(180deg, var(--ember-2), var(--ember)); color: #1a0e08; font-weight: 600; }
  a.btn.ghostlink { background: none; border: 1px solid var(--line); color: var(--muted); font-weight: 400; }
  a.btn.ghostlink:hover { color: var(--text); }
  button.start { font: inherit; font-weight: 600; background: linear-gradient(180deg, var(--ember-2), var(--ember)); border: none; color: #1a0e08; border-radius: 999px; padding: 6px 16px; cursor: pointer; }
  button.start:disabled { opacity: 0.6; cursor: default; }
  .small { font-size: 0.8rem; }
  .foot { margin: 0 4px; }
  .team { display: grid; grid-template-columns: 110px 1fr; gap: 8px; align-items: center; font-size: 0.9rem; }
  .team .muted { grid-column: 2; }
  button.linkish { font: inherit; background: none; border: none; padding: 0; margin: 0; color: var(--muted); text-decoration: underline; cursor: pointer; }
  .warn { color: var(--warn); }
  .ok { color: var(--ok); }
  a { color: var(--ember-2); }
  .stats { list-style: none; padding: 0; margin: 6px 0; display: flex; gap: 22px; flex-wrap: wrap; }
  .stats li { display: flex; flex-direction: column; gap: 2px; }
  .stats b { font-size: 1.3rem; }
  /* A phone scrolls the table, not the page. */
  .wide { overflow-x: auto; }
  table { width: 100%; white-space: nowrap; border-collapse: collapse; font-size: 0.88rem; }
  th { text-align: left; color: var(--muted); font-weight: 500; padding: 4px 8px; border-bottom: 1px solid var(--line); }
  td { padding: 7px 8px; border-bottom: 1px dashed var(--panel-2); vertical-align: top; }
  .r { text-align: right; }
  tr.run td:first-child { box-shadow: inset 2px 0 0 var(--ember); }
  .prog { min-width: 150px; }
  td.prog { display: flex; align-items: center; gap: 8px; }
  .bar { flex: 1; height: 6px; border-radius: 3px; background: var(--panel-2); overflow: hidden; min-width: 70px; }
  .bar span { display: block; height: 100%; background: linear-gradient(90deg, var(--ember), var(--ember-2)); }
  .dev { font-size: 0.7rem; border: 1px solid var(--line); border-radius: 6px; padding: 0 5px; color: var(--muted); }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(320px, 100%), 1fr)); gap: 16px; align-items: start; }
  .kv { list-style: none; padding: 0; margin: 0; display: grid; grid-template-columns: minmax(0, 1fr); gap: 6px; font-size: 0.9rem; }
  .kv li { display: flex; justify-content: space-between; gap: 12px; border-bottom: 1px dashed var(--panel-2); padding: 2px 0; }
  .kv li span { color: var(--muted); }
  .kv li b { text-align: right; font-weight: 500; }
  .kv select { min-width: 0; font: inherit; font-size: 0.85rem; background: var(--panel-2); color: var(--text); border: 1px solid var(--line); border-radius: 8px; padding: 2px 6px; }
  details { margin-top: 4px; }
  summary { cursor: pointer; color: var(--muted); font-size: 0.85rem; }
  .fields { display: grid; gap: 6px; margin: 10px 0; max-width: 460px; }
  .fields label { display: grid; grid-template-columns: 110px 1fr; gap: 8px; align-items: center; font-size: 0.9rem; }
  .fields label.check { grid-template-columns: auto 1fr; }
  .fields input[type='text'],
  .fields input[type='number'],
  .fields input[type='password'] { font: inherit; background: var(--panel-2); color: var(--text); border: 1px solid var(--line); border-radius: 8px; padding: 4px 8px; }
  button { font: inherit; border-radius: 999px; padding: 7px 16px; cursor: pointer; border: 1px solid var(--line); background: none; color: var(--muted); margin-top: 6px; }
  button:hover:not(:disabled) { color: var(--text); }
  button:disabled { opacity: 0.45; cursor: default; }
</style>
