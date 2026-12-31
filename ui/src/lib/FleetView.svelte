<script lang="ts">
  import { onDestroy } from 'svelte'
  import Flame from './Flame.svelte'
  import FleetJoin from './FleetJoin.svelte'
  import FleetRooms from './FleetRooms.svelte'
  import { ApiError, forgetMember, getLinks, getRooms, getToken, setFleet, why } from './api'
  import type { Snapshot } from './types'
  import { fmtWorkStat } from './fun'

  const MODE_LABEL: Record<string, string> = { heat: '🔥 Heat', science: '🧬 Science', mining: '⛏️ Mining' }
  /** What a member is working on, for its card (nothing when off). */
  function work(s: Snapshot) {
    const wl = s.workload
    if (!wl || wl.mode === 'off') return null
    const mi = wl.modes?.find((x) => x.mode === wl.mode)
    const parts = [wl.workload ?? '']
    if (wl.state !== 'running') parts.push(wl.state)
    if (mi?.client?.team) parts.push(`team ${mi.client.team === 1068802 ? 'HashHeater' : mi.client.team}`)
    if (mi?.client?.user) parts.push(mi.client.user)
    return { mode: wl.mode, line: parts.filter(Boolean).join(' · '), stats: mi?.stats ?? [] }
  }

  let { live }: { live: boolean } = $props()

  const AWAY = '\u0000away'
  /** Machines grouped by the room they say they're in; named rooms first, away last. */
  const rooms = $derived.by(() => {
    if (!view?.members) return []
    const by = new Map<string, { m: Member; i: number }[]>()
    const names = new Map<string, string>()
    view.members.forEach((m, i) => {
      // Same room name whatever the case (like the core): shown as first seen.
      const shown = (m.snapshot?.room.name ?? (m.id ? roomOf.get(m.id) : undefined) ?? '').trim()
      const key = m.snapshot?.room.away ? AWAY : shown.toLocaleLowerCase()
      if (!names.has(key)) names.set(key, key === AWAY ? AWAY : shown)
      by.set(key, [...(by.get(key) ?? []), { m, i }])
    })
    return [...by.entries()]
      .sort(([a], [b]) => (a === AWAY ? 1 : b === AWAY ? -1 : a === '' ? 1 : b === '' ? -1 : a.localeCompare(b)))
      .map(([key, members]) => {
        const name = names.get(key) ?? key
        const online = members.filter(({ m }) => m.online && m.snapshot)
        const temps = name === AWAY ? [] : online.map(({ m }) => m.snapshot!.room.current_c)
        return {
          name,
          members,
          heat_w: online.reduce((s, { m }) => s + heat(m), 0),
          temp_c: name && temps.length ? temps.reduce((a, b) => a + b, 0) / temps.length : null,
        }
      })
  })

  let linkedIds = $state(new Set<string>())
  let roomOf = $state(new Map<string, string>())
  const linked = (m: Member) => m.id != null && linkedIds.has(m.id)

  interface Member {
    id?: string
    name: string
    address: string
    port: number
    version: string | null
    online: boolean
    last_seen: number | null
    error: string | null
    snapshot: Snapshot | null
  }
  interface FleetView {
    enabled: boolean
    /** Visible on the network right now (older cores: same as enabled). */
    active?: boolean
    pending_networks?: string[]
    approved_networks?: string[]
    /** Home-network adapters found now (physical only; VPNs never appear). */
    candidates?: { interface: string; ip: string; network: string; subnet?: string; router?: string | null; approved: boolean; temporary?: boolean }[]
    listening?: string[]
    name?: string
    error?: string | null
    /** Only requests from this machine may turn the fleet on/off. */
    can_change?: boolean
    members: Member[]
    total_heat_w: number
    online: number
  }

  let view = $state<FleetView | null>(null)
  let failed = $state('')
  let busy = $state(false)
  let confirming = $state(false)
  let message = $state('')
  /** Networks ticked in the consent dialog. */
  let ticked = $state<string[]>([])

  function openConsent() {
    ticked = (view?.candidates ?? []).map((c) => c.network)
    confirming = true
  }
  const tick = (net: string, on: boolean) => {
    ticked = on ? [...new Set([...ticked, net])] : ticked.filter((n) => n !== net)
  }

  async function load() {
    try {
      const res = await fetch('/api/fleet')
      if (!res.ok) throw new ApiError(res.status, (await res.text()) || res.statusText)
      view = await res.json()
      failed = ''
      // This machine only: which machines are linked and which shared room
      // each is in (also when a slow network keeps their snapshot from coming).
      if (view?.can_change) {
        try {
          const [l, r] = await Promise.all([getLinks(), getRooms()])
          linkedIds = new Set((l.links ?? []).map((x) => x.id))
          roomOf = new Map(r.rooms.flatMap((room) => room.machines.map((m) => [m.id, room.name] as [string, string])))
        } catch {
          // not in a fleet, or an older core
        }
      }
    } catch (e) {
      failed = why(e)
    }
  }

  $effect(() => {
    if (live) load()
  })
  const timer = setInterval(() => live && !busy && load(), 2000)
  onDestroy(() => clearInterval(timer))

  async function toggle(on: boolean, approve?: string[]) {
    message = ''
    if (!getToken()) {
      message = 'Add the API token in Settings first.'
      return
    }
    if (on && approve && approve.length === 0) {
      message = 'Tick at least one network, or cancel.'
      return
    }
    busy = true
    try {
      await setFleet(on, approve)
      confirming = false
    } catch (e) {
      message = e instanceof ApiError ? e.message : String(e)
    } finally {
      busy = false
      load()
    }
  }

  async function forget(name: string) {
    try {
      await forgetMember(name)
    } catch (e) {
      message = e instanceof ApiError ? e.message : String(e)
    }
    load()
  }

  const heat = (m: Member) => m.snapshot?.heat?.heat_w?.value ?? 0
  /** Found on the network but not polled yet (just after a restart). */
  const connecting = (m: { online: boolean; last_seen: number | null; error?: string | null }) =>
    !m.online && m.last_seen == null && !m.error
  const ago = (ts: number | null) => {
    if (!ts) return 'never'
    const s = Math.max(0, Date.now() / 1000 - ts)
    return s < 10 ? 'just now' : s < 120 ? `${Math.round(s)} s ago` : `${Math.round(s / 60)} min ago`
  }
  const fmtKw = (w: number) => (w >= 1000 ? `${(w / 1000).toFixed(2)} kW` : `${Math.round(w)} W`)
