<script lang="ts">
  import type { MiningConfig, MiningState } from './api'
  import type { WorkloadStatus } from './types'

  let {
    w,
    ms,
    cfg,
  }: { w: WorkloadStatus | null; ms: MiningState; cfg: MiningConfig | null } = $props()

  const mining = $derived(w?.mode === 'mining')
  const on = $derived(mining && w?.state === 'running')
  const active = $derived(ms.profiles.find((p) => p.id === (ms.running ?? ms.active)) ?? null)
  const e = $derived(active?.estimate ?? null)
  const cur = $derived(ms.currency)
  const countPower = $derived(cfg?.auto.subtract_power ?? true)
  const stat = (id: string) => w?.stats?.find((s) => s.id === id) ?? null

  /** Ticks every second for the session counter. */
  let now = $state(Date.now() / 1000)
  $effect(() => {
    const t = setInterval(() => (now = Date.now() / 1000), 1000)
    return () => clearInterval(t)
  })

  const money = (v: number | null | undefined, digits = 1) =>
    v == null ? '—' : `${v.toLocaleString(undefined, { minimumFractionDigits: digits, maximumFractionDigits: digits })} ${cur}`
  const sats = (btc: number | null | undefined) => (btc == null ? '—' : `${Math.round(btc * 1e8).toLocaleString()} sat`)
  const UNITS: [string, number][] = [
    ['TH/s', 1e12],
    ['GH/s', 1e9],
    ['MH/s', 1e6],
    ['kH/s', 1e3],
    ['H/s', 1],
  ]
  const hr = (h: number | null | undefined) => {
    if (h == null || !Number.isFinite(h)) return '—'
    const [u, f] = UNITS.find(([, f]) => h >= f) ?? UNITS[UNITS.length - 1]
    return `${(h / f).toLocaleString(undefined, { maximumFractionDigits: 1 })} ${u}`
  }
  const ago = (ts: number | null) => {
    if (ts == null) return '—'
    const s = Math.max(0, now - ts)
    return s < 90 ? `${Math.round(s)} s ago` : s < 5400 ? `${Math.round(s / 60)} min ago` : `${(s / 3600).toFixed(1)} h ago`
  }
  const dur = (s: number) =>
    s < 90 ? `${Math.round(s)} s` : s < 5400 ? `${Math.round(s / 60)} min` : s < 172800 ? `${(s / 3600).toFixed(1)} h` : `${(s / 86400).toFixed(1)} days`

  const headline = $derived(e ? (countPower ? e.profit_day : e.revenue_day) : null)
  /** Earned since mining started this time (estimate × time). */
  const session = $derived(on && w?.since && e?.revenue_day != null ? (e.revenue_day * (now - w.since)) / 86400 : null)
  const fmtDur = (s: number) => {
    const m = Math.floor(s / 60)
    if (m < 60) return `${m} min`
    const h = Math.floor(m / 60)
    return h < 48 ? `${h} h ${m % 60} min` : `${Math.floor(h / 24)} d ${h % 24} h`
  }
  const runFor = $derived(on && w?.since ? fmtDur(Math.max(0, now - w.since)) : null)
  const sessionBtc = $derived(on && w?.since && e?.revenue_btc_day != null ? (e.revenue_btc_day * (now - w.since)) / 86400 : null)
  /** Kryptex's Lightning withdrawal minimum. */
  const LIGHTNING_MIN_BTC = 0.00001
  const toLightning = $derived(e?.revenue_btc_day ? (LIGHTNING_MIN_BTC / e.revenue_btc_day) * 86400 : null)
  const account = $derived(active?.account ?? null)
  /** Kryptex converts the coin to BTC in the account's wallet as it goes,
   * so the pool itself shows nothing unpaid; the balance is on kryptex.com. */
  const converted = $derived(e?.source === 'kryptex' && account != null && !account.unpaid && !account.paid && !account.reward_week)
  const poolHr = $derived(account ? account.workers.filter((x) => x.online).reduce((a, x) => a + (x.hashrate_30m ?? 0), 0) : null)
  const coin = $derived(active && e?.source === 'kryptex' ? (cfg?.profiles.find((p) => p.id === active.id)?.revenue as { coin?: string })?.coin?.toUpperCase() ?? '' : '')
  const accepted = $derived(stat('accepted')?.value ?? null)
  const rejected = $derived(stat('rejected')?.value ?? null)
  const minerHr = $derived.by(() => {
    const s = stat('hashrate')
    if (!s) return null
    const f = UNITS.find(([u]) => u === s.unit)?.[1] ?? 1
    return s.value * f
  })
  const power = $derived(stat('miner_power')?.value ?? e?.power_w ?? null)
</script>

