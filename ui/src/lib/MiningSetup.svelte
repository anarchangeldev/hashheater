<script lang="ts">
  import { ApiError, getMining, getToken, MINING_HIDDEN, putMining, type MinerKind, type MiningConfig } from './api'
  import type { Snapshot } from './types'

  let { snap, live }: { snap: Snapshot | null; live: boolean } = $props()

  const w = $derived(live ? snap?.workload ?? null : null)
  const info = $derived(w?.modes.find((m) => m.mode === 'mining') ?? null)
  const mining = $derived(w?.mode === 'mining')

  /** Mirrors PRESETS in crates/core/src/workload/miner.rs. Fees and support as of 2026-12. */
  const MINERS: {
    kind: MinerKind
    name: string
    releases: string
    algorithm: string
    device: string
    note: string
  }[] = [
    {
      kind: 'srb_miner',
      name: 'SRBMiner-MULTI',
      releases: 'https://github.com/doktor83/SRBMiner-Multi/releases',
      algorithm: 'pearlhash',
      device: 'GPU',
      note: 'Pearl (pearlhash) on RTX 50. Closed source, 2 % dev fee on pearlhash.',
    },
    {
      kind: 'one_zero_miner',
      name: 'OneZeroMiner',
      releases: 'https://github.com/OneZeroMiner/onezerominer/releases',
      algorithm: 'pearlhash',
      device: 'GPU',
      note: 'Pearl (pearlhash) on RTX 50. Closed source, 1 % dev fee on pearlhash.',
    },
    {
      kind: 'lol_miner',
      name: 'lolMiner',
      releases: 'https://github.com/Lolliedieb/lolMiner-releases/releases',
      algorithm: '',
      device: 'GPU',
      note: 'No Pearl; e.g. Octopus (Conflux). Closed source, ~2 % dev fee. The “_cln” build triggers antivirus less.',
    },
    {
      kind: 'xmrig',
      name: 'XMRig',
      releases: 'https://github.com/xmrig/xmrig/releases',
      algorithm: 'rx/0',
      device: 'CPU',
      note: 'Monero (RandomX) on the CPU, also on Apple Silicon. Open source (GPL), 1 % donation by default.',
    },
  ]

  let cfg = $state<MiningConfig | null>(null)
  let busy = $state(false)
  let message = $state('')
  let saved = $state('')
  let showWallet = $state(false)
  const remote = $derived(cfg?.wallet === MINING_HIDDEN || cfg?.binary === MINING_HIDDEN)
  const preset = $derived(MINERS.find((m) => m.kind === cfg?.miner) ?? null)

  async function load() {
    try {
      cfg = await getMining()
    } catch {
      cfg = null
    }
  }
  $effect(() => {
    if (live) load()
  })

  function pick(kind: MinerKind) {
    if (!cfg) return
    const before = MINERS.find((m) => m.kind === cfg!.miner)
    const next = MINERS.find((m) => m.kind === kind)
    // Swap the algorithm only if it was the old miner's default.
    if (!cfg.algorithm || cfg.algorithm === before?.algorithm) cfg.algorithm = next?.algorithm ?? ''
    cfg.miner = kind
  }

  async function save() {
    if (!cfg) return
    message = ''
    saved = ''
    if (!getToken()) {
      message = 'Add the API token in Settings first.'
      return
    }
    busy = true
    try {
      const portStr = String(cfg.api_port ?? '').trim()
      cfg = await putMining({
        ...cfg,
        binary: cfg.binary?.trim() ? cfg.binary.trim() : null,
        pool: cfg.pool.trim(),
        wallet: cfg.wallet.trim(),
        worker: cfg.worker.trim(),
        algorithm: cfg.algorithm.trim(),
        api_port: portStr ? Number(portStr) : null,
      })
      saved = 'Saved.'
    } catch (e) {
      message = e instanceof ApiError ? e.message : String(e)
    } finally {
      busy = false
    }
  }

  const status = $derived.by(() => {
    if (!info) return ''
    if (mining && w?.state === 'running') return 'mining'
    if (mining && w?.state === 'failed') return `failed: ${w.stopped?.reason ?? ''}`
    if (mining && w?.state === 'paused') return 'paused by the guard'
    const a = info.availability
    if (a.state === 'unavailable') return `${a.reason}${a.hint ? ` — ${a.hint}` : ''}`
    if (info.blocked) return info.blocked.message
    return 'ready — pick Mining above to start'
  })
  const fmt = (v: number) => (v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2))
</script>

