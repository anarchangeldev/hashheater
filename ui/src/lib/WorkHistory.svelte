<script lang="ts">
  // Past work sessions of one mode: all-time totals, days and sessions.
  import { ApiError, getSessions, getSessionTotals, why } from './api'
  import { duration, money, sats } from './format'
  import { poll } from './poll'
  import { currencyOf, type CurrencyTotals, perDay, type Session, type Totals, totals } from './history'

  let { mode, live = true }: { mode: 'mining' | 'science' | 'heat'; live?: boolean } = $props()

  /** The newest runs; the totals cover every one. */
  let all = $state<Session[]>([])
  let sums = $state<CurrencyTotals[]>([])
  let error = $state('')
  let showAll = $state(false)
  async function load() {
    try {
      ;[all, sums] = await Promise.all([getSessions(mode, 1000), getSessionTotals(mode)])
      error = ''
    } catch (e) {
      error = e instanceof ApiError && e.status === 404 ? 'history is off' : why(e)
    }
  }
  // Not at mount: a page opened directly is there before the core answers.
  $effect(() => {
    if (live) return poll(load, 60_000)
  })

  const mining = $derived(mode === 'mining')
  const cur = $derived(currencyOf(sums))
  const total = $derived(totals(sums))
  const count = $derived(sums.reduce((n, s) => n + s.sessions, 0))
  const days = $derived(perDay(all))
  const date = (ts: number) => new Date(ts * 1000).toLocaleDateString(undefined, { year: 'numeric', month: '2-digit', day: '2-digit' })
  const amount = (v: number | null, currency = cur) => (v == null ? '—' : money(v, currency, 2))
  const profit = (t: Totals) => t.revenue - (t.cost ?? 0)
  const when = (ts: number) => new Date(ts * 1000).toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })
  const shown = $derived(showAll ? all : all.slice(0, 10))
</script>

<section class="hist">
  <h4>History <span class="muted small">{mining ? 'earnings estimated from the pool figures while it ran' : 'time and extra energy'}</span></h4>
  {#if error}
    <p class="muted small">No history: {error}.</p>
  {:else if !all.length}
    <p class="muted small">Nothing yet. Every run is recorded from now on.</p>
  {:else}
    <div class="tot">
      <div><span class="label">All time</span><b>{duration(total.seconds)}</b><small>{count} session{count === 1 ? '' : 's'}</small></div>
      {#if mining}
        <div><span class="label">Earned</span><b>{amount(total.revenue)}</b><small>{sats(total.sat / 1e8)}</small></div>
      {/if}
      <div><span class="label">Electricity</span><b>{amount(total.cost)}</b><small>{total.kwh.toFixed(1)} kWh extra, all of it became heat</small></div>
      {#if mining}
        <div><span class="label">Profit</span><b class={{ neg: profit(total) < 0 }}>{amount(profit(total))}</b><small>plus the heat</small></div>
      {/if}
    </div>

    <div class="wide"><table>
      <thead><tr><th>Day</th><th>Time</th>{#if mining}<th>Earned</th><th>Electricity</th><th>Profit</th><th>BTC</th>{:else}<th>Extra energy</th><th>Electricity</th>{/if}</tr></thead>
      <tbody>
        {#each days.slice(0, 14) as d (d.day)}
          <tr>
            <td>{date(d.day)} <span class="muted small">{d.sessions > 1 ? `${d.sessions} sessions` : ''}</span></td>
            <td>{duration(d.seconds)}</td>
            {#if mining}
              <td>{amount(d.revenue)}</td><td>{amount(d.cost)}</td><td class={{ neg: profit(d) < 0 }}>{amount(profit(d))}</td><td>{sats(d.sat / 1e8)}</td>
            {:else}
              <td>{d.kwh.toFixed(2)} kWh</td><td>{amount(d.cost)}</td>
            {/if}
          </tr>
        {/each}
      </tbody>
    </table></div>

    <p class="muted small">
      The same heat from a plain electric heater would have cost the same{mining ? ', so what it earned is the difference' : mode === 'science' ? ', so the research is the difference' : ''}.
      {#if all.some((s) => s.cost == null)}Electricity is recorded from this version on; — means it isn't known.{/if}
    </p>
    {#if sums.some((s) => s.currency && s.currency !== cur)}
      <p class="muted small">Only money in {cur} is added up. What ran at a price in another currency is in the sessions below.</p>
    {/if}

    <details>
      <summary>Sessions ({count})</summary>
      <div class="wide"><table>
        <thead><tr><th>Started</th><th>Ran</th><th>What</th>{#if mining}<th>Earned</th><th>BTC</th>{:else}<th>Extra energy</th>{/if}<th>Electricity</th></tr></thead>
        <tbody>
          {#each shown as s (s.id)}
            <tr>
              <td>{when(s.start)}</td>
              <td>{duration(s.seconds)}</td>
              <td class="label-cell">{s.label}</td>
              {#if mining}<td>{amount(s.revenue, s.currency ?? cur)}</td><td>{sats(s.btc)}</td>{:else}<td>{s.energy_kwh.toFixed(2)} kWh</td>{/if}
              <td>{amount(s.cost, s.currency ?? cur)}</td>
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
  summary { color: var(--muted); margin: 4px 0; }
  .linkish { color: var(--ember); padding: 4px 0; text-decoration: none; }
</style>
