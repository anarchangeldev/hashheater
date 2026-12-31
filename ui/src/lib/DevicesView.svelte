<script lang="ts">
  import { read, write } from './stored'
  import type { DeviceSample, Snapshot } from './types'

  let { snap }: { snap: Snapshot | null } = $props()

  const KIND: Record<string, string> = { cpu: 'CPU', gpu: 'GPU', board: 'BOARD', storage: 'DISK', computer: 'TOTAL' }
  const ORDER = ['computer', 'cpu', 'gpu', 'board', 'storage']
  const devices = $derived(
    [...(snap?.devices ?? [])].sort((a, b) => ORDER.indexOf(a.kind) - ORDER.indexOf(b.kind) || a.name.localeCompare(b.name)),
  )
  const groups = (d: DeviceSample) => {
    const g: Record<string, NonNullable<DeviceSample['sensors']>> = {}
    for (const s of d.sensors ?? []) (g[s.kind] ??= []).push(s)
    return Object.entries(g)
  }
  // Which groups are open, remembered across snapshots and restarts.
  const STORE = 'hashheater.devices.open'
  let open: Record<string, boolean> = $state(remembered())
  function remembered() {
    try {
      return JSON.parse(read(STORE) ?? '{}') ?? {}
    } catch {
      return {} // damaged: start with the usual ones
    }
  }
  const isOpen = (d: DeviceSample, kind: string) => open[`${d.id}/${kind}`] ?? (kind === 'temperature' && d.kind === 'board')
  function toggled(d: DeviceSample, kind: string, e: Event) {
    const now = (e.currentTarget as HTMLDetailsElement).open
    if (now === isOpen(d, kind)) return
    open[`${d.id}/${kind}`] = now
    write(STORE, JSON.stringify(open))
  }
  const fmt = (v: number, unit: string) => `${unit === 'RPM' || unit === '%' ? Math.round(v) : v.toFixed(1)} ${unit}`
  const LABEL: Record<string, string> = { temperature: 'Temperatures', fan: 'Fans', control: 'Fan control', power: 'Power', voltage: 'Voltages', load: 'Load', clock: 'Clocks', factor: 'Other', data: 'Data', throughput: 'Throughput' }
</script>

<div class="devices">
  {#if !snap}
    <p class="muted">Reading sensors…</p>
  {:else}
    {#each devices as d (d.id)}
      <article class="card">
        <div class="head">
          <span class="kind">{KIND[d.kind] ?? d.kind.toUpperCase()}</span>
          <b>{d.name}</b>
          <span class="muted small">{d.id}</span>
        </div>
        <div class="main num">
          {#if d.power_w}<div><small>power</small><b>{Math.round(d.power_w.value)} W</b>{#if d.power_w.quality === 'estimated'}<span class="est">est.</span>{/if}</div>{/if}
          {#if d.temp_c}<div><small>temp</small><b>{d.temp_c.value.toFixed(1)} °C</b></div>{/if}
          {#if d.load_pct != null}<div><small>load</small><b>{Math.round(d.load_pct)} %</b></div>{/if}
          {#if d.fan_pct != null}<div><small>fan</small><b>{Math.round(d.fan_pct)} %</b></div>{/if}
        </div>
        {#each groups(d) as [kind, list] (kind)}
          <details open={isOpen(d, kind)} ontoggle={(e) => toggled(d, kind, e)}>
            <summary>{LABEL[kind] ?? kind} <span class="muted small">({list.length})</span></summary>
            <ul>
              {#each list as s (s.id)}
                <li><span>{s.label}</span><span class="num">{fmt(s.value, s.unit)}</span></li>
              {/each}
            </ul>
          </details>
        {/each}
      </article>
    {/each}
    <p class="muted small">Board, drive and real CPU power readings come from LibreHardwareMonitor (Windows) when it's running. Sensors that aren't connected on your board can show odd values.</p>
  {/if}
</div>

<style>
  .devices { display: grid; gap: 16px; padding-top: 16px; grid-template-columns: repeat(auto-fit, minmax(min(340px, 100%), 1fr)); align-items: start; }
  .devices > p { grid-column: 1 / -1; }
  .head { display: flex; align-items: baseline; gap: 10px; margin-bottom: 10px; }
  .kind { font-size: 0.7rem; font-weight: 700; letter-spacing: 0.08em; color: var(--ember); border: 1px solid var(--line); padding: 2px 8px; border-radius: 6px; }
  .small { font-size: 0.75rem; }
  .main { display: flex; gap: 22px; margin-bottom: 6px; }
  .main div { display: flex; flex-direction: column; }
  .main small { color: var(--muted); font-size: 0.75rem; }
  .main b { font-size: 1.2rem; }
  details { margin-top: 8px; }
  summary { cursor: pointer; color: var(--muted); font-size: 0.85rem; }
  ul { list-style: none; padding: 0; margin: 6px 0 0; display: grid; gap: 3px; font-size: 0.85rem; }
  li { display: flex; justify-content: space-between; gap: 12px; border-bottom: 1px dashed var(--panel-2); padding: 2px 0; }
</style>
