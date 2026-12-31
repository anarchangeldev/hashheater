<script lang="ts">
  import {
    ApiError,
    getMining,
    getMiningState,
    getToken,
    MINING_HIDDEN,
    patchMining,
    type MinerKind,
    type MinerProfile,
    type MiningConfig,
    type MiningState,
    type Revenue,
  } from './api'
  import { edits } from './merge'
  import type { Snapshot } from './types'
  import MiningEarnings from './MiningEarnings.svelte'
  import WorkHistory from './WorkHistory.svelte'

  let { snap, live }: { snap: Snapshot | null; live: boolean } = $props()

  const w = $derived(live ? snap?.workload ?? null : null)
  const mining = $derived(w?.mode === 'mining')

  /** Mirrors PRESETS in crates/core/src/workload/miner.rs. Fees and support as of 2026-12. */
  const MINERS: { kind: MinerKind; name: string; releases: string; device: string; note: string }[] = [
    {
      kind: 'srb_miner',
      name: 'SRBMiner-MULTI',
      releases: 'https://github.com/doktor83/SRBMiner-Multi/releases',
      device: 'GPU',
      note: 'Closed source; dev fee 0.85–2 % depending on the algorithm.',
    },
    {
      kind: 'one_zero_miner',
      name: 'OneZeroMiner',
      releases: 'https://github.com/OneZeroMiner/onezerominer/releases',
      device: 'GPU',
      note: 'Closed source; 1 % dev fee on pearlhash.',
    },
    {
      kind: 'lol_miner',
      name: 'lolMiner',
      releases: 'https://github.com/Lolliedieb/lolMiner-releases/releases',
      device: 'GPU',
      note: 'Closed source; ~2 % dev fee. The “_cln” build triggers antivirus less.',
    },
    {
      kind: 'xmrig',
      name: 'XMRig',
      releases: 'https://github.com/xmrig/xmrig/releases',
      device: 'CPU',
      note: 'Open source (GPL); 1 % donation by default.',
    },
    {
      kind: 'custom',
      name: 'Custom',
      releases: '',
      device: 'any',
      note: 'Any miner: you give the executable and its whole command line.',
    },
  ]
  const PLACEHOLDERS = '{pool} {wallet} {worker} {password} {algorithm} {api_port}'
  const API_LIKE = MINERS.filter((m) => m.kind !== 'custom')
  const argsText = (p: MinerProfile) => p.extra_args.join('\n')
  function setArgs(p: MinerProfile, v: string) {
    p.extra_args = v.split('\n').map((l) => l.trim()).filter((l) => l.length > 0)
  }

  /** hashrate.no's figure in CZK (2026-12-29, 22.98 CZK/USD); other currencies start at 0. */
  const czk = (v: number) => ((cfgCurrency() ?? 'CZK') === 'CZK' ? v : 0)
  const cfgCurrency = () => ms?.currency

  /** Starting points (figures for an RTX 5070, 2026-12-29); the user fills in the miner path and the wallet. */
  const TEMPLATES: { label: string; hint: string; make: () => Partial<MinerProfile> }[] = [
    {
      label: 'Pearl → BTC (unMineable)',
      hint: 'Wallet: BTC:<your BTC address>. 1 % fee, paid in BTC from 0.00075 BTC. Earnings as on hashrate.no for Pearl — update the figure now and then.',
      make: () => ({
        name: 'Pearl → BTC (unMineable)',
        miner: 'srb_miner',
        algorithm: 'pearlhash',
        pool: 'stratum+tcp://pearlpow.unmineable.com:3333',
        revenue: { source: 'fixed', per_day: czk(31.8) },
        hashrate_hs: 117.8e12,
        power_w: 129,
      }),
    },
    {
      label: 'Pearl → BTC (Kryptex)',
      hint: 'Wallet: your Kryptex account (krx…); the worker name is added to it for you. Kryptex converts to BTC; 3 % fee. Earnings come live from the Kryptex pool and the Pearl price (turn on live prices). For small, frequent payouts choose Lightning in your Kryptex account.',
      make: () => ({
        name: 'Pearl → BTC (Kryptex)',
        miner: 'srb_miner',
        algorithm: 'pearlhash',
        pool: 'stratum+tcp://prl-eu.kryptex.network:7048',
        worker: 'pc',
        revenue: { source: 'kryptex', coin: 'prl', price_id: 'pearl-2', miner_fee_pct: 2 },
        hashrate_hs: 135e12,
        power_w: 206,
      }),
    },
    {
      label: 'Pearl direct (HeroMiners)',
      hint: 'Wallet: your Pearl (PRL) address. ~1 % fee, paid in PRL.',
      make: () => ({
        name: 'Pearl direct',
        miner: 'srb_miner',
        algorithm: 'pearlhash',
        pool: 'stratum+tcp://de.pearl.herominers.com:1200',
        revenue: { source: 'fixed', per_day: czk(31.8) },
        hashrate_hs: 117.8e12,
        power_w: 129,
      }),
    },
    {
      label: 'NiceHash Octopus (BTC)',
      hint: 'Wallet: your NiceHash mining address (needs a NiceHash account with ID verification). Live prices from NiceHash.',
      make: () => ({
        name: 'NiceHash Octopus (BTC)',
        miner: 'lol_miner',
        algorithm: 'OCTOPUS',
        pool: 'stratum+tcp://octopus.auto.nicehash.com:9200',
        revenue: { source: 'nicehash', algorithm: 'OCTOPUS' },
        hashrate_hs: 83.6e6,
        power_w: 164,
      }),
    },
    {
      label: 'zpool → BTC',
      hint: 'Wallet: your BTC address; password c=BTC. Live prices from zpool. Enter your hashrate for the algorithm.',
      make: () => ({
        name: 'zpool EvrProgPow (BTC)',
        miner: 'srb_miner',
        algorithm: 'evrprogpow',
        pool: 'stratum+tcp://evrprogpow.eu.mine.zpool.ca:1330',
        password: 'c=BTC',
        revenue: { source: 'zpool', algorithm: 'evrprogpow' },
      }),
    },
    {
      label: 'Monero on the CPU',
      hint: 'XMRig; wallet: your Monero address; pool: any Monero pool.',
      make: () => ({ name: 'Monero (CPU)', miner: 'xmrig', algorithm: 'rx/0', pool: '', revenue: { source: 'none' } }),
    },
    {
      label: 'Monero via P2Pool (no pool fee)',
      hint: 'Run a Monero node and P2Pool on this PC first; P2Pool pays your Monero address (given to P2Pool) directly, no fee, nobody holds your coins. XMRig connects to P2Pool locally.',
      make: () => ({ name: 'Monero via P2Pool', miner: 'xmrig', algorithm: 'rx/0', pool: '127.0.0.1:3333', wallet: 'x', revenue: { source: 'none' } }),
    },
    {
      label: 'Solo lottery (Monero)',
      hint: 'XMRig mines straight against your own Monero node (monerod with RPC on). Nothing for a long time — or a whole block at once. Wallet: your Monero address.',
      make: () => ({ name: 'Solo lottery (Monero)', miner: 'xmrig', algorithm: 'rx/0', pool: '127.0.0.1:18081', extra_args: ['--daemon'], revenue: { source: 'none' } }),
    },
    {
      label: 'Custom miner',
      hint: 'Any miner: enter its executable and its whole command line, one argument per line, using {pool} {wallet} {worker} {password} {algorithm} {api_port}.',
      make: () => ({ name: 'Custom', miner: 'custom', custom_heats: 'gpu', api_like: 'none', extra_args: ['-o', '{pool}', '-u', '{wallet}.{worker}'], revenue: { source: 'none' } }),
    },
  ]
  let lastHint = $state('')

  const presetOf = (k: MinerKind) => MINERS.find((m) => m.kind === k)

  const UNITS: [string, number][] = [
    ['H/s', 1],
    ['kH/s', 1e3],
    ['MH/s', 1e6],
    ['GH/s', 1e9],
    ['TH/s', 1e12],
  ]

  let cfg = $state<MiningConfig | null>(null)
  let ms = $state<MiningState | null>(null)
  let busy = $state(false)
  let message = $state('')
  let saved = $state('')
  let open = $state<string | null>(null)
  const remote = $derived(
    cfg?.profiles.some((p) => p.wallet === MINING_HIDDEN || p.binary === MINING_HIDDEN) ?? false,
  )

  // The setup as the core has it; only what differs from it is saved.
  let loaded: MiningConfig | null = null
  function adopt(c: MiningConfig) {
    cfg = c
    loaded = structuredClone(c)
  }

  async function load() {
    try {
      const c = await getMining()
      c.gaming ??= { enabled: true, detect_libraries: true, programs: [], ignore: [], resume_after_s: 60 }
      c.prices.account_stats ??= false
      adopt(c)
    } catch {
      cfg = null
    }
  }
  async function refresh() {
    try {
      ms = await getMiningState()
    } catch {
      ms = null
    }
  }
  $effect(() => {
    if (!live) return
    // Once: a reconnect must not replace what is being edited.
    if (!cfg) load()
    refresh()
    const t = setInterval(refresh, 5000)
    return () => clearInterval(t)
  })

  function newId() {
    let i = (cfg?.profiles.length ?? 0) + 1
    while (cfg?.profiles.some((p) => p.id === `profile-${i}`)) i++
    return `profile-${i}`
  }

  function add(t: (typeof TEMPLATES)[number]) {
    if (!cfg) return
    const p: MinerProfile = {
      id: newId(),
      name: '',
      miner: 'srb_miner',
      binary: null,
      algorithm: '',
      pool: '',
      wallet: '',
      worker: '',
      password: '',
      api_port: null,
      extra_args: [],
      custom_heats: 'gpu',
      api_like: 'none',
      revenue: { source: 'none' },
      hashrate_hs: null,
      power_w: null,
      ...t.make(),
    }
    cfg.profiles.push(p)
    open = p.id
    lastHint = t.hint
  }

  function remove(id: string) {
    if (!cfg) return
    cfg.profiles = cfg.profiles.filter((p) => p.id !== id)
    if (cfg.selected === id) cfg.selected = null
  }

  function move(i: number, d: number) {
    if (!cfg) return
    const j = i + d
    if (j < 0 || j >= cfg.profiles.length) return
    const ps = cfg.profiles
    ;[ps[i], ps[j]] = [ps[j], ps[i]]
  }

  function setRevenue(p: MinerProfile, source: Revenue['source']) {
    const algo = 'algorithm' in p.revenue ? p.revenue.algorithm : p.algorithm
    p.revenue =
      source === 'none'
        ? { source }
        : source === 'script'
          ? { source, command: 'command' in p.revenue ? p.revenue.command : '', args: [] }
        : source === 'fixed'
          ? { source, per_day: 'per_day' in p.revenue ? p.revenue.per_day : 0 }
        : source === 'kryptex'
          ? { source, coin: 'prl', price_id: 'pearl-2', miner_fee_pct: p.miner === 'srb_miner' ? 2 : 1 }
          : { source, algorithm: algo }
  }

  /** Hashrate editor: value in the unit that fits. */
  function hrParts(h: number | null): [number | null, number] {
    if (h == null) return [null, 1e6]
    const u = [...UNITS].reverse().find(([, f]) => h >= f) ?? UNITS[0]
    return [Number((h / u[1]).toPrecision(6)), u[1]]
  }
  function setHr(p: MinerProfile, value: string, factor: number) {
    const v = Number(value)
    p.hashrate_hs = value.trim() && Number.isFinite(v) && v > 0 ? v * factor : null
  }

  /** Send a change of the setup; the core answers with the whole setup. */
  async function send(change: unknown, done: (now: MiningConfig) => void) {
    message = ''
    saved = ''
    if (!getToken()) {
      message = 'Add the API token in Settings first.'
      return
    }
    busy = true
    try {
      if (change !== undefined) done(await patchMining(change))
      saved = 'Saved.'
      refresh()
    } catch (e) {
      message = e instanceof ApiError ? e.message : String(e)
    } finally {
      busy = false
    }
  }

  async function save() {
    if (!cfg) return
    const clean: MiningConfig = {
      ...$state.snapshot(cfg),
      profiles: cfg.profiles.map((p) => ({
        ...$state.snapshot(p),
        binary: p.binary?.trim() ? p.binary.trim() : null,
        pool: p.pool.trim(),
        wallet: p.wallet.trim(),
        worker: p.worker.trim(),
        algorithm: p.algorithm.trim(),
        api_port: p.api_port ? Number(p.api_port) : null,
        power_w: p.power_w ? Number(p.power_w) : null,
      })),
    }
    await send(edits(loaded, clean), adopt)
  }

  /** Only the choice is sent: profiles being edited are neither saved nor lost. */
  const runThis = (id: string, lane: 'main' | 'cpu') => {
    const choice = { switching: 'manual', selected: id }
    return send(lane === 'cpu' ? { cpu_lane: choice } : choice, (now) => {
      for (const c of [cfg, loaded]) {
        if (!c) continue
        Object.assign(c, { switching: now.switching, selected: now.selected })
        Object.assign(c.cpu_lane, { switching: now.cpu_lane.switching, selected: now.cpu_lane.selected })
      }
    })
  }
  /** Both lanes' profiles, for the table. */
  const rows = $derived([
    ...(ms?.profiles ?? []).map((p) => ({ ...p, lane: 'main' as const, lms: ms! })),
    ...(ms?.cpu_lane?.profiles ?? []).map((p) => ({ ...p, lane: 'cpu' as const, lms: ms!.cpu_lane! })),
  ])
  const cpuOnly = (p: MinerProfile) => p.miner === 'xmrig' || (p.miner === 'custom' && p.custom_heats === 'cpu')

  const cur = $derived(ms?.currency ?? 'CZK')
  const money = (v: number | null | undefined) =>
    v == null ? '—' : `${Math.abs(v) < 10 ? v.toFixed(2) : v.toFixed(0)} ${cur}`
  const btc = (v: number | null | undefined) => (v == null ? '' : `${(v * 1e8).toFixed(0)} sat`)
  const hr = (h: number | null) => {
    if (h == null) return '—'
    const u = [...UNITS].reverse().find(([, f]) => h >= f) ?? UNITS[0]
    return `${(h / u[1]).toPrecision(4)} ${u[0]}`
  }
  const when = (ts: number) => new Date(ts * 1000).toLocaleString()
  const nameOf = (id: string | null) => rows.find((p) => p.id === id)?.name ?? id ?? '—'