</script>

{#snippet networkList()}
  {#if view?.candidates?.length}
    <ul class="nets">
      {#each view.candidates as c (c.ip)}
        <li>
          <label>
            <input type="checkbox" checked={ticked.includes(c.network)} onchange={(e) => tick(c.network, e.currentTarget.checked)} />
            <b>{c.interface}</b> <span class="muted">{c.ip} · network {c.subnet ?? c.network}{c.router ? ` · router ${c.router}` : ''}</span>
            {#if c.temporary}<span class="small warn">Router not identified — approval lasts only until this network changes</span>{/if}
          </label>
        </li>
      {/each}
    </ul>
  {:else}
    <p class="err small">No home network found. HashHeater only uses Wi-Fi or Ethernet adapters — never VPNs or virtual adapters.</p>
  {/if}
{/snippet}

<div class="fleet">
  {#if !live}
    <section class="card empty">
      <h3>🌐 Fleet</h3>
      <p class="muted">No HashHeater is running here yet. Open the HashHeater app (or run <code>hashheater serve</code>) to join your home fleet.</p>
    </section>
  {:else if failed && !view}
    <section class="card empty">
      <h3>🌐 Fleet</h3>
      <p class="muted">The fleet couldn't be read: {failed}. Trying again…</p>
    </section>
  {:else if view && !view.enabled}
    <section class="card empty">
      <h3>🌐 Fleet is off</h3>
      <p class="muted">See every HashHeater in your home together — the PC in the office, the laptop in the living room… They find each other on their own.</p>
      {#if view.can_change ?? true}
        {#if confirming}
          <div class="warnbox">
            <b>Before you turn it on:</b> everyone on the networks you tick below will be able to see this computer's heat output, devices, room size and room temperature. Nobody else can change anything. On other networks (office, café…) HashHeater pauses and asks again. VPN connections are never used.
            {@render networkList()}
            <div class="actions">
              <button class="primary" disabled={busy || !view.candidates?.length} onclick={() => toggle(true, ticked)}>{busy ? 'Turning on…' : 'Turn on Fleet'}</button>
              <button class="ghost" disabled={busy} onclick={() => (confirming = false)}>Cancel</button>
            </div>
          </div>
        {:else}
          <button class="primary" onclick={openConsent}>Turn on Fleet</button>
        {/if}
        <p class="muted small">Turn it on on each computer. Your system may ask once whether HashHeater may use the network — allow it for private networks. On a terminal: <code>hashheater serve --lan</code>.</p>
      {:else}
        <p class="muted small">Fleet can only be turned on at that computer itself.</p>
      {/if}
      {#if view.error}<p class="err small">Last attempt failed: {view.error}</p>{/if}
      {#if message}<p class="err small">{message}</p>{/if}
    </section>
  {:else if view && view.active === false}
    <section class="card empty">
      <h3>⏸ Fleet is paused here</h3>
      {#if view.pending_networks?.length}
        <p class="muted">You're on a network you haven't approved yet ({view.pending_networks.join(', ')}). HashHeater isn't visible here until you say so.</p>
        {#if view.can_change ?? true}
          {#if confirming}
            {@render networkList()}
          {/if}
          <div class="actions">
            <button class="primary" disabled={busy} onclick={() => (confirming ? toggle(true, ticked) : openConsent())}>{busy ? 'Sharing…' : confirming ? 'Share on the ticked networks' : 'Share on this network too…'}</button>
            <button class="ghost" disabled={busy} onclick={() => toggle(false)}>Turn Fleet off</button>
          </div>
          <p class="muted small">Everyone on this network would see this computer's heat, devices, room size and temperature.</p>
        {/if}
      {:else}
        <p class="muted">No home network found — the fleet works over Wi-Fi or Ethernet at home, never over VPN connections.</p>
        {#if view.can_change ?? true}
          <button class="ghost" disabled={busy} onclick={() => toggle(false)}>Turn Fleet off</button>
        {/if}
      {/if}
      {#if view.error}<p class="err small">{view.error}</p>{/if}
      {#if message}<p class="err small">{message}</p>{/if}
    </section>
  {:else if view}
    <section class="hero">
      <Flame intensity={Math.min(1, view.total_heat_w / 1500)} />
      <div>
        <div class="muted">Your home is heating with</div>
        <div class="big num">{fmtKw(view.total_heat_w)}</div>
        <div class="muted">{view.online} of {view.members.length} machine{view.members.length === 1 ? '' : 's'} online</div>
      </div>
      <div class="state">
        <span class="on"><span class="dot on"></span> Fleet is on</span>
        {#if view.listening?.length}<span class="muted small">visible as {view.listening.join(', ')}</span>{/if}
        {#if view.can_change}
          <button class="ghost" disabled={busy} onclick={() => toggle(false)}>{busy ? 'Turning off…' : 'Turn off'}</button>
        {/if}
      </div>
    </section>
    {#if message}<p class="err small">{message}</p>{/if}

    {#if view.can_change}
      <FleetJoin members={view.members.map((m, i) => ({ name: m.name, you: i === 0 }))} />
      <FleetRooms />
    {/if}
    {#each rooms as room (room.name)}
    {#if rooms.length > 1 || room.name}
      <h3 class="room-head">
        {room.name === AWAY ? '🧳 Away — not heating a room' : `🏠 ${room.name || 'Rooms without a name'}`}
        <span class="muted small num">
          {Math.round(room.heat_w)} W{room.temp_c != null ? ` · ${room.temp_c.toFixed(1)} °C` : ''} · {room.members.length} machine{room.members.length === 1 ? '' : 's'}
        </span>
      </h3>
    {/if}
    <section class="grid">
      <!-- Not by name: two computers can have the same one. -->
      {#each room.members as { m, i } (i)}
        <article class={['card', 'member', { offline: !m.online && !connecting(m) && !linked(m) }]}>
          <div class="head">
            <span class={['dot', { on: m.online }]}></span>
            <b>{m.name}</b>
            <span class="muted small">{m.address}{m.port ? `:${m.port}` : ''}</span>
            {#if i > 0 && !m.online && view.can_change}
              <button class="forget" title="Remove this machine from the list (it comes back if it turns up again)" onclick={() => forget(m.name)}>Forget</button>
            {/if}
          </div>
          {#if m.snapshot}
            <div class="row num">
              <div><small>heat</small><b>{Math.round(heat(m))} W</b></div>
              <div><small>room</small><b>{m.snapshot.room.current_c.toFixed(1)} °C</b></div>
              <div><small>target</small><b>{m.snapshot.room.target_c.toFixed(1)} °C</b></div>
            </div>
            <ul class="devices">
              {#each m.snapshot.devices.filter((d) => d.kind === 'cpu' || d.kind === 'gpu') as d (d.id)}
                <li><span class="kind">{d.kind.toUpperCase()}</span>{d.name}<span class="muted num">{d.power_w ? Math.round(d.power_w.value) : '—'} W</span></li>
              {/each}
            </ul>
            {#if work(m.snapshot)}
              <div class="work">
                <span class="tag">{MODE_LABEL[work(m.snapshot)!.mode] ?? work(m.snapshot)!.mode}</span>
                <span class="small muted">{work(m.snapshot)!.line}</span>
                {#if work(m.snapshot)!.stats.length}
                  <ul class="wstats">
                    {#each work(m.snapshot)!.stats as st (st.id)}
                      <li><small>{st.label}</small><b>{fmtWorkStat(st.id, st.value, st.unit).value} <small>{fmtWorkStat(st.id, st.value, st.unit).unit}</small></b></li>
                    {/each}
                  </ul>
                {/if}
              </div>
            {/if}
            {#if m.snapshot.demo}<div class="small warn">simulated</div>{/if}
          {/if}
          <div class="muted small foot">
            {#if connecting(m)}connecting…{:else if !m.online && linked(m)}linked · no details over this network right now{:else}{m.online ? 'live' : (m.error ?? 'offline')} · seen {ago(m.last_seen)}{/if}{m.version ? ` · ${m.version}` : ''}{linked(m) && m.online ? ' · linked' : ''}
            {#if !m.online && !connecting(m) && !linked(m) && i > 0}<br />Machines that stay offline disappear after 2 minutes.{/if}
          </div>
        </article>
      {/each}
    </section>
    {/each}
  {/if}
</div>

<style>
  .fleet { padding-top: 16px; }
  .room-head { margin: 20px 0 10px; display: flex; gap: 12px; align-items: baseline; flex-wrap: wrap; }
  .empty { max-width: 640px; }
  code { background: var(--panel-2); padding: 1px 6px; border-radius: 6px; }
  .small { font-size: 0.8rem; }
  .err { color: var(--warn); }
  p { margin: 10px 0 0; }
  button { font: inherit; border-radius: 999px; padding: 7px 16px; cursor: pointer; border: 1px solid var(--line); background: none; color: var(--muted); }
  button:hover:not(:disabled) { color: var(--text); }
  button:disabled { opacity: 0.5; cursor: default; }
  button.primary { background: linear-gradient(180deg, var(--ember-2), var(--ember)); border: none; color: #1a0e08; font-weight: 600; margin-top: 14px; }
  .warnbox { margin-top: 14px; padding: 12px 14px; border: 1px solid #5a4a1f; border-radius: 12px; background: rgba(255, 204, 77, 0.06); font-size: 0.9rem; line-height: 1.5; }
  .actions { display: flex; gap: 10px; }
  .nets { list-style: none; padding: 0; margin: 10px 0 0; display: grid; gap: 6px; }
  .nets label { display: flex; align-items: center; gap: 8px; cursor: pointer; }
  .nets input { accent-color: var(--ember); }
  .actions .primary { margin-top: 12px; }
  .actions .ghost { margin-top: 12px; }
  .hero { display: flex; align-items: flex-end; gap: 28px; padding: 8px 8px 24px; flex-wrap: wrap; }
  .state { margin-left: auto; display: flex; flex-direction: column; align-items: flex-end; gap: 6px; }
  .state .on { color: var(--ok); display: flex; align-items: center; gap: 6px; }
  .big { font-size: 4rem; font-weight: 800; line-height: 1.05; padding-bottom: 0.12em; background: linear-gradient(180deg, var(--ember-2), var(--ember)); -webkit-background-clip: text; background-clip: text; color: transparent; }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(300px, 100%), 1fr)); gap: 16px; }
  .member.offline { opacity: 0.6; }
  .head { display: flex; align-items: baseline; gap: 8px; margin-bottom: 12px; }
  .forget { margin-left: auto; padding: 2px 10px; font-size: 0.8rem; }
  .dot { flex: none; width: 9px; height: 9px; border-radius: 50%; background: var(--muted); display: inline-block; }
  .dot.on { background: var(--ok); box-shadow: 0 0 8px var(--ok); }
  .row { display: flex; gap: 22px; }
  .row div { display: flex; flex-direction: column; }
  .row small { color: var(--muted); font-size: 0.75rem; }
  .row b { font-size: 1.3rem; }
  .work { margin-top: 10px; display: grid; gap: 6px; }
  .tag { justify-self: start; font-size: 0.72rem; border: 1px solid var(--line); border-radius: 6px; padding: 0 6px; color: var(--ember-2); }
  .wstats { list-style: none; padding: 0; margin: 0; display: flex; gap: 16px; flex-wrap: wrap; }
  .wstats li { display: flex; flex-direction: column; font-size: 0.85rem; }
  .wstats small { color: var(--muted); }
  .devices { list-style: none; padding: 0; margin: 12px 0 0; display: grid; gap: 4px; font-size: 0.85rem; }
  .devices li { display: flex; gap: 8px; align-items: center; }
  .devices li .muted { margin-left: auto; }
  .kind { font-size: 0.65rem; font-weight: 700; color: var(--ember); border: 1px solid var(--line); padding: 1px 6px; border-radius: 5px; }
  .warn { color: var(--warn); margin-top: 6px; }
  .foot { margin-top: 12px; }
</style>
