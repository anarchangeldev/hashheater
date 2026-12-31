<script lang="ts">
  // Past work sessions of one mode: all-time totals, days and sessions.
  import { untrack } from 'svelte'

  interface Session {
    id: number
    mode: string
    label: string
    start: number
    last: number
    seconds: number
    energy_kwh: number
    revenue: number | null
    cost: number | null
    btc: number | null
    currency: string | null
  }
  let { mode, live = true }: { mode: 'mining' | 'science' | 'heat'; live?: boolean } = $props()

  let all = $state<Session[]>([])
  let error = $state('')
  let showAll = $state(false)
  async function load() {
    try {
      const r = await fetch('/api/sessions?limit=2000')
      if (!r.ok) throw new Error(r.status === 404 ? 'history is off' : `HTTP ${r.status}`)
      all = ((await r.json()) as Session[]).filter((s) => s.mode === mode)
      error = ''
    } catch (e) {
      error = e instanceof Error ? e.message : String(e)
    }
  }
  // Not at mount: a page opened directly is there before the core answers.
  $effect(() => {
    if (!live) return
    untrack(load)
    const t = setInterval(load, 60_000)
    return () => clearInterval(t)
  })

  const money = $derived(mode === 'mining')
  const cur = $derived(all.find((s) => s.currency)?.currency ?? '')
  const sum = (xs: Session[], f: (s: Session) => number | null) => xs.reduce((a, s) => a + (f(s) ?? 0), 0)
  const totals = (xs: Session[]) => ({
    seconds: sum(xs, (s) => s.seconds),
    kwh: sum(xs, (s) => s.energy_kwh),
    revenue: sum(xs, (s) => s.revenue),
    cost: sum(xs, (s) => s.cost),
    sat: sum(xs, (s) => s.btc) * 1e8,
  })
  const total = $derived(totals(all))
  const dayKey = (ts: number) => new Date(ts * 1000).toLocaleDateString(undefined, { year: 'numeric', month: '2-digit', day: '2-digit' })
  const days = $derived.by(() => {
    const by = new Map<string, Session[]>()
    for (const s of all) by.set(dayKey(s.start), [...(by.get(dayKey(s.start)) ?? []), s])
    return [...by.entries()].map(([day, xs]) => ({ day, n: xs.length, ...totals(xs) }))
  })
  const dur = (s: number) => {
    const m = Math.round(s / 60)
    if (m < 60) return `${m} min`
    const h = Math.floor(m / 60)
    return h < 48 ? `${h} h ${m % 60} min` : `${Math.floor(h / 24)} d ${h % 24} h`
  }
  const amount = (v: number, digits = 2) => `${v.toLocaleString(undefined, { minimumFractionDigits: digits, maximumFractionDigits: digits })} ${cur}`
  const sats = (v: number) => `${Math.round(v).toLocaleString()} sat`
  const when = (ts: number) => new Date(ts * 1000).toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })
  const shown = $derived(showAll ? all : all.slice(0, 10))
</script>

<section class="hist">
  <h4>History <span class="muted small">{money ? 'estimated from the pool figures while it ran' : 'time and extra energy'}</span></h4>
  {#if error}
    <p class="muted small">No history: {error}.</p>
  {:else if !all.length}
    <p class="muted small">Nothing yet. Every run is recorded from now on.</p>
  {:else}
    <div class="tot">
      <div><span class="label">All time</span><b>{dur(total.seconds)}</b><small>{all.length} session{all.length === 1 ? '' : 's'}</small></div>
      {#if money}
        <div><span class="label">Earned</span><b>{amount(total.revenue)}</b><small>{sats(total.sat)}</small></div>
        <div><span class="label">Electricity</span><b>{amount(total.cost)}</b><small>{total.kwh.toFixed(1)} kWh extra</small></div>
        <div><span class="label">Profit</span><b class={{ neg: total.revenue - total.cost < 0 }}>{amount(total.revenue - total.cost)}</b><small>plus the heat</small></div>
      {:else}
        <div><span class="label">Extra energy</span><b>{total.kwh.toFixed(1)} kWh</b><small>all of it became heat</small></div>
      {/if}
    </div>

    <table>
      <thead><tr><th>Day</th><th>Time</th>{#if money}<th>Earned</th><th>Electricity</th><th>Profit</th><th>BTC</th>{:else}<th>Extra energy</th>{/if}</tr></thead>
      <tbody>
        {#each days.slice(0, 14) as d (d.day)}
          <tr>
            <td>{d.day} <span class="muted small">{d.n > 1 ? `${d.n} sessions` : ''}</span></td>
            <td>{dur(d.seconds)}</td>
            {#if money}
              <td>{amount(d.revenue)}</td><td>{amount(d.cost)}</td><td class={{ neg: d.revenue - d.cost < 0 }}>{amount(d.revenue - d.cost)}</td><td>{sats(d.sat)}</td>
            {:else}
              <td>{d.kwh.toFixed(2)} kWh</td>
            {/if}
          </tr>
        {/each}
      </tbody>
    </table>

    <details>
      <summary>Sessions ({all.length})</summary>
      <table>
        <thead><tr><th>Started</th><th>Ran</th><th>What</th>{#if money}<th>Earned</th><th>BTC</th>{:else}<th>Extra energy</th>{/if}</tr></thead>
        <tbody>
          {#each shown as s (s.id)}
            <tr>
              <td>{when(s.start)}</td>
              <td>{dur(s.seconds)}</td>
              <td class="label-cell">{s.label}</td>
              {#if money}<td>{s.revenue != null ? amount(s.revenue) : '—'}</td><td>{s.btc != null ? sats(s.btc * 1e8) : '—'}</td>{:else}<td>{s.energy_kwh.toFixed(2)} kWh</td>{/if}
            </tr>
          {/each}
        </tbody>
      </table>
      {#if all.length > 10}<button class="linkish" onclick={() => (showAll = !showAll)}>{showAll ? 'Show fewer' : `Show all ${all.length}`}</button>{/if}
    </details>
  {/if}
</section>

<style>
  .hist { display: grid; gap: 10px; margin-top: 8px; }
  h4 { margin: 0; display: flex; gap: 10px; align-items: baseline; flex-wrap: wrap; }
  .small { font-size: 0.8rem; }
  .muted { color: var(--muted); }
  .tot { display: flex; gap: 24px; flex-wrap: wrap; padding: 10px 14px; border: 1px solid var(--line); border-radius: 12px; }
  .tot div { display: grid; gap: 2px; }
  .tot b { font-size: 1.2rem; font-variant-numeric: tabular-nums; }
  .tot small { color: var(--muted); font-size: 0.75rem; }
  .label { color: var(--muted); font-size: 0.75rem; text-transform: uppercase; letter-spacing: 0.06em; }
  table { width: 100%; border-collapse: collapse; font-size: 0.85rem; font-variant-numeric: tabular-nums; }
  th { text-align: left; color: var(--muted); font-weight: 500; padding: 4px 8px; border-bottom: 1px solid var(--line); }
  td { padding: 4px 8px; border-bottom: 1px solid var(--line); }
  .label-cell { max-width: 220px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .neg { color: var(--warn); }
  summary { cursor: pointer; color: var(--muted); margin: 4px 0; }
  .linkish { background: none; border: none; color: var(--ember); cursor: pointer; padding: 4px 0; font: inherit; }
</style>
