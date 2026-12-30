<script lang="ts">
  import { ApiError, getConfig, getToken, putConfig, startProvider, type CoreConfig, type FoldingSettings } from './api'
  import type { Snapshot } from './types'

  let { snap, live }: { snap: Snapshot | null; live: boolean } = $props()

  const DOWNLOAD_URL = 'https://foldingathome.org/start-folding/'

  const w = $derived(live ? (snap?.workload ?? null) : null)
  const info = $derived(w?.modes.find((m) => m.mode === 'science') ?? null)
  /** Only when Science mode is Folding@home (not in --sim or older cores). */
  const shown = $derived(!!info?.workload?.startsWith('Folding@home'))
  const ready = $derived(info?.availability.state === 'available')
  const active = $derived(w?.mode === 'science')
  const stats = $derived(info?.stats ?? [])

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

  const fmt = (id: string, v: number) => {
    if (id === 'ppd') return v >= 1e6 ? `${(v / 1e6).toFixed(2)} M` : v >= 1e3 ? `${(v / 1e3).toFixed(1)} k` : v.toFixed(0)
    if (id === 'eta') return v >= 90 ? `${Math.floor(v / 60)} h ${Math.round(v % 60)}` : v.toFixed(0)
    if (id === 'progress') return v.toFixed(1)
    return v.toFixed(0)
  }
  const unitFor = (id: string, unit: string) => (id === 'eta' ? 'min' : unit)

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
      message = 'The team is a whole number (leave it empty for none).'
      return
    }
    busy = true
    try {
      core = await putConfig({
        ...core,
        workload: { ...core.workload, folding: { ...form, user: form.user.trim(), passkey: form.passkey.trim(), team } },
      })
      if (core.workload?.folding) form = { ...core.workload.folding }
      saved = 'Saved.'
    } catch (e) {
      message = e instanceof ApiError ? e.message : String(e)
    } finally {
      busy = false
    }
  }
</script>

{#if shown && info}
  <section class="card science">
    <h3>🧬 Science — Folding@home</h3>
    {#if ready}
      <p class="ok">
        ✓ {info.workload} found{#if active && w?.running} — folding{:else if active} — waiting for the guard{:else} — paused until you pick Science{/if}.
      </p>
      {#if stats.length}
        <ul class="stats">
          {#each stats as st (st.id)}
            <li><span class="muted small">{st.label}</span><b class="num">{fmt(st.id, st.value)} <small>{unitFor(st.id, st.unit)}</small></b></li>
          {/each}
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

    <details>
      <summary>Who gets the points</summary>
      <div class="fields">
        <label><span>User name</span><input type="text" maxlength="100" placeholder="Anonymous" bind:value={form.user} /></label>
        <label><span>Team</span><input type="number" min="0" step="1" placeholder="none" bind:value={form.team} /></label>
        <label>
          <span>Passkey</span>
          <input type="password" autocomplete="off" maxlength="32" placeholder="32 characters, optional" bind:value={form.passkey} />
        </label>
        <label class="check"><input type="checkbox" bind:checked={form.set_on_client} /><span>Set these in the Folding@home client</span></label>
      </div>
      <p class="muted small">
        The passkey is a secret: it stays in this machine's config and is never shown to other machines. Empty fields leave the
        client's own settings alone.
      </p>
      <button class="ghost" disabled={busy || !core} onclick={save}>Save</button> <span class="ok small">{saved}</span>
      {#if message}<p class="warn">{message}</p>{/if}
    </details>
    <p class="muted small">
      HashHeater only tells the client to fold or pause. Turning Science off — or HashHeater closing, crashing or the guard
      tripping — pauses it; the current work unit continues later.
    </p>
  </section>
{/if}

<style>
  .science { display: grid; gap: 8px; }
  .science p { margin: 0; }
  button.start { font: inherit; font-weight: 600; background: linear-gradient(180deg, var(--ember-2), var(--ember)); border: none; color: #1a0e08; border-radius: 999px; padding: 6px 16px; cursor: pointer; }
  button.start:disabled { opacity: 0.6; cursor: default; }
  .small { font-size: 0.8rem; }
  .warn { color: var(--warn); }
  .ok { color: var(--ok); }
  a { color: var(--ember-2); }
  .stats { list-style: none; padding: 0; margin: 6px 0; display: flex; gap: 22px; flex-wrap: wrap; }
  .stats li { display: flex; flex-direction: column; gap: 2px; }
  .stats b { font-size: 1.3rem; }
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
