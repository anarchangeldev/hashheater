<script lang="ts">
  import { onDestroy } from 'svelte'
  import Flame from './Flame.svelte'
  import type { Snapshot } from './types'

  let { live }: { live: boolean } = $props()

  interface Member {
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
    members: Member[]
    total_heat_w: number
    online: number
  }

  let view = $state<FleetView | null>(null)
  let failed = $state(false)

  async function load() {
    try {
      const res = await fetch('/api/fleet')
      if (!res.ok) throw new Error(String(res.status))
      view = await res.json()
      failed = false
    } catch {
      failed = true
    }
  }

  $effect(() => {
    if (live) load()
  })
  const timer = setInterval(() => live && load(), 2000)
  onDestroy(() => clearInterval(timer))

  const heat = (m: Member) => m.snapshot?.heat?.heat_w?.value ?? 0
  const ago = (ts: number | null) => {
    if (!ts) return 'never'
    const s = Math.max(0, Date.now() / 1000 - ts)
    return s < 10 ? 'just now' : s < 120 ? `${Math.round(s)} s ago` : `${Math.round(s / 60)} min ago`
  }
  const fmtKw = (w: number) => (w >= 1000 ? `${(w / 1000).toFixed(2)} kW` : `${Math.round(w)} W`)
</script>

<div class="fleet">
  {#if !live}
    <section class="card empty">
      <h3>🌐 Fleet</h3>
      <p class="muted">No HashHeater core is running here. Start <code>hashheater serve --lan</code> to join your home fleet.</p>
    </section>
  {:else if failed && !view}
    <section class="card empty">
      <h3>🌐 Fleet</h3>
      <p class="muted">This HashHeater doesn't support fleets yet — update it.</p>
    </section>
  {:else if view && !view.enabled}
    <section class="card empty">
      <h3>🌐 Fleet is off</h3>
      <p class="muted">See every HashHeater in your home together. On each machine run:</p>
      <pre>hashheater serve --lan</pre>
      <p class="muted small">Machines find each other automatically (mDNS). Others can only <b>read</b> heat and temperatures; changing settings still needs that machine's API token. Your OS may ask once to allow network access.</p>
    </section>
  {:else if view}
    <section class="hero">
      <Flame intensity={Math.min(1, view.total_heat_w / 1500)} />
      <div>
        <div class="muted">Your home is heating with</div>
        <div class="big num">{fmtKw(view.total_heat_w)}</div>
        <div class="muted">{view.online} of {view.members.length} machine{view.members.length === 1 ? '' : 's'} online</div>
      </div>
    </section>

    <section class="grid">
      {#each view.members as m (m.name)}
        <article class={['card', 'member', { offline: !m.online }]}>
          <div class="head">
            <span class={['dot', { on: m.online }]}></span>
            <b>{m.name}</b>
            <span class="muted small">{m.address}{m.port ? `:${m.port}` : ''}</span>
          </div>
          {#if m.snapshot}
            <div class="row num">
              <div><small>heat</small><b>{Math.round(heat(m))} W</b></div>
              <div><small>room</small><b>{m.snapshot.room.current_c.toFixed(1)} °C</b></div>
              <div><small>target</small><b>{m.snapshot.room.target_c.toFixed(1)} °C</b></div>
            </div>
            <ul class="devices">
              {#each m.snapshot.devices as d (d.id)}
                <li><span class="kind">{d.kind.toUpperCase()}</span>{d.name}<span class="muted num">{d.power_w ? Math.round(d.power_w.value) : '—'} W</span></li>
              {/each}
            </ul>
            {#if m.snapshot.demo}<div class="small warn">simulated</div>{/if}
          {/if}
          <div class="muted small foot">
            {m.online ? 'live' : m.error ?? 'offline'} · seen {ago(m.last_seen)}{m.version ? ` · v${m.version}` : ''}
          </div>
        </article>
      {/each}
    </section>
  {/if}
</div>

<style>
  .fleet { padding-top: 16px; }
  .empty { max-width: 640px; }
  pre { background: var(--panel-2); border: 1px solid var(--line); border-radius: 10px; padding: 10px 14px; margin: 12px 0; }
  code { background: var(--panel-2); padding: 1px 6px; border-radius: 6px; }
  .small { font-size: 0.8rem; }
  .hero { display: flex; align-items: flex-end; gap: 28px; padding: 8px 8px 24px; }
  .big { font-size: 4rem; font-weight: 800; line-height: 1.05; background: linear-gradient(180deg, var(--ember-2), var(--ember)); -webkit-background-clip: text; background-clip: text; color: transparent; }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(300px, 1fr)); gap: 16px; }
  .member.offline { opacity: 0.55; }
  .head { display: flex; align-items: baseline; gap: 8px; margin-bottom: 12px; }
  .dot { width: 9px; height: 9px; border-radius: 50%; background: var(--muted); display: inline-block; }
  .dot.on { background: var(--ok); box-shadow: 0 0 8px var(--ok); }
  .row { display: flex; gap: 22px; }
  .row div { display: flex; flex-direction: column; }
  .row small { color: var(--muted); font-size: 0.75rem; }
  .row b { font-size: 1.3rem; }
  .devices { list-style: none; padding: 0; margin: 12px 0 0; display: grid; gap: 4px; font-size: 0.85rem; }
  .devices li { display: flex; gap: 8px; align-items: center; }
  .devices li .muted { margin-left: auto; }
  .kind { font-size: 0.65rem; font-weight: 700; color: var(--ember); border: 1px solid var(--line); padding: 1px 6px; border-radius: 5px; }
  .warn { color: var(--warn); margin-top: 6px; }
  .foot { margin-top: 12px; }
</style>
