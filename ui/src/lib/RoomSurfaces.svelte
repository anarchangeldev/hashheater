<script lang="ts">
  // What is around the room: walls, windows, floors, and how warm it is behind them.
  import { form } from './form.svelte'
  import RoomBox from './RoomBox.svelte'
  import { KIND_LABEL, MIN_DESCRIBED_SHARE, PRESETS, SCAN_MAX_BYTES, describedShare, faceOf, isOpening, parseRoomPlan, resolveAreas, type ScanResult } from './room'
  import { settings, type Boundary, type BoundaryKind, type Face, type Side } from './settings.svelte'
  import WeatherPlace from './WeatherPlace.svelte'

  let { live }: { live: boolean } = $props()

  // Room scan import (RoomPlan JSON). Parsed here in the page; nothing is uploaded.
  let scan = $state<ScanResult | null>(null)
  let scanError = $state('')
  async function pickScan(e: Event) {
    const input = e.currentTarget as HTMLInputElement
    const file = input.files?.[0]
    input.value = ''
    scan = null
    scanError = ''
    if (!file) return
    if (file.size > SCAN_MAX_BYTES) {
      scanError = `That file is ${(file.size / 1048576).toFixed(0)} MB; a room scan is far smaller.`
      return
    }
    try {
      scan = parseRoomPlan(await file.text())
    } catch (err) {
      scanError = err instanceof Error ? err.message : String(err)
    }
  }
  function useScan() {
    if (!scan) return
    settings.room = { ...scan.geometry }
    // The scan's windows replace the old windows only if it found any (scans
    // miss windows), likewise doors; what's behind each wall stays.
    // A door says so in its name; any other opening counts as a window.
    const isWindow = (b: Boundary) => !/door|dveř|dvere|opening|průchod/i.test(b.name)
    const hasWindows = scan.counts.windows > 0
    const hasDoors = scan.counts.doors + scan.counts.openings > 0
    const keep = settings.boundaries.filter((b: Boundary) => {
      if (isOpening(b)) return isWindow(b) ? !hasWindows : !hasDoors
      return !(scan!.walls.length && faceOf(b) === 'wall' && !b.auto_area)
    })
    settings.boundaries = [...keep, ...scan.walls, ...scan.openings]
    irregular = !scan.box
    scan = null
    form.changed()
  }
  // A room that isn't a box (slanted ceiling, L-shape): describe surfaces as a list.
  const IRREGULAR_KEY = 'hashheater.room.irregular'
  let irregular = $state(localStorage.getItem(IRREGULAR_KEY) === '1')
  $effect(() => localStorage.setItem(IRREGULAR_KEY, irregular ? '1' : '0'))
  const resolved = $derived(resolveAreas(settings.room, settings.boundaries))
  const share = $derived(describedShare(settings.room, settings.boundaries))
  const usesSurfaces = $derived(settings.boundaries.length > 0 && share >= MIN_DESCRIBED_SHARE)
  let presetPick = $state('')

  function addBoundary() {
    const p = PRESETS.find((x) => x.name === presetPick)
    if (!p) return
    const g = settings.room
    // Sensible first area guesses from the room size; edit them.
    // Walls get what's still missing of the walls, if anything.
    const left = missing.find((m) => m.face === p.face)?.missing ?? 0
    const area = p.group === 'Window' ? 2 : p.face !== 'wall' ? g.width_m * g.length_m : left > 0.5 ? left : g.width_m * g.height_m
    settings.boundaries = [...settings.boundaries, { name: p.name, kind: p.kind, face: p.face, area_m2: Math.round(area * 10) / 10, u_value: p.u, opening: p.opening || undefined }]
    presetPick = ''
    form.changed()
  }
  function removeBoundary(i: number) {
    settings.boundaries = settings.boundaries.filter((_: Boundary, j: number) => j !== i)
    form.changed()
  }
  const totalUA = $derived(settings.boundaries.reduce((s: number, b: Boundary, i: number) => s + resolved[i] * b.u_value, 0))

  const FACE_LABEL: Record<Face, string> = { wall: 'walls', floor: 'floor', ceiling: 'ceiling' }
  const tempOf = (k: BoundaryKind) =>
    k === 'outdoor' ? settings.surroundings.outdoor_c : k === 'unheated' ? settings.surroundings.unheated_c : settings.surroundings.heated_c
  const countOf = (k: BoundaryKind) => settings.boundaries.filter((b: Boundary) => b.kind === k).length
  /** The room's box vs what the surfaces describe. */
  const missing = $derived.by(() => {
    const g = settings.room
    const total: Record<Face, number> = { wall: 2 * (g.width_m + g.length_m) * g.height_m, floor: g.width_m * g.length_m, ceiling: g.width_m * g.length_m }
    return (['wall', 'floor', 'ceiling'] as Face[]).map((face) => {
      const described = settings.boundaries.reduce((s: number, b: Boundary, i: number) => (faceOf(b) === face ? s + resolved[i] : s), 0)
      return { face, total: total[face], described, missing: Math.max(0, total[face] - described), over: described - total[face] > 0.5 }
    })
  })
  const gaps = $derived(missing.filter((m) => m.missing > 0.5))
  function fillGap(face: Face, area: number) {
    const name = face === 'wall' ? 'Inner walls to other rooms' : face === 'floor' ? 'Rest of the floor' : 'Rest of the ceiling'
    settings.boundaries = [...settings.boundaries, { name, kind: 'heated', face, area_m2: Math.round(area * 10) / 10, u_value: 1.5 }]
    form.changed()
  }