{#if live && cfg}
  <section class="card mining">
    <h3>Mining setup</h3>
    <p class="muted small">
      Status: <b class={mining && w?.state === 'running' ? 'ok' : ''}>{status}</b>
    </p>
    {#if mining && w?.stats?.length}
      <ul class="stats">
        {#each w.stats as st (st.id)}
          <li><span class="muted small">{st.label}</span><b class="num">{fmt(st.value)} <small>{st.unit}</small></b></li>
        {/each}
      </ul>
    {/if}

    {#if remote}
      <p class="muted">Mining is set up on that machine itself — the wallet and miner path stay private there.</p>
    {:else}
      <div class="miners">
        {#each MINERS as m (m.kind)}
          <button class={['miner', { active: cfg.miner === m.kind }]} onclick={() => pick(m.kind)} disabled={busy}>
            {m.name} <small>{m.device}</small>
          </button>
        {/each}
        <button class={['miner', { active: cfg.miner === 'none' }]} onclick={() => pick('none')} disabled={busy}>None</button>
      </div>
      {#if preset}
        <p class="muted small">
          {preset.note}
          HashHeater never downloads miners: get it from the
          <a href={preset.releases} target="_blank" rel="noreferrer">official release page</a>, unzip it and enter the path to the
          executable below. Antivirus programs often flag miners; add an exception only for a file from that page.
        </p>
        <div class="form">
          <label><span>Miner executable</span><input bind:value={cfg.binary} placeholder="full path, e.g. …\SRBMiner-MULTI.exe" spellcheck="false" /></label>
          <label><span>Algorithm</span><input bind:value={cfg.algorithm} placeholder={preset.algorithm || 'e.g. OCTOPUS'} spellcheck="false" /></label>
          <label><span>Pool</span><input bind:value={cfg.pool} placeholder="stratum+tcp://host:port" spellcheck="false" /></label>
          <label>
            <span>Wallet / account</span>
            <span class="row">
              <input type={showWallet ? 'text' : 'password'} bind:value={cfg.wallet} autocomplete="off" spellcheck="false" />
              <button class="ghost small" onclick={() => (showWallet = !showWallet)}>{showWallet ? 'hide' : 'show'}</button>
            </span>
          </label>
          <label><span>Worker name</span><input bind:value={cfg.worker} placeholder="hashheater" spellcheck="false" /></label>
          <label><span>Pool password</span><input type="password" bind:value={cfg.password} placeholder="x" autocomplete="off" /></label>
          <label><span>API port</span><input type="number" min="1" max="65535" bind:value={cfg.api_port} placeholder="automatic" /></label>
        </div>
        <p class="muted small">
          The wallet goes only to the miner on this machine: it is never logged, never shared with the fleet, and hidden from
          other devices. The miner runs at full power while Mining is on, and stops when HashHeater closes, a part gets too hot,
          or sensors go silent. Earnings depend on the coin's price — check
          <a href="https://hashrate.no/gpus" target="_blank" rel="noreferrer">hashrate.no</a> or
          <a href="https://whattomine.com/gpus" target="_blank" rel="noreferrer">WhatToMine</a>.
        </p>
      {/if}
      <button class="primary" onclick={save} disabled={busy}>Save mining setup</button> <span class="ok small">{saved}</span>
      {#if message}<p class="warn">{message}</p>{/if}
    {/if}
  </section>
{/if}

<style>
  .small { font-size: 0.8rem; }
  .warn { color: var(--warn); }
  .ok { color: var(--ok); }
  .mining a { color: var(--ember-2); }
  .stats { list-style: none; padding: 0; margin: 10px 0; display: flex; gap: 22px; flex-wrap: wrap; }
  .stats li { display: flex; flex-direction: column; gap: 2px; }
  .stats b { font-size: 1.2rem; }
  .miners { display: flex; gap: 8px; flex-wrap: wrap; margin: 10px 0; }
  button { font: inherit; border-radius: 999px; padding: 6px 14px; cursor: pointer; border: 1px solid var(--line); background: none; color: var(--muted); }
  button:hover:not(:disabled) { color: var(--text); }
  button:disabled { opacity: 0.45; cursor: default; }
  .miner small { font-size: 0.65rem; border: 1px solid var(--line); border-radius: 6px; padding: 0 5px; margin-left: 4px; }
  .miner.active { background: linear-gradient(180deg, var(--ember-2), var(--ember)); border-color: transparent; color: #1a0e08; font-weight: 600; }
  .primary { color: var(--text); border-color: var(--ember); }
  .ghost.small { padding: 3px 10px; }
  .form { display: grid; gap: 8px; margin: 12px 0; max-width: 640px; }
  .form label { display: grid; grid-template-columns: 160px 1fr; gap: 10px; align-items: center; font-size: 0.9rem; }
  .form label > span:first-child { color: var(--muted); }
  .row { display: flex; gap: 8px; align-items: center; }
  .row input { flex: 1; }
  input { font: inherit; background: var(--panel-2); color: var(--text); border: 1px solid var(--line); border-radius: 8px; padding: 5px 9px; min-width: 0; }
</style>
