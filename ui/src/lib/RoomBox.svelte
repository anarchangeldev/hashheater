<script lang="ts">
  // The room as a box you can click: each wall, the floor and the ceiling
  // show what's behind them; windows and doors sit on their wall.
  import { settings, type Boundary, type BoundaryKind } from './settings.svelte'
  import { KIND_LABEL, PRESETS, SPOTS, isOpening, onSpot, resolveAreas, setKind, spotArea, spotKey, spotLabel, turnRoom, type Spot } from './room'

  let { changed }: { changed: () => void } = $props()

  const g = $derived(settings.room)
  const areas = $derived(resolveAreas(g, settings.boundaries))
  let picked = $state<Spot>(SPOTS[0])

  // Looking into the room through its front wall: the back wall in the
  // middle, the side walls, floor and ceiling around it.
  type Pt = [number, number]
  const VW = 420
  const VH = 280
  const PAD = 10
  const frame = $derived.by(() => {
    const sc = Math.min((VW - 2 * PAD) / g.width_m, (VH - 2 * PAD) / g.height_m)
    const w = g.width_m * sc
    const h = g.height_m * sc
    const x0 = (VW - w) / 2
    const y0 = (VH - h) / 2
    // Deeper rooms show a smaller back wall.
    const f = Math.max(0.28, Math.min(0.72, 1 / (1 + (g.length_m / Math.max(g.width_m, g.height_m)) * 0.9)))
    const iw = w * f
    const ih = h * f
    const ix = x0 + (w - iw) / 2
    const iy = y0 + (h - ih) / 2
    return {
      oTL: [x0, y0] as Pt, oTR: [x0 + w, y0] as Pt, oBR: [x0 + w, y0 + h] as Pt, oBL: [x0, y0 + h] as Pt,
      iTL: [ix, iy] as Pt, iTR: [ix + iw, iy] as Pt, iBR: [ix + iw, iy + ih] as Pt, iBL: [ix, iy + ih] as Pt,
    }
  })
  /** Corners of a side on screen: bottom-start, bottom-end, top-end, top-start. */
  function corners(s: Spot): Pt[] {
    const F = frame
    if (s.face === 'floor') return [F.oBL, F.oBR, F.iBR, F.iBL]
    if (s.face === 'ceiling') return [F.iTL, F.iTR, F.oTR, F.oTL]
    if (s.side === 'back') return [F.iBL, F.iBR, F.iTR, F.iTL]
    if (s.side === 'left') return [F.oBL, F.iBL, F.iTL, F.oTL]
    if (s.side === 'right') return [F.iBR, F.oBR, F.oTR, F.iTR]
    return [F.oBL, F.oBR, F.oTR, F.oTL]
  }
  const lerp = (a: Pt, b: Pt, t: number): Pt => [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
  /** A point on a side by fractions along (u) and up (v). */
  function at(s: Spot, u: number, v: number): Pt {
    const c = corners(s)
    return lerp(lerp(c[0], c[1], u), lerp(c[3], c[2], u), v)
  }
  const poly = (pts: Pt[]) => pts.map((p) => p.map((n) => n.toFixed(1)).join(',')).join(' ')
  /** Drawn at a slant: only a short name fits. */
  const isSide = (s: Spot) => s.side === 'left' || s.side === 'right'
  function labelAt(s: Spot): Pt {
    // Walls: above the doors and windows.
    return at(s, 0.5, s.face === 'wall' ? 0.9 : 0.5)
  }
  const here = (s: Spot) => settings.boundaries.map((b, i) => ({ b, i })).filter(({ b }) => onSpot(b, s))
  const mainOf = (s: Spot) => here(s).find(({ b }) => b.auto_area)
  /** What colours a side: its main surface, else its biggest one. */
  function kindOf(s: Spot): BoundaryKind | null {
    const all = here(s)
    if (!all.length) return null
    const main = all.find(({ b }) => b.auto_area) ?? all.reduce((a, c) => (areas[c.i] > areas[a.i] ? c : a))
    return main.b.kind
  }
  function described(s: Spot) {
    return here(s).reduce((sum, { i }) => sum + areas[i], 0)
  }

  const openingCount = (s: Spot) => here(s).filter(({ b }) => !b.auto_area && isOpening(b)).length
  /** Windows and doors drawn on their wall, spread evenly. */
  function openings(s: Spot) {
    if (s.face !== 'wall' || !s.side || s.side === 'front') return []
    const list = here(s).filter(({ b }) => !b.auto_area && isOpening(b))
    const along = s.side === 'back' ? g.width_m : g.length_m
    return list.map(({ b, i }, k) => {
      const door = /door|dveř|dvere/i.test(b.name)
      const slot = along / list.length
      const h = Math.min(g.height_m * 0.85, door ? 2.0 : Math.sqrt(Math.max(0.1, areas[i])) * 0.95)
      const w = Math.min(slot * 0.85, Math.max(0.2, areas[i]) / h)
      const cu = (k + 0.5) / list.length
      const du = w / along / 2
      const v0 = door ? 0 : Math.max(0, (g.height_m - h) / 2 / g.height_m)
      const v1 = Math.min(1, v0 + h / g.height_m)
      return { i, kind: b.kind, pts: [at(s, cu - du, v0), at(s, cu + du, v0), at(s, cu + du, v1), at(s, cu - du, v1)] }
    })
  }

  // Drawing order: far and solid first; front and ceiling last as outlines.
  const SOLID = [SPOTS[0], SPOTS[1], SPOTS[2], SPOTS[4], SPOTS[5]]
  const FRONT = SPOTS[3]

  /** Enter or space, as on a button: space must not scroll the page too. */
  function pickByKey(e: KeyboardEvent, s: Spot) {
    if (e.key !== 'Enter' && e.key !== ' ') return
    e.preventDefault()
    picked = s
  }

  // ---- editing the picked side ----
  const pickedHere = $derived(here(picked))
  const pickedMain = $derived(pickedHere.find(({ b }) => b.auto_area))
  const pickedOthers = $derived(pickedHere.filter(({ b }) => !b.auto_area))
  const bodyPresets = $derived(PRESETS.filter((p) => !p.opening && p.face === picked.face))
  const openingPresets = PRESETS.filter((p) => p.opening)
  /** Wall surfaces from before walls had sides: offer to move them here. */
  const unplaced = $derived(here({ face: 'wall', side: null }))
  function placeHere(b: Boundary) {
    b.face = 'wall'
    b.side = picked.side
    changed()
  }
  function coverRest(b: Boundary) {
    // Write down where it is, so the core and this page agree.
    b.face = picked.face
    b.side = picked.face === 'wall' ? picked.side : null
    b.auto_area = true
    changed()
  }

  function setBehind(kind: BoundaryKind | '') {
    if (kind === '') {
      if (pickedMain) settings.boundaries = settings.boundaries.filter((_, j) => j !== pickedMain.i)
    } else if (pickedMain) {
      setKind(pickedMain.b, kind)
      const p = bodyPresets.find((x) => x.kind === kind)
      if (p) {
        pickedMain.b.u_value = p.u
        pickedMain.b.name = p.name
      }
    } else {
      const p = bodyPresets.find((x) => x.kind === kind)
      settings.boundaries = [
        ...settings.boundaries,
        {
          name: p?.name ?? `${spotLabel(picked)} to ${KIND_LABEL[kind]}`,
          kind,
          face: picked.face,
          side: picked.face === 'wall' ? picked.side : null,
          auto_area: true,
          area_m2: 0,
          u_value: p?.u ?? 1.5,
        },
      ]
    }
    changed()
  }
  function setConstruction(name: string) {
    const p = PRESETS.find((x) => x.name === name)
    if (!p || !pickedMain) return
    pickedMain.b.name = p.name
    pickedMain.b.u_value = p.u
    changed()
  }
  function addOpening(name: string) {
    const p = PRESETS.find((x) => x.name === name)
    if (!p) return
    const door = p.group === 'Door'
    settings.boundaries = [
      ...settings.boundaries,
      { name: p.name, kind: p.kind, face: 'wall', side: picked.side, area_m2: door ? 1.8 : 1.5, u_value: p.u, opening: true },
    ]
    changed()
  }
  /** Turn your view of the room; the walls keep what's behind them. */
  function turn(steps: number) {
    const t = turnRoom(settings.room, settings.boundaries, steps)
    settings.room = t.geometry
    settings.boundaries = t.boundaries
    changed()
  }
  function remove(i: number) {
    settings.boundaries = settings.boundaries.filter((_, j) => j !== i)
    changed()
  }
  function ownTemp(b: Boundary, on: boolean) {
    b.behind_c = on ? (b.kind === 'outdoor' ? settings.surroundings.outdoor_c : b.kind === 'unheated' ? settings.surroundings.unheated_c : settings.surroundings.heated_c) : null
    changed()
  }
  const sharedTemp = (k: BoundaryKind) =>
    k === 'outdoor' ? settings.surroundings.outdoor_c : k === 'unheated' ? settings.surroundings.unheated_c : settings.surroundings.heated_c
  const tempLabel = (b: Boundary) => `${b.behind_c ?? sharedTemp(b.kind)} °C`
</script>

<div class="roombox">
  <svg viewBox="0 0 {VW} {VH}" role="group" aria-label="The room's box: pick a wall, the floor or the ceiling">
    {#each SOLID as s (spotKey(s))}
      <polygon
        role="button"
        tabindex="0"
        aria-label={spotLabel(s)}
        class={['side', kindOf(s) ?? 'none', { on: spotKey(s) === spotKey(picked) }]}
        points={poly(corners(s))}
        onclick={() => (picked = s)}
        onkeydown={(e) => pickByKey(e, s)}
      />
      {#each openings(s) as o (o.i)}
        <polygon class="opening {o.kind}" points={poly(o.pts)} pointer-events="none" />
      {/each}
    {/each}
    {#if picked.side !== 'front'}
      <polygon class="hl" points={poly(corners(picked))} pointer-events="none" />
    {/if}
    {#each SOLID as s (spotKey(s))}
      <text x={labelAt(s)[0]} y={labelAt(s)[1]} class={['lbl', { on: spotKey(s) === spotKey(picked) }]} text-anchor="middle" dominant-baseline="central">{isSide(s) ? s.side : spotLabel(s)}</text>
    {/each}
  </svg>
  <button class={['front', kindOf(FRONT) ?? 'none', { on: spotKey(FRONT) === spotKey(picked) }]} onclick={() => (picked = FRONT)}>
    Front wall — behind you as you look in{openingCount(FRONT) ? ` · ${openingCount(FRONT)} window${openingCount(FRONT) === 1 ? '' : 's'}/door${openingCount(FRONT) === 1 ? '' : 's'}` : ''}
  </button>

  <div class="turn">
    <button class="ghost" title="Look at the wall that's now on your left" onclick={() => turn(-1)}>↺ Turn left</button>
    <span class="muted small">Turn until you see the room the way you picture it</span>
    <button class="ghost" title="Look at the wall that's now on your right" onclick={() => turn(1)}>Turn right ↻</button>
  </div>
  <div class="chips" role="tablist" aria-label="Sides of the room">
    {#each SPOTS as s (spotKey(s))}
      <button role="tab" aria-selected={spotKey(s) === spotKey(picked)} class={['chip', kindOf(s) ?? 'none', { on: spotKey(s) === spotKey(picked) }]} onclick={() => (picked = s)}>
        <span class="dot"></span>{spotLabel(s)}
      </button>
    {/each}
  </div>

  <div class="panel">
    <h4>
      {spotLabel(picked)[0].toUpperCase() + spotLabel(picked).slice(1)}
      <small class="muted">{spotArea(g, picked).toFixed(1)} m² · described {described(picked).toFixed(1)} m²</small>
    </h4>
    <div class="row">
      <label>What's behind it
        <select value={pickedMain?.b.kind ?? ''} onchange={(e) => setBehind(e.currentTarget.value as BoundaryKind | '')}>
          <option value="">Nothing described (no heat passes)</option>
          <option value="outdoor">Outdoors · {settings.surroundings.outdoor_c} °C</option>
          <option value="unheated">Unheated space · {settings.surroundings.unheated_c} °C</option>
          <option value="heated">Heated room · {settings.surroundings.heated_c} °C</option>
        </select>
      </label>
      {#if pickedMain}
        <label>Made of
          <select value={bodyPresets.some((p) => p.name === pickedMain.b.name) ? pickedMain.b.name : ''} onchange={(e) => setConstruction(e.currentTarget.value)}>
            <option value="" disabled>Custom</option>
            {#each bodyPresets as p (p.name)}
              <option value={p.name}>{p.name} (U {p.u})</option>
            {/each}
          </select>
        </label>
        <label>U <span><input type="number" min="0" max="10" step="0.1" bind:value={pickedMain.b.u_value} /> W/m²K</span></label>
      {/if}
    </div>
    {#if pickedMain}
      <p class="muted small">
        {areas[pickedMain.i].toFixed(1)} m² — the whole {spotLabel(picked)} minus the windows and doors on it. Behind it:
        <label class="inline"><input type="checkbox" checked={pickedMain.b.behind_c != null} onchange={(e) => ownTemp(pickedMain.b, e.currentTarget.checked)} /> own temperature</label>
        {#if pickedMain.b.behind_c != null}
          <input class="t" type="number" min="-50" max="60" step="0.5" bind:value={pickedMain.b.behind_c} /> °C
        {:else}
          {tempLabel(pickedMain.b)} (shared for {KIND_LABEL[pickedMain.b.kind]})
        {/if}
      </p>
    {/if}

    {#if pickedOthers.length}
      <table class="bounds">
        <thead><tr><th>{picked.face === 'wall' ? 'Windows, doors, parts' : 'Parts'}</th><th>Behind it</th><th>m²</th><th>U</th><th>°C behind</th><th></th></tr></thead>
        <tbody>
          {#each pickedOthers as { b, i } (i)}
            <tr>
              <td><input class="name" maxlength="60" bind:value={b.name} /></td>
              <td>
                <select bind:value={() => b.kind, (k) => setKind(b, k)}>
                  <option value="outdoor">outdoors</option>
                  <option value="unheated">unheated</option>
                  <option value="heated">heated</option>
                </select>
              </td>
              <td><input type="number" min="0" max="500" step="0.1" bind:value={b.area_m2} /></td>
              <td><input type="number" min="0" max="10" step="0.1" bind:value={b.u_value} /></td>
              <td>
                {#if b.behind_c != null}
                  <input class="t" type="number" min="-50" max="60" step="0.5" bind:value={b.behind_c} />
                  <button class="x" title="Use the shared temperature" onclick={() => ownTemp(b, false)}>↺</button>
                {:else}
                  <button class="linkish" title="Set its own temperature" onclick={() => ownTemp(b, true)}>{tempLabel(b)}</button>
                {/if}
              </td>
              <td>
                {#if !pickedMain && !isOpening(b)}
                  <button class="x" title="Cover the rest of this {spotLabel(picked)} (area follows the room size)" onclick={() => coverRest(b)}>⤢</button>
                {/if}
                <button class="x" title="Remove" onclick={() => remove(i)}>✕</button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
    {#if picked.face === 'wall' && picked.side && unplaced.length}
      <p class="muted small">Not on a wall yet:
        {#each unplaced as { b, i } (i)}
          <button class="linkish" onclick={() => placeHere(b)}>move "{b.name}" here</button>{' '}
        {/each}
      </p>
    {/if}
    {#if picked.face === 'wall' && picked.side}
      <div class="row add">
        <select value="" onchange={(e) => { addOpening(e.currentTarget.value); e.currentTarget.value = '' }}>
          <option value="">+ Add a window or door to this wall…</option>
          {#each openingPresets as p (p.name)}
            <option value={p.name}>{p.name} (U {p.u})</option>
          {/each}
        </select>
      </div>
    {/if}
  </div>
  <p class="legend small">
    <span class="sw outdoor"></span>outdoors <span class="sw unheated"></span>unheated <span class="sw heated"></span>heated room <span class="sw none"></span>not described
  </p>
</div>

<style>
  .roombox { display: grid; grid-template-columns: minmax(0, 1fr); gap: 0.6rem; }
  svg { width: 100%; max-width: 520px; height: auto; justify-self: center; }
  .side { stroke: var(--bg, #1a1412); stroke-width: 2; stroke-linejoin: round; cursor: pointer; fill-opacity: 0.4; transition: fill-opacity 0.15s; }
  .side:hover { fill-opacity: 0.6; }
  .side.on { stroke: var(--accent, #ff8a3d); stroke-width: 2.5; fill-opacity: 0.75; }
  .side:focus-visible { outline: none; stroke: var(--accent, #ff8a3d); stroke-width: 2.5; }
  .front { justify-self: center; width: min(100%, 520px); padding: 0.35rem; border-radius: 6px; font-size: 0.85rem; border: 2px dashed var(--line); background: transparent; color: var(--muted, #aaa); cursor: pointer; }
  .front.on { border-style: solid; border-color: var(--accent, #ff8a3d); color: var(--text, #eee); }
  .front.outdoor { background: #3b8bd433; }
  .front.unheated { background: #1d9e7533; }
  .front.heated { background: #e8793c33; }
  .outdoor { fill: #3b8bd4; }
  .unheated { fill: #1d9e75; }
  .heated { fill: #e8793c; }
  .none { fill: #888; }
  .hl { fill: none; stroke: var(--ember, #ff8a3d); stroke-width: 2.5; stroke-linejoin: round; }
  .panel select, .panel input { font: inherit; font-size: 0.9rem; color: var(--text); background: var(--panel-2); border: 1px solid var(--line); border-radius: 8px; padding: 5px 8px; }
  .panel .bounds { font-size: 0.85rem; }
  .panel .bounds th { text-align: left; color: var(--muted); font-weight: 500; }
  .panel .bounds select { width: auto; }
  .panel input[type='number'] { width: 5rem; }
  .panel input.name { width: 12rem; }
  .panel .x { padding: 2px 8px; }
  .panel input[type='checkbox'] { width: auto; padding: 0; }
  .opening { fill-opacity: 0.9; stroke: #fff; stroke-width: 1; }
  .lbl { font-size: 11px; fill: var(--muted, #999); pointer-events: none; }
  .lbl.on { fill: var(--text, #eee); font-weight: 600; }
  .turn { display: flex; gap: 0.6rem; align-items: center; justify-content: center; flex-wrap: wrap; }
  .turn button { font: inherit; font-size: 0.85rem; background: none; border: 1px solid var(--line); color: var(--text); border-radius: 999px; padding: 0.2rem 0.7rem; cursor: pointer; }
  .chips { display: flex; flex-wrap: wrap; gap: 0.35rem; justify-content: center; }
  .chip { display: inline-flex; align-items: center; gap: 0.35rem; padding: 0.2rem 0.6rem; border-radius: 999px; font-size: 0.85rem; background: transparent; border: 1px solid var(--line); fill: none; }
  .chip.on { border-color: var(--accent, #ff8a3d); }
  .chip .dot { width: 0.6rem; height: 0.6rem; border-radius: 50%; background: #888; }
  .chip.outdoor .dot { background: #3b8bd4; }
  .chip.unheated .dot { background: #1d9e75; }
  .chip.heated .dot { background: #e8793c; }
  .panel { overflow-x: auto; border: 1px solid var(--line); border-radius: 10px; padding: 0.7rem 0.9rem; }
  .panel h4 { margin: 0 0 0.5rem; display: flex; gap: 0.6rem; align-items: baseline; flex-wrap: wrap; }
  .inline { display: inline-flex; flex-direction: row; min-width: 0; align-items: center; gap: 0.25rem; }
  input.t { width: 4.5rem; }
  .legend { display: flex; gap: 0.4rem; align-items: center; justify-content: center; flex-wrap: wrap; color: var(--muted, #999); margin: 0 0 0.6rem; }
  .sw { display: inline-block; width: 0.8rem; height: 0.8rem; border-radius: 3px; opacity: 0.7; margin-left: 0.5rem; }
  .sw.outdoor { background: #3b8bd4; }
  .sw.unheated { background: #1d9e75; }
  .sw.heated { background: #e8793c; }
  .sw.none { background: #888; }
</style>