</script>

{#if live && cfg}
  <section class="card mining">
    <h3>Mining</h3>

    {#if ms}
      <MiningEarnings {w} {ms} {cfg} />
      <WorkHistory mode="mining" />
      <p class="muted small">
        {ms.switching === 'auto' ? 'Automatic' : 'Manual'} ·
        {mining && w?.state === 'running' ? 'mining' : 'would run'}: <b>{nameOf(ms.active)}</b>
        {#if ms.cpu_lane} · on the CPU ({ms.cpu_lane.switching === 'auto' ? 'automatic' : 'manual'}): <b>{nameOf(ms.cpu_lane.active)}</b>{/if}
        {#if ms.last_switch?.ts} · last switch {when(ms.last_switch.ts)} ({ms.last_switch.reason}){/if}
      </p>
      {#if mining && w?.state === 'failed'}<p class="warn">{w.stopped?.reason}</p>{/if}
      {#if rows.length}
        <table>
          <thead>
            <tr><th>Profile</th><th>Hashrate</th><th>Power</th><th>Earns / day</th><th>Electricity</th><th>Profit / day</th><th></th></tr>
          </thead>
          <tbody>
            {#each rows as p (p.id)}
              <tr class={{ active: p.id === p.lms.active }}>
                <td>
                  {p.name}{#if p.lane === 'cpu'}<span class="est">CPU</span>{/if}
                  {#if !p.ready}<div class="warn small">{p.reason}</div>{:else if p.estimate.note}<div class="muted small">{p.estimate.note}</div>{/if}
                </td>
                <td class="num">{hr(p.estimate.hashrate_hs)}{#if p.estimate.hashrate_measured}<span class="est">measured</span>{/if}</td>
                <td class="num">{p.estimate.power_w != null ? `${Math.round(p.estimate.power_w)} W` : '—'}</td>
                <td class="num">{money(p.estimate.revenue_day)} <span class="muted small">{btc(p.estimate.revenue_btc_day)}</span></td>
                <td class="num">{money(p.estimate.power_cost_day)}</td>
                <td class={['num', { ok: (p.estimate.profit_day ?? 0) > 0, warn: (p.estimate.profit_day ?? 0) < 0 }]}>{money(p.estimate.profit_day)}</td>
                <td>
                  {#if !remote && !(p.lms.switching === 'manual' && p.id === p.lms.active)}
                    <button class="ghost small" disabled={busy} onclick={() => runThis(p.id, p.lane)}>Run this</button>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
      <p class="muted small">
        {#if !ms.prices.enabled}
          Live prices are off: estimates use only what you entered.
        {:else if ms.prices.age_s != null}
          Prices from {Math.round(ms.prices.age_s / 60)} min ago{#if ms.prices.btc_price} · 1 BTC = {ms.prices.btc_price.toLocaleString()} {cur}{/if}.
        {:else}
          Waiting for prices…
        {/if}
        {#if ms.prices.error}<span class="warn"> {ms.prices.error}</span>{/if}
        Estimates are pool figures × your hashrate, minus pool fees; the miner's dev fee is subtracted only for Kryptex profiles.
      </p>
    {/if}

    {#if remote}
      <p class="muted">Mining is set up on that machine itself — wallets and miner paths stay private there.</p>
    {:else}
      <h4>Profiles</h4>
      <p class="muted small">
        HashHeater never downloads miners: get one from its official release page, unzip it and enter the path to the
        executable. Antivirus programs often flag miners; add an exception only for a file from that page. The wallet goes only
        to the miner on this machine: never logged, never shared with the fleet, hidden from other devices.
      </p>
      {#each cfg.profiles as p, i (p.id)}
        <details open={open === p.id} ontoggle={(e) => { if (e.currentTarget.open) open = p.id }}>
          <summary>
            <b>{p.name || p.id}</b> <span class="muted small">{presetOf(p.miner)?.name ?? 'no miner'} · {p.algorithm || '—'}</span>
            {#if cfg.selected === p.id}<span class="est">selected</span>{/if}
          </summary>
          <div class="miners">
            {#each MINERS as m (m.kind)}
              <button class={['miner', { active: p.miner === m.kind }]} onclick={() => (p.miner = m.kind)} disabled={busy}>{m.name} <small>{m.device}</small></button>
            {/each}
          </div>
          {#if presetOf(p.miner)}
            <p class="muted small">{presetOf(p.miner)?.note} {#if presetOf(p.miner)?.releases}<a href={presetOf(p.miner)?.releases} target="_blank" rel="noreferrer">Official release page</a>.{/if}</p>
          {/if}
          <div class="form">
            <label><span>Name</span><input bind:value={p.name} placeholder="e.g. NiceHash (BTC)" /></label>
            <label><span>Miner executable</span><input bind:value={p.binary} placeholder="full path to the .exe" spellcheck="false" /></label>
            {#if p.miner === 'custom'}
              <label class="tall">
                <span>Command line<br /><small class="muted">one argument per line; {PLACEHOLDERS} are filled in from the fields below</small></span>
                <textarea rows="6" value={argsText(p)} onchange={(e) => setArgs(p, e.currentTarget.value)} spellcheck="false" placeholder={'-o\n{pool}\n-u\n{wallet}.{worker}'}></textarea>
              </label>
              <label>
                <span>It heats</span>
                <select bind:value={p.custom_heats}>
                  <option value="gpu">the graphics card</option>
                  <option value="cpu">the processor</option>
                  <option value="both">both</option>
                </select>
              </label>
              <label>
                <span>Its API works like</span>
                <select bind:value={p.api_like}>
                  <option value="none">none (stats from the sensors only)</option>
                  {#each API_LIKE as m (m.kind)}<option value={m.kind}>{m.name}</option>{/each}
                </select>
              </label>
              <label><span>API port</span><input type="number" min="1" max="65535" bind:value={p.api_port} placeholder="the preset's" /></label>
            {/if}
            <label><span>Algorithm (miner's name)</span><input bind:value={p.algorithm} spellcheck="false" /></label>
            <label><span>Pool</span><input bind:value={p.pool} placeholder="stratum+tcp://host:port" spellcheck="false" /></label>
            <label><span>Wallet / BTC address</span><input type="password" bind:value={p.wallet} autocomplete="off" spellcheck="false" /></label>
            <label><span>Worker name</span><input bind:value={p.worker} placeholder="hashheater" spellcheck="false" /></label>
            <label><span>Pool password</span><input bind:value={p.password} placeholder="x (zpool: c=BTC)" autocomplete="off" spellcheck="false" /></label>
            <label>
              <span>Earnings from</span>
              <select value={p.revenue.source} onchange={(e) => setRevenue(p, e.currentTarget.value as Revenue['source'])}>
                <option value="none">nothing (by hand only)</option>
                <option value="nicehash">NiceHash price list</option>
                <option value="zpool">zpool price list</option>
                <option value="kryptex">Kryptex pool (live)</option>
                <option value="fixed">a figure I enter</option>
                <option value="script">a script of mine</option>
              </select>
            </label>
            {#if 'algorithm' in p.revenue}
              <label><span>Algorithm in that list</span><input bind:value={p.revenue.algorithm} spellcheck="false" /></label>
            {:else if p.revenue.source === 'script'}
              <label><span>Script</span><input bind:value={p.revenue.command} placeholder="full path to the program" spellcheck="false" /></label>
              <label class="tall">
                <span>Its arguments<br /><small class="muted">one per line</small></span>
                <textarea rows="2" value={p.revenue.args.join('\n')} onchange={(e) => { if (p.revenue.source === 'script') p.revenue.args = e.currentTarget.value.split('\n').map((l) => l.trim()).filter((l) => l) }} spellcheck="false"></textarea>
              </label>
              <p class="muted small">
                HashHeater runs it every {cfg.prices.refresh_min} min (20 s at most) and reads the first number it prints as the
                earnings per day in {cur}. It gets HASHHEATER_HASHRATE_HS, HASHHEATER_POWER_W, HASHHEATER_CURRENCY and
                HASHHEATER_ALGORITHM. It can be set only on this machine.
              </p>
            {:else if p.revenue.source === 'kryptex'}
              <label><span>Kryptex coin</span><input bind:value={p.revenue.coin} placeholder="prl" spellcheck="false" /></label>
              <label><span>CoinGecko id</span><input bind:value={p.revenue.price_id} placeholder="pearl-2" spellcheck="false" /></label>
              <label><span>Miner's dev fee</span><span class="row"><input type="number" min="0" max="20" step="0.1" bind:value={p.revenue.miner_fee_pct} /> <span class="muted">%</span></span></label>
              <p class="muted small">
                Your share of the coin's network hashrate × blocks per day × block reward, less the pool's PPS+ fee and the
                miner's dev fee, at the CoinGecko price — what PPS+ pays on average.
              </p>
            {:else if p.revenue.source === 'fixed'}
              <label><span>Earns per day ({cur})</span><input type="number" min="0" step="0.1" bind:value={p.revenue.per_day} /></label>
            {/if}
            <label>
              <span>Expected hashrate</span>
              <span class="row">
                <input type="number" min="0" value={hrParts(p.hashrate_hs)[0]} onchange={(e) => setHr(p, e.currentTarget.value, hrParts(p.hashrate_hs)[1])} />
                <select value={hrParts(p.hashrate_hs)[1]} onchange={(e) => { const v = hrParts(p.hashrate_hs)[0]; if (v != null) setHr(p, String(v), Number(e.currentTarget.value)) }}>
                  {#each UNITS as [u, f] (u)}<option value={f}>{u}</option>{/each}
                </select>
              </span>
            </label>
            <label><span>Expected power</span><span class="row"><input type="number" min="0" bind:value={p.power_w} /> <span class="muted">W</span></span></label>
          </div>
          <p class="muted small">
            Hashrate and power for your card: <a href="https://hashrate.no/gpus" target="_blank" rel="noreferrer">hashrate.no</a>. Once the
            profile has run for a minute, HashHeater uses what the miner measures instead.
          </p>
          <div class="row">
            <button class="ghost small" onclick={() => move(i, -1)} disabled={i === 0}>↑</button>
            <button class="ghost small" onclick={() => move(i, 1)} disabled={i === cfg.profiles.length - 1}>↓</button>
            <button class="ghost small" onclick={() => (cfg!.selected = p.id)}>Select</button>
            <button class="ghost small danger" onclick={() => remove(p.id)}>Remove</button>
          </div>
        </details>
      {/each}
      <div class="row add">
        <span class="muted small">Add:</span>
        {#each TEMPLATES as t (t.label)}<button class="ghost small" title={t.hint} onclick={() => add(t)} disabled={busy || cfg.profiles.length >= 16}>{t.label}</button>{/each}
      </div>
      {#if lastHint}<p class="muted small">{lastHint}</p>{/if}
      <h4>How it runs <span class="muted small">· saved as you change it</span></h4>
      <div class="grid" onchange={() => save()}>
        <fieldset>
          <legend>Choosing the profile</legend>
          <label class="row"><input type="radio" bind:group={cfg.switching} value="manual" /> By hand: the selected profile ({nameOf(cfg.selected) || 'first ready'})</label>
          <label class="row"><input type="radio" bind:group={cfg.switching} value="auto" /> Automatically: the most profitable ready profile</label>
          {#if cfg.switching === 'auto'}
            <div class="form small-form">
              <label><span>Switch at most every</span><input type="number" min="1" max="1440" bind:value={cfg.auto.min_minutes} /> <span class="muted">min</span></label>
              <label><span>Only for a gain of at least</span><input type="number" min="0" max="100" bind:value={cfg.auto.min_gain_pct} /> <span class="muted">%</span></label>
              <label class="row"><input type="checkbox" bind:checked={cfg.auto.subtract_power} /> Rank by profit after electricity (off: by earnings alone — the heat is wanted anyway)</label>
            </div>
          {/if}
        </fieldset>
        <fieldset>
          <legend>Processor too</legend>
          <label class="row"><input type="checkbox" bind:checked={cfg.cpu_lane.enabled} /> Run a CPU profile next to the graphics card's</label>
          <p class="muted small">
            CPU-only profiles (XMRig, or a custom miner set to the processor) then run in their own lane, at the same time as
            the main profile. Off: one miner at a time.
          </p>
          {#if cfg.cpu_lane.enabled}
            <label class="row"><input type="radio" bind:group={cfg.cpu_lane.switching} value="manual" /> By hand:
              <select bind:value={cfg.cpu_lane.selected}>
                <option value={null}>first ready</option>
                {#each cfg.profiles.filter(cpuOnly) as p (p.id)}<option value={p.id}>{p.name || p.id}</option>{/each}
              </select>
            </label>
            <label class="row"><input type="radio" bind:group={cfg.cpu_lane.switching} value="auto" /> Automatically: the most profitable CPU profile</label>
            {#if !cfg.profiles.some(cpuOnly)}<p class="warn small">No CPU profile yet: add “Monero on the CPU” below.</p>{/if}
          {/if}
        </fieldset>
        <fieldset>
          <legend>Live prices</legend>
          <label class="row"><input type="checkbox" bind:checked={cfg.prices.enabled} /> Fetch public price lists</label>
          <p class="muted small">
            Every {cfg.prices.refresh_min} min HashHeater reads the public NiceHash, zpool or Kryptex pool figures (only
            those your profiles use) and the coin and BTC prices from CoinGecko. Nothing about this PC or your wallet is sent.
          </p>
          <label class="row"><input type="checkbox" bind:checked={cfg.prices.account_stats} disabled={!cfg.prices.enabled} /> Also show my Kryptex account: workers and unpaid balance</label>
          <p class="muted small">This sends your Kryptex account id (krx…, which the pool knows anyway) to pool.kryptex.com. Other devices never see the figures.</p>
          <div class="form small-form">
            <label><span>Fetch every</span><input type="number" min="2" max="1440" bind:value={cfg.prices.refresh_min} onchange={() => { if (cfg) cfg.prices.refresh_min = Math.min(1440, Math.max(2, Number(cfg.prices.refresh_min) || 10)) }} /> <span class="muted">min</span></label>
          </div>
        </fieldset>
        {#if cfg.gaming}
          <fieldset>
            <legend>Gaming</legend>
            <label class="row"><input type="checkbox" bind:checked={cfg.gaming.enabled} /> Pause mining while a game runs</label>
            {#if cfg.gaming.enabled}
              <label class="row"><input type="checkbox" bind:checked={cfg.gaming.detect_libraries} /> Recognise games from Steam, Epic, GOG, Xbox, EA, Ubisoft and Riot by where they are installed</label>
              <label class="form tall-label">
                <span>Also these programs<br /><small class="muted">one name per line, e.g. cs2.exe</small></span>
                <textarea rows="2" value={cfg.gaming.programs.join('\n')} onchange={(e) => { if (cfg?.gaming) cfg.gaming.programs = e.currentTarget.value.split('\n').map((l) => l.trim()).filter((l) => l) }} spellcheck="false"></textarea>
              </label>
              <label class="form tall-label">
                <span>Never these<br /><small class="muted">a launcher that sits in a games folder</small></span>
                <textarea rows="2" value={cfg.gaming.ignore.join('\n')} onchange={(e) => { if (cfg?.gaming) cfg.gaming.ignore = e.currentTarget.value.split('\n').map((l) => l.trim()).filter((l) => l) }} spellcheck="false"></textarea>
              </label>
              <div class="form small-form">
                <label><span>Resume after the game closes</span><input type="number" min="0" max="3600" bind:value={cfg.gaming.resume_after_s} /> <span class="muted">s</span></label>
              </div>
            {/if}
            <p class="muted small">
              HashHeater only looks at program names and paths every few seconds and only stops its own miner — nothing on
              your system, your graphics card or your games is changed.
            </p>
          </fieldset>
        {/if}
      </div>

      <button class="primary" onclick={() => save()} disabled={busy}>Save mining setup</button> <span class="ok small">{saved}</span>
      {#if message}<p class="warn">{message}</p>{/if}
    {/if}
  </section>
{/if}

<style>
  .small { font-size: 0.8rem; }
  .warn { color: var(--warn); }
  .ok { color: var(--ok); }
  .mining a { color: var(--ember-2); }
  h4 { margin: 18px 0 4px; }
  table { width: 100%; border-collapse: collapse; font-size: 0.88rem; margin: 10px 0; }
  th { text-align: left; color: var(--muted); font-weight: 500; padding: 4px 6px; border-bottom: 1px solid var(--line); }
  td { padding: 5px 6px; border-bottom: 1px dashed var(--panel-2); vertical-align: top; }
  tr.active td { background: rgba(255, 140, 60, 0.07); }
  .est { font-size: 0.65rem; border: 1px solid var(--line); border-radius: 6px; padding: 0 5px; margin-left: 6px; color: var(--muted); }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(300px, 1fr)); gap: 12px; margin: 12px 0; align-items: start; }
  fieldset { border: 1px solid var(--line); border-radius: 12px; padding: 10px 14px; display: grid; gap: 6px; align-content: start; }
  legend { color: var(--muted); font-size: 0.85rem; padding: 0 6px; }
  details { border: 1px solid var(--line); border-radius: 12px; padding: 8px 12px; margin: 8px 0; }
  summary { cursor: pointer; }
  .miners { display: flex; gap: 8px; flex-wrap: wrap; margin: 10px 0; }
  button { font: inherit; border-radius: 999px; padding: 6px 14px; cursor: pointer; border: 1px solid var(--line); background: none; color: var(--muted); }
  button:hover:not(:disabled) { color: var(--text); }
  button:disabled { opacity: 0.45; cursor: default; }
  .miner small { font-size: 0.65rem; border: 1px solid var(--line); border-radius: 6px; padding: 0 5px; margin-left: 4px; }
  .miner.active { background: linear-gradient(180deg, var(--ember-2), var(--ember)); border-color: transparent; color: #1a0e08; font-weight: 600; }
  .primary { color: var(--text); border-color: var(--ember); margin-top: 10px; }
  .ghost.small { padding: 3px 10px; font-size: 0.8rem; }
  .danger:hover:not(:disabled) { color: var(--warn); }
  .form { display: grid; gap: 8px; margin: 10px 0; max-width: 680px; }
  .form label { display: grid; grid-template-columns: 190px 1fr; gap: 10px; align-items: center; font-size: 0.9rem; }
  .form label > span:first-child { color: var(--muted); }
  .form label.tall { align-items: start; }
  textarea { width: 100%; font-family: var(--mono, monospace); font-size: 0.85rem; background: var(--panel-2); color: inherit; border: 1px solid var(--line); border-radius: 6px; padding: 6px; }
  .small-form label { grid-template-columns: minmax(0, 1fr) 80px auto; }
  .small-form input { min-width: 0; width: 100%; box-sizing: border-box; }
  .small-form label.row { display: flex; }
  .tall-label { display: grid; gap: 4px; font-size: 0.9rem; }
  .tall-label > span { color: var(--muted); }
  .row { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
  fieldset label.row { flex-wrap: nowrap; align-items: flex-start; font-size: 0.9rem; line-height: 1.35; }
  fieldset label.row > input[type='checkbox'], fieldset label.row > input[type='radio'] { flex: none; margin: 2px 0 0; }
  .row input:not([type='checkbox']):not([type='radio']) { flex: 1; }
  .add { margin-top: 10px; }
  input, select { font: inherit; background: var(--panel-2); color: var(--text); border: 1px solid var(--line); border-radius: 8px; padding: 5px 9px; min-width: 0; }
</style>
