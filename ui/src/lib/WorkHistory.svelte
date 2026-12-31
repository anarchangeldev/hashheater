<script lang="ts">
  // Past work sessions of one mode: all-time totals, days and sessions.
  import { untrack } from 'svelte'
  import { currencyOf, type CurrencyTotals, perDay, type Session, totals } from './history'

  let { mode, live = true }: { mode: 'mining' | 'science' | 'heat'; live?: boolean } = $props()

  /** The newest runs; the totals cover every one. */
  let all = $state<Session[]>([])
  let sums = $state<CurrencyTotals[]>([])
  let error = $state('')
  let showAll = $state(false)
  async function get<T>(url: string): Promise<T> {
    const r = await fetch(url)
    if (!r.ok) throw new Error(r.status === 404 ? 'history is off' : `HTTP ${r.status}`)
    return r.json()
  }
  async function load() {
    try {
      ;[all, sums] = await Promise.all([get<Session[]>(`/api/sessions?mode=${mode}&limit=1000`), get<CurrencyTotals[]>(`/api/sessions/totals?mode=${mode}`)])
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
  const cur = $derived(currencyOf(sums))
  const total = $derived(totals(sums))
  const count = $derived(sums.reduce((n, s) => n + s.sessions, 0))
  const days = $derived(perDay(all))
  const date = (ts: number) => new Date(ts * 1000).toLocaleDateString(undefined, { year: 'numeric', month: '2-digit', day: '2-digit' })
  const dur = (s: number) => {
    const m = Math.round(s / 60)
    if (m < 60) return `${m} min`
    const h = Math.floor(m / 60)
    return h < 48 ? `${h} h ${m % 60} min` : `${Math.floor(h / 24)} d ${h % 24} h`
  }
  const amount = (v: number, currency = cur) => `${v.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 })} ${currency}`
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
      <div><span class="label">All time</span><b>{dur(total.seconds)}</b><small>{count} session{count === 1 ? '' : 's'}</small></div>
      {#if money}
        <div><span class="label">Earned</span><b>{amount(total.revenue)}</b><small>{sats(total.sat)}</small></div>
        <div><span class="label">Electricity</span><b>{amount(total.cost)}</b><small>{total.kwh.toFixed(1)} kWh extra</small></div>
        <div><span class="label">Profit</span><b class={{ neg: total.revenue - total.cost < 0 }}>{amount(total.revenue - total.cost)}</b><small>plus the heat</small></div>
      {:else}
        <div><span class="label">Extra energy</span><b>{total.kwh.toFixed(1)} kWh</b><small>all of it became heat</small></div>
      {/if}
    </div>

    <div class="wide"><table>
      <thead><tr><th>Day</th><th>Time</th>{#if money}<th>Earned</th><th>Electricity</th><th>Profit</th><th>BTC</th>{:else}<th>Extra energy</th>{/if}</tr></thead>
      <tbody>
        {#each days.slice(0, 14) as d (d.day)}
          <tr>
            <td>{date(d.day)} <span class="muted small">{d.sessions > 1 ? `${d.sessions} sessions` : ''}</span></td>
            <td>{dur(d.seconds)}</td>
            {#if money}
              <td>{amount(d.revenue)}</td><td>{amount(d.cost)}</td><td class={{ neg: d.revenue - d.cost < 0 }}>{amount(d.revenue - d.cost)}</td><td>{sats(d.sat)}</td>
            {:else}
              <td>{d.kwh.toFixed(2)} kWh</td>
            {/if}
          </tr>
        {/each}
      </tbody>
    </table></div>

    {#if money && sums.some((s) => s.currency && s.currency !== cur)}
      <p class="muted small">Only money in {cur} is added up. What was estimated in another currency is in the sessions below.</p>
    {/if}

    <details>
      <summary>Sessions ({count})</summary>
      <div class="wide"><table>
        <thead><tr><th>Started</th><th>Ran</th><th>What</th>{#if money}<th>Earned</th><th>BTC</th>{:else}<th>Extra energy</th>{/if}</tr></thead>
        <tbody>
          {#each shown as s (s.id)}
            <tr>
              <td>{when(s.start)}</td>
              <td>{dur(s.seconds)}</td>
              <td class="label-cell">{s.label}</td>
              {#if money}<td>{s.revenue != null ? amount(s.revenue, s.currency ?? cur) : '—'}</td><td>{s.btc != null ? sats(s.btc * 1e8) : '—'}</td>{:else}<td>{s.energy_kwh.toFixed(2)} kWh</td>{/if}
            </tr>
          {/each}
        </tbody>
      </table></div>
      {#if all.length > 10}<button class="linkish" onclick={() => (showAll = !showAll)}>{showAll ? 'Show fewer' : all.length < count ? `Show the last ${all.length}` : `Show all ${count}`}</button>{/if}
    </details>
  {/if}
</section>

<style>
  .hist { display: grid; grid-template-columns: minmax(0, 1fr); gap: 10px; margin-top: 8px; }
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
  .label-cell { max-width: 220px; overflow: hidden; text-overflow: ellipsis; }
  .neg { color: var(--warn); }
  summary { cursor: pointer; color: var(--muted); margin: 4px 0; }
  .linkish { background: none; border: none; color: var(--ember); cursor: pointer; padding: 4px 0; font: inherit; }
</style>