{#if active && e}
  <div class="earn">
    {#if ms.paused}
      <div class="banner pause" role="status">
        <span class="icon">🎮</span>
        <div>
          <b>Paused for gaming</b>{#if ms.paused.game} — {ms.paused.game} is running{/if}.
          {#if ms.paused.resume_in_s != null}Mining resumes in {dur(ms.paused.resume_in_s)}.{:else}Mining resumes a moment after the game closes.{/if}
        </div>
      </div>
    {/if}
    {#if ms.restart && mining}
      <div class="banner restart" role="status">
        <span class="icon">↻</span>
        <div><b>Restarting the miner</b> in {dur(ms.restart.in_s)} (try {ms.restart.attempt}) — {ms.restart.reason}</div>
      </div>
    {/if}

    <div class="hero">
      <div class="main">
        <span class="label">{countPower ? 'Profit' : 'Earnings'} per day · {active.name}</span>
        <span class={['big', { neg: (headline ?? 0) < 0 }]}>{money(headline)}</span>
        <span class="sub">
          {#if countPower}{money(e.revenue_day)} earned − {money(e.power_cost_day)} electricity{:else}electricity {money(e.power_cost_day)} not counted — the heat is wanted anyway{/if}
        </span>
      </div>
      <div class="side">
        <div><span class="label">in BTC</span><b>{sats(e.revenue_btc_day)}</b><small>/ day</small></div>
        {#if e.coins_day != null}<div><span class="label">mined</span><b>{e.coins_day.toFixed(3)} {coin}</b><small>/ day</small></div>{/if}
        {#if runFor}<div><span class="label">mining for</span><b>{runFor}</b></div>{/if}
        {#if session != null}<div><span class="label">this session</span><b>{money(session, 2)}</b><small>{sats(sessionBtc)}</small></div>{/if}
      </div>
    </div>

    <div class="tiles">
      <div class="tile">
        <span class="label">Hashrate</span>
        <b>{hr(on ? (minerHr ?? e.hashrate_hs) : e.hashrate_hs)}</b>
        <small>{on && minerHr != null ? 'miner, now' : e.hashrate_measured ? 'measured' : 'expected'}{#if poolHr}&nbsp;· pool {hr(poolHr)} (30 min){/if}</small>
      </div>
      <div class="tile">
        <span class="label">Power</span>
        <b>{power != null ? `${Math.round(power)} W` : '—'}</b>
        <small>{e.power_cost_day != null ? `${money(e.power_cost_day)} / day` : ''}</small>
      </div>
      <div class="tile">
        <span class="label">Shares</span>
        <b>{accepted != null ? accepted.toLocaleString() : '—'}</b>
        <small>{rejected != null ? `${rejected} rejected` : on ? 'waiting for the miner' : 'when mining'}</small>
      </div>
      <div class="tile">
        <span class="label">Mining per Lightning payout</span>
        <b>{toLightning != null ? dur(toLightning) : '—'}</b>
        <small>for the 0.00001 BTC minimum on Kryptex</small>
      </div>
      {#if account}
        <div class="tile">
          {#if converted}
            <span class="label">Your balance</span>
            <b><a href="https://www.kryptex.com/en/dashboard" target="_blank" rel="noopener noreferrer">on kryptex.com ↗</a></b>
            <small>{coin} is converted to BTC in your Kryptex wallet as you mine</small>
          {:else}
            <span class="label">Unpaid at the pool</span>
            <b>{account.unpaid != null ? `${account.unpaid.toFixed(3)} ${coin}` : '—'}</b>
            <small>{account.reward_week != null ? `${account.reward_week.toFixed(3)} this week` : ''}</small>
          {/if}
        </div>
      {/if}
    </div>

    {#if account?.workers.length}
      <ul class="workers">
        {#each account.workers as wk (wk.worker)}
          <li>
            <span class={['dot', { on: wk.online }]}></span>
            <b>{wk.worker}</b>
            <span class="muted">{wk.online ? 'online' : 'offline'} · {hr(wk.hashrate_30m)} · {wk.valid} valid{#if wk.stale} · {wk.stale} stale{/if}{#if wk.invalid} · {wk.invalid} invalid{/if} · last share {ago(wk.last_share)}</span>
          </li>
        {/each}
      </ul>
    {/if}
    {#if e.note}<p class="muted small">{e.note}</p>{/if}
  </div>
{/if}

<style>
  .earn { display: grid; gap: 12px; margin: 6px 0 14px; }
  .small { font-size: 0.8rem; }
  .muted { color: var(--muted); }
  .banner { display: flex; gap: 12px; align-items: center; padding: 10px 14px; border-radius: 12px; font-size: 0.9rem; line-height: 1.45; }
  .banner .icon { font-size: 1.3rem; }
  .banner.pause { background: rgba(120, 160, 255, 0.08); border: 1px solid rgba(120, 160, 255, 0.35); }
  .banner.restart { background: rgba(255, 204, 77, 0.06); border: 1px solid #5a4a1f; color: var(--warn); }
  .hero { display: flex; gap: 28px; flex-wrap: wrap; align-items: flex-end; padding: 16px 18px; border-radius: 16px; background: radial-gradient(120% 140% at 0% 0%, rgba(255, 140, 60, 0.14), transparent 60%), var(--panel-2); }
  .main { display: grid; gap: 2px; }
  .label { color: var(--muted); font-size: 0.75rem; text-transform: uppercase; letter-spacing: 0.06em; }
  .big { font-size: 3rem; font-weight: 800; line-height: 1.05; font-variant-numeric: tabular-nums; background: linear-gradient(180deg, var(--ember-2), var(--ember)); -webkit-background-clip: text; background-clip: text; color: transparent; }
  .big.neg { background: none; color: var(--warn); }
  .sub { color: var(--muted); font-size: 0.85rem; }
  .side { display: flex; gap: 22px; flex-wrap: wrap; margin-left: auto; }
  .side div { display: grid; gap: 2px; }
  .side b { font-size: 1.25rem; font-variant-numeric: tabular-nums; }
  .side small, .tile small { color: var(--muted); font-size: 0.75rem; }
  .tiles { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(170px, 100%), 1fr)); gap: 10px; }
  .tile { display: grid; gap: 3px; padding: 10px 12px; border: 1px solid var(--line); border-radius: 12px; }
  .tile b { font-size: 1.2rem; font-variant-numeric: tabular-nums; }
  .workers { list-style: none; margin: 0; padding: 0; display: grid; gap: 4px; font-size: 0.85rem; }
  .workers li { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
  .dot { width: 8px; height: 8px; border-radius: 50%; background: var(--muted); display: inline-block; }
  .dot.on { background: var(--ok); box-shadow: 0 0 8px var(--ok); }
</style>