</script>

<section class="card" id="set-walls">
  <h3>🧱 Walls, windows and surroundings</h3>
  <p class="muted small">Describe what's around the room: windows, outer walls, the floor over a cellar, a heated flat above… HashHeater then works out the heat loss and where the room settles without the PC, instead of the guesses above.</p>
  <div class="scan">
    <label class="filebtn">📐 Import a room scan…<input type="file" accept=".json,application/json" onchange={pickScan} /></label>
    <span class="muted small">RoomPlan JSON from an iPhone/iPad with LiDAR. Read on this device only.</span>
  </div>
  {#if scanError}<p class="warn small">{scanError}</p>{/if}
  {#if scan}
    <div class="scan-preview">
      <b>Scan: {scan.geometry.width_m.toFixed(2)} × {scan.geometry.length_m.toFixed(2)} × {scan.geometry.height_m.toFixed(2)} m</b>
      <span class="muted small">
        {scan.counts.walls} walls{scan.box ? ' (a simple box)' : ' (not a simple box: walls are listed one by one)'} · {scan.counts.windows} window{scan.counts.windows === 1 ? '' : 's'} · {scan.counts.doors} door{scan.counts.doors === 1 ? '' : 's'}{scan.counts.openings ? ` · ${scan.counts.openings} opening${scan.counts.openings === 1 ? '' : 's'}` : ''}
      </span>
      <span class="muted small">Using it sets the room size{scan.counts.windows ? ' and replaces the windows' : ''}{scan.counts.doors + scan.counts.openings ? `${scan.counts.windows ? ' and' : ' and replaces the'} doors` : ''}. Then check the height, add windows the scan missed and pick what's behind each wall.</span>
      <div><button onclick={useScan}>Use this scan</button> <button class="ghost" onclick={() => (scan = null)}>Cancel</button></div>
    </div>
  {/if}
  <label class="inline-check"><input type="checkbox" bind:checked={irregular} /> My room isn't a simple box (slanted ceiling, L-shape…) — describe the surfaces as a list</label>
  {#if settings.boundaries.length && !usesSurfaces}
    <p class="warn small">
      {Math.round(share * 100)} % of the room is described. Until it's at least half, HashHeater keeps using the simple insulation guess from the Room card,
      because "everything else passes no heat" would make the room look far better insulated than it is.
    </p>
  {/if}
  {#if !irregular}
    <RoomBox changed={form.changed} />
    {#if settings.boundaries.some((b: Boundary) => faceOf(b) === 'wall' && !b.side)}
      <p class="warn small">Some wall surfaces aren't placed on a wall yet, so the box can't show them. Pick their wall under "All surfaces" below.</p>
    {/if}
  {/if}
  <details class="all" open={irregular}>
    <summary>All surfaces ({settings.boundaries.length})</summary>
  {#if settings.boundaries.length}
    <table class="bounds">
      <thead><tr><th>Surface</th><th>Where</th><th>Behind it</th><th>Area m²</th><th>U W/m²K</th><th></th></tr></thead>
      <tbody>
        {#each settings.boundaries as b, i (i)}
          <tr>
            <td><input class="name" maxlength="60" bind:value={b.name} /></td>
            <td>
              <select
                value={faceOf(b) === 'wall' ? `wall:${b.side ?? ''}` : faceOf(b)}
                onchange={(e) => {
                  const [f, sd] = e.currentTarget.value.split(':')
                  b.face = f as Face
                  b.side = f === 'wall' && sd ? (sd as Side) : null
                  form.changed()
                }}
              >
                <option value="wall:">wall (not placed)</option>
                <option value="wall:front">front wall</option>
                <option value="wall:back">back wall</option>
                <option value="wall:left">left wall</option>
                <option value="wall:right">right wall</option>
                <option value="floor">floor</option>
                <option value="ceiling">ceiling</option>
              </select>
            </td>
            <td>
              <select bind:value={b.kind}>
                <option value="outdoor">outdoors · {tempOf('outdoor')} °C</option>
                <option value="unheated">unheated · {tempOf('unheated')} °C</option>
                <option value="heated">heated · {tempOf('heated')} °C</option>
              </select>
            </td>
            <td>
              {#if b.auto_area}
                <button class="linkish" title="Follows the room size; click to type it yourself" onclick={() => { b.area_m2 = Math.round(resolved[i] * 10) / 10; b.auto_area = false; form.changed() }}>{resolved[i].toFixed(1)} auto</button>
              {:else}
                <input type="number" min="0" max="500" step="0.1" bind:value={b.area_m2} />
              {/if}
            </td>
            <td><input type="number" min="0" max="10" step="0.1" bind:value={b.u_value} /></td>
            <td><button class="x" title="Remove" onclick={() => removeBoundary(i)}>✕</button></td>
          </tr>
        {/each}
      </tbody>
    </table>
    <p class="muted small">Heat flow through these surfaces: {totalUA.toFixed(0)} W/K, plus air exchange.</p>
  {/if}
  <ul class="envelope">
    {#each missing as m (m.face)}
      <li class={{ gap: m.missing > 0.5, over: m.over }}>
        <span>{FACE_LABEL[m.face]}</span>
        <span class="bar"><span style:width="{Math.min(100, (m.described / m.total) * 100)}%"></span></span>
        <b class="num">{m.described.toFixed(1)} / {m.total.toFixed(1)} m²</b>
      </li>
    {/each}
  </ul>
  {#each gaps as m (m.face)}
    <p class="warn small">
      {m.missing.toFixed(1)} m² of the {FACE_LABEL[m.face]} isn't described. HashHeater counts it as passing no heat at all — as if a
      room at exactly this room's temperature were behind it. If a warmer flat or room is there, heat comes in through it.
      <button class="linkish" onclick={() => fillGap(m.face, m.missing)}>Add it as {m.face === 'wall' ? 'inner walls' : `the rest of the ${FACE_LABEL[m.face]}`} to heated rooms</button>
    </p>
  {/each}
  {#each missing.filter((m) => m.over) as m (m.face)}
    <p class="warn small">The {FACE_LABEL[m.face]} add up to more than the room's size ({m.described.toFixed(1)} of {m.total.toFixed(1)} m²) — check the areas or the room size above.</p>
  {/each}
  <div class="row add">
    <select bind:value={presetPick}>
      <option value="">Add a surface…</option>
      {#each ['Window', 'Door', 'Outer wall', 'Floor/ceiling', 'Inner wall'] as g (g)}
        <optgroup label={g}>
          {#each PRESETS.filter((p) => p.group === g) as p (p.name)}
            <option value={p.name}>{p.name} (U {p.u}, {KIND_LABEL[p.kind]})</option>
          {/each}
        </optgroup>
      {/each}
    </select>
    <button onclick={addBoundary} disabled={!presetPick}>Add</button>
  </div>
  </details>
  <h4>Temperatures behind the surfaces</h4>
  <div class="row">
    <label>Outdoors <small class="muted">({countOf('outdoor')} surface{countOf('outdoor') === 1 ? '' : 's'}, + air exchange)</small><span><input type="number" min="-50" max="50" step="0.5" bind:value={settings.surroundings.outdoor_c} /> °C</span></label>
    <label>Unheated space <small class="muted">({countOf('unheated')} surface{countOf('unheated') === 1 ? '' : 's'})</small><span><input type="number" min="-50" max="50" step="0.5" bind:value={settings.surroundings.unheated_c} /> °C</span></label>
    <label>Heated rooms <small class="muted">({countOf('heated')} surface{countOf('heated') === 1 ? '' : 's'})</small><span><input type="number" min="-10" max="40" step="0.5" bind:value={settings.surroundings.heated_c} /> °C</span></label>
  </div>
  <div class="row">
    <label>Air changes with outdoors <span><input type="number" min="0" max="20" step="0.1" bind:value={settings.surroundings.air_changes_per_h} /> per h</span></label>
  </div>
  <div class="row">
    <label>Space heater power <span><input type="number" min="0" max="10000" step="50" bind:value={settings.space_heater_w} /> W</span></label>
  </div>
  <WeatherPlace {live} />
</section>

<style>
  .scan { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; margin: 10px 0; }
  label.filebtn { display: inline-block; min-width: 0; color: var(--text); padding: 6px 12px; border-radius: 8px; border: 1px solid var(--line); cursor: pointer; }
  .filebtn:hover { border-color: var(--ember); }
  .filebtn input { display: none; }
  .scan-preview { display: grid; gap: 6px; padding: 10px 12px; border: 1px solid var(--ember); border-radius: 10px; margin: 8px 0; }
  .all { overflow-x: auto; }
  .bounds { width: 100%; border-collapse: collapse; margin-top: 12px; font-size: 0.85rem; }
  .bounds th { text-align: left; color: var(--muted); font-weight: 500; padding: 0 6px 6px 0; }
  .bounds td { padding: 3px 6px 3px 0; }
  .bounds input, .bounds select { width: 90px; padding: 5px 8px; }
  .bounds input.name { width: 260px; }
  .bounds select { width: 150px; }
  .x { padding: 2px 8px; }
  .envelope { list-style: none; padding: 0; margin: 10px 0 6px; display: grid; gap: 4px; max-width: 520px; font-size: 0.85rem; }
  .envelope li { display: grid; grid-template-columns: 70px 1fr auto; gap: 10px; align-items: center; }
  .envelope .bar { height: 6px; background: var(--panel-2); border-radius: 3px; overflow: hidden; }
  .envelope .bar span { display: block; height: 100%; background: var(--ok); }
  .envelope li.gap .bar span { background: var(--warn, #ffcc4d); }
  .envelope li.over .bar span { background: var(--ember); }
  .add { margin: 12px 0; }
  .add select { width: 420px; }
</style>
