<script lang="ts">
  import { onMount } from 'svelte'
  import { ApiError, fromCore, getConfig, getFleetMembers, getFleetRoom, getToken, patchConfig, setToken, toCore, tokenFromApp, getWeather, patchRoom, searchPlace, type CoreConfig, type RoomDescription, type WeatherConfig, type WeatherStatus } from './api'
  import { resetSettings, saveSettings, settings, DEFAULTS, type Boundary, type BoundaryKind, type Face, type Settings, type Side } from './settings.svelte'
  import { edits, refill, same } from './merge'

  import RoomBox from './RoomBox.svelte'
  import { KIND_LABEL, MIN_DESCRIBED_SHARE, PRESETS, SCAN_MAX_BYTES, describedShare, faceOf, isOpening, parseRoomPlan, resolveAreas, type ScanResult } from './room'

  // Rooms of the other fleet machines: see them, copy one to this machine.
  type FleetRoom = { machine: string; online: boolean; name: string; away: boolean; size: string; detailed: boolean }
  let fleetRooms = $state<FleetRoom[]>([])
  let copying = $state<{ machine: string; room: RoomDescription } | null>(null)
  let copyMsg = $state('')
  async function loadFleetRooms() {
    try {
      const ms = await getFleetMembers()
      fleetRooms = ms.slice(1).flatMap((m) => {
        const r = m.snapshot?.room
        if (!r) return []
        return [{ machine: m.name, online: m.online, name: r.name ?? '', away: r.away ?? false, size: `${r.width_m} × ${r.length_m} × ${r.height_m} m`, detailed: r.detailed ?? false }]
      })
    } catch {
      fleetRooms = []
    }
  }
  async function startCopy(machine: string) {
    copyMsg = ''
    try {
      copying = { machine, room: await getFleetRoom(machine) }
    } catch (e) {
      copyMsg = `Couldn't read ${machine}'s room: ${e instanceof Error ? e.message : e}`
    }
  }
  function useCopy() {
    if (!copying) return
    const r = copying.room
    settings.room_name = r.name
    settings.room = { ...r.geometry }
    settings.insulation = r.insulation
    settings.construction = r.construction
    settings.boundaries = r.boundaries.map((b) => ({ ...b }))
    settings.surroundings = { ...r.surroundings }
    if (r.base_c != null) settings.base_c = r.base_c
    copyMsg = `Copied the room from ${copying.machine}.`
    copying = null
    changed()
  }
  const sameRoom = (n: string) => n.trim() !== '' && n.trim().toLocaleLowerCase() === settings.room_name.trim().toLocaleLowerCase()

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
    changed()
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
    changed()
  }
  function removeBoundary(i: number) {
    settings.boundaries = settings.boundaries.filter((_: Boundary, j: number) => j !== i)
    changed()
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
    changed()
  }
  import StartWithComputer from './StartWithComputer.svelte'
  import { checkUpdate, installUpdate, isDesktop, openDataFolder, openInBrowser } from './desktop'

  // Developer mode: click the version 5 times.
  const DEV_KEY = 'hashheater.dev'
  let devMode = $state(localStorage.getItem(DEV_KEY) === '1')
  let clicks = 0
  let clickTimer: ReturnType<typeof setTimeout> | undefined
  function versionClick() {
    clicks += 1
    clearTimeout(clickTimer)
    clickTimer = setTimeout(() => (clicks = 0), 1500)
    if (clicks >= 5) {
      clicks = 0
      devMode = !devMode
      localStorage.setItem(DEV_KEY, devMode ? '1' : '0')
    }
  }
  function open(path: string) {
    if (isDesktop()) openInBrowser(path)
    else window.open(path, '_blank', 'noopener')
  }
  const DEV_LINKS = [
    { path: '/metrics', label: 'Prometheus metrics' },
    { path: '/api/snapshot', label: 'Snapshot (JSON)' },
    { path: '/api/fleet', label: 'Fleet (JSON)' },
    { path: '/api/config', label: 'Config (JSON)' },
    { path: '/api/events?limit=50', label: 'Event log (JSON)' },
    { path: '/api/history?series=heat_w', label: 'Heat history (JSON)' },
  ]

  let updateMsg = $state('')
  let updateVersion = $state<string | null>(null)
  let checking = $state(false)
  async function check() {
    checking = true
    updateMsg = ''
    try {
      const u = await checkUpdate()
      updateVersion = u.available ? u.version : null
      updateMsg = u.available ? `HashHeater ${u.version} is available.` : `You're up to date (${u.current}).`
    } catch (e) {
      updateMsg = `Couldn't check for updates: ${e}`
    } finally {
      checking = false
    }
  }
  async function install() {
    updateMsg = 'Downloading and verifying…'
    try {
      await installUpdate()
    } catch (e) {
      updateMsg = `Update failed: ${e}`
    }
  }

  import type { Snapshot } from './types'
  let { live, version, snap }: { live: boolean; version: string | null; snap: Snapshot | null } = $props()

  /** Temperature sensors that could stand in for the room (not CPU/GPU dies). */
  const sensorChoices = $derived(
    (snap?.devices ?? [])
      .filter((d) => d.kind === 'board' || d.kind === 'storage')
      .flatMap((d) =>
        (d.sensors ?? [])
          .filter((s) => s.kind === 'temperature')
          .map((s) => ({ id: s.id, label: `${s.label} · ${d.name}`, value: s.value })),
      )
      .sort((a, b) => a.value - b.value),
  )

  const volume = $derived(settings.room.width_m * settings.room.length_m * settings.room.height_m)
  type State = 'idle' | 'saving' | 'saved' | 'local' | 'needs-token' | 'error'
  let saveState = $state<State>('idle')
  let error = $state('')
  let tokenInput = $state('')
  let hasToken = $state(Boolean(getToken()))
  let core = $state<CoreConfig | null>(null)
  let timer: ReturnType<typeof setTimeout> | undefined
  let flash: ReturnType<typeof setTimeout> | undefined

  // What corrections taught the room (local only).
  const learned = $derived((core?.room as { learned?: { offset_c: number; corrections: number } } | undefined)?.learned ?? null)
  async function resetLearned() {
    try {
      await patchRoom({ learned: { offset_c: 0, weight: 0, corrections: 0 } })
      core = await getConfig()
    } catch (e) {
      copyMsg = e instanceof Error ? e.message : String(e)
    }
  }

  // Weather: a place picked by the user; off until then.
  const weatherCfg = $derived<WeatherConfig | null>(core ? (core.weather ?? { enabled: false, label: '', latitude: 0, longitude: 0 }) : null)
  // A place that came from another machine has no name here.
  const placeName = $derived(weatherCfg ? weatherCfg.label || (weatherCfg.latitude || weatherCfg.longitude ? "Your fleet's place" : '') : '')
  let weather = $state<WeatherStatus | null>(null)
  let placeQuery = $state('')
  let places = $state<{ name: string; country?: string; admin1?: string; latitude: number; longitude: number }[]>([])
  let placeMsg = $state('')
  const sentCoords = $derived(weather?.sent ? (weather.sent.split('?')[1] ?? '').split('&').slice(0, 2).join(', ') : '')
  async function loadWeather() {
    try {
      weather = await getWeather()
    } catch {
      weather = null
    }
  }
  async function findPlace() {
    placeMsg = ''
    try {
      places = await searchPlace(placeQuery.trim())
      if (!places.length) placeMsg = 'Nothing found; try the nearest bigger town.'
    } catch (e) {
      placeMsg = e instanceof Error ? e.message : String(e)
    }
  }
  function pickPlace(p: { name: string; latitude: number; longitude: number }) {
    places = []
    placeQuery = ''
    saveWeather({ enabled: true, label: p.name, latitude: Math.round(p.latitude * 10) / 10, longitude: Math.round(p.longitude * 10) / 10 })
  }
  async function saveWeather(w: WeatherConfig) {
    placeMsg = ''
    try {
      core = await patchConfig({ weather: w })
      setTimeout(loadWeather, 3000)
    } catch (e) {
      placeMsg = e instanceof Error ? e.message : String(e)
    }
  }

  // The settings this page started from; only what differs from them is saved.
  let loaded: Settings | null = null
  /** Show the core's settings. A field typed in since `sent` stays as typed. */
  function adopt(fresh: CoreConfig, sent?: Settings) {
    const asSaved = (s: Settings) => fromCore(toCore(s, fresh))
    const now = asSaved($state.snapshot(settings) as Settings)
    const was = sent && asSaved(sent)
    core = fresh
    loaded = fromCore(fresh)
    for (const k of Object.keys(loaded) as (keyof Settings)[]) {
      if (was && !same(now[k], was[k])) continue
      if (!same(now[k], loaded[k])) Object.assign(settings, { [k]: loaded[k] })
    }
    saveSettings()
  }

  async function loadFromCore() {
    try {
      adopt(await getConfig())
    } catch {
      core = null
    }
  }

  // Pick up changes made elsewhere (another window, the TUI, the API) while
  // this page is open, unless you are editing here right now.
  let lastEdit = 0
  async function refresh() {
    if (!live || !core || document.hidden || saveState === 'saving' || Date.now() - lastEdit < 15000) return
    const el = document.activeElement
    if (el instanceof HTMLInputElement || el instanceof HTMLSelectElement || el instanceof HTMLTextAreaElement) return
    try {
      const fresh = await getConfig()
      if (!same(fresh, core)) adopt(fresh)
    } catch {
      // offline for a moment: keep what's shown
    }
  }
  onMount(() => {
    const every = setInterval(refresh, 10000)
    window.addEventListener('focus', refresh)
    return () => {
      clearInterval(every)
      window.removeEventListener('focus', refresh)
    }
  })

  onMount(() => {
    if (live) loadFromCore()
    if (live) loadFleetRooms()
    if (live) loadWeather()
    // #settings/walls opens the page at that section.
    const sub = location.hash.split('/')[1]
    if (sub) setTimeout(() => jump(sub), 50)
  })
  $effect(() => {
    if (live && !core) loadFromCore()
  })

  async function push() {
    if (!live || !core || !loaded) {
      saveState = 'local'
      return
    }
    if (!getToken()) {
      saveState = 'needs-token'
      return
    }
    saveState = 'saving'
    try {
      // Only what was edited here: the core keeps the rest as it is now,
      // whatever another window or machine changed meanwhile.
      const sent = $state.snapshot(settings) as Settings
      const change = edits(toCore(loaded, core), toCore(sent, core))
      if (change === undefined) {
        saveState = 'idle'
        return
      }
      adopt(await patchConfig(change), sent)
      saveState = 'saved'
      clearTimeout(flash)
      flash = setTimeout(() => (saveState = 'idle'), 1500)
    } catch (e) {
      if (e instanceof ApiError && e.status === 401) {
        saveState = 'needs-token'
      } else {
        saveState = 'error'
        error = e instanceof Error ? e.message : String(e)
        // A refused value goes back to the saved one, so it can't hold up the next edit.
        if (e instanceof ApiError && e.status === 422) Object.assign(settings, structuredClone(loaded))
        saveSettings()
      }
    }
  }

  function changed(e?: Event) {
    lastEdit = Date.now()
    saveSettings()
    clearTimeout(timer)
    // A number is saved once it is typed whole (Enter, or leaving the
    // field): "3" on the way to "3.6" would be a different room, and what
    // the room learned would start over.
    const number = e?.target instanceof HTMLInputElement && e.target.type === 'number' ? e.target : null
    if (number && e?.type === 'input') return
    // An emptied number is not a change: the saved value comes back, and
    // the other fields are saved as usual.
    if (number && number.value.trim() === '') {
      Object.assign(settings, refill($state.snapshot(settings) as Settings, loaded ?? DEFAULTS))
      saveSettings()
    }
    timer = setTimeout(push, 400)
  }

  function saveToken() {
    setToken(tokenInput)
    hasToken = Boolean(getToken())
    tokenInput = ''
    push()
  }

  const jump = (id: string) => document.getElementById(`set-${id}`)?.scrollIntoView({ behavior: 'smooth', block: 'start' })
  function reset() {
    resetSettings()
    changed()
  }
</script>

<div class="settings" oninput={changed} onchange={changed}>
  <nav class="jump" aria-label="Settings sections">
    <button onclick={() => jump('room')}>Room</button>
    <button onclick={() => jump('temps')}>Temperatures</button>
    <button onclick={() => jump('walls')}>Walls</button>
    <button onclick={() => jump('sensor')}>Sensor</button>
    <button onclick={() => jump('power')}>Electricity</button>
    <button onclick={() => jump('pc')}>This PC</button>
    <button onclick={() => jump('token')}>Token</button>
    <button onclick={() => jump('fleet')}>Fleet</button>
    <button onclick={() => jump('about')}>About</button>
  </nav>
  <section class="card" id="set-room">
    <h3>🏠 Room</h3>
    <div class="row">
      <label>Name <span><input maxlength="40" placeholder="e.g. Office" bind:value={settings.room_name} /></span></label>
    </div>
    <p class="muted small">Other HashHeaters in your fleet see the name. Machines in the same room count each other's heat and share 📍 corrections. With a fleet password the room is one for all of them, people and the cat included (choose the room on the Fleet page). Without one, machines are grouped by this name, and people and the cat are set on each machine.</p>
    <label class="inline-check"><input type="checkbox" bind:checked={settings.room_away} /> This machine isn't in a heated room right now (e.g. a laptop at work)</label>
    {#if fleetRooms.length}
      <h4>Rooms in your fleet</h4>
      <ul class="fleet-rooms">
        {#each fleetRooms as r (r.machine)}
          <li>
            <span><b>{r.away ? '🧳 away' : r.name || 'no name'}</b> <span class="muted small">on {r.machine} · {r.size}{r.detailed ? ' · walls described' : ''}{r.online ? '' : ' · offline'}</span></span>
            {#if sameRoom(r.name)}<span class="badge">same room</span>{/if}
            {#if r.online && !r.away}<button class="ghost" onclick={() => startCopy(r.machine)}>Copy to this machine</button>{/if}
          </li>
        {/each}
      </ul>
      {#if copying}
        <div class="scan-preview">
          <b>{copying.machine}: {copying.room.name || 'no name'}, {copying.room.geometry.width_m} × {copying.room.geometry.length_m} × {copying.room.geometry.height_m} m, {copying.room.boundaries.length} surface{copying.room.boundaries.length === 1 ? '' : 's'}</b>
          <span class="muted small">Replaces this machine's room name, size, insulation, walls and surroundings with {copying.machine}'s. Who is in the room and the sensor calibration stay as they are here.</span>
          <div><button onclick={useCopy}>Copy it</button> <button class="ghost" onclick={() => (copying = null)}>Cancel</button></div>
        </div>
      {/if}
      {#if copyMsg}<p class="small muted">{copyMsg}</p>{/if}
    {/if}
    <div class="row">
      <label>Width <span><input type="number" min="0.5" max="50" step="0.1" bind:value={settings.room.width_m} /> m</span></label>
      <label>Length <span><input type="number" min="0.5" max="50" step="0.1" bind:value={settings.room.length_m} /> m</span></label>
      <label>Height <span><input type="number" min="1.5" max="10" step="0.1" bind:value={settings.room.height_m} /> m</span></label>
    </div>
    <p class="muted spaced">{volume.toFixed(1)} m³ of air · {(settings.room.width_m * settings.room.length_m).toFixed(1)} m² floor</p>

    <div class="row">
      <label>Insulation
        <select bind:value={settings.insulation}>
          <option value="poor">Poor — old windows, draughts</option>
          <option value="average">Average</option>
          <option value="good">Good — modern, well sealed</option>
        </select>
      </label>
      <label>Construction
        <select bind:value={settings.construction}>
          <option value="light">Light — drywall, little furniture</option>
          <option value="medium">Medium</option>
          <option value="heavy">Heavy — brick/concrete, lots of stuff</option>
        </select>
      </label>
    </div>
    <p class="muted small">Only a first guess. Every 📍 Correct teaches HashHeater how your room really behaves.</p>
    {#if learned?.corrections}
      <p class="small">
        Learned from {learned.corrections} correction{learned.corrections === 1 ? '' : 's'}: {learned.offset_c >= 0 ? '+' : ''}{learned.offset_c.toFixed(1)} °C on top of the description.
        <button class="linkish" onclick={resetLearned}>Forget it</button>
      </p>
    {/if}
  </section>

  <section class="card" id="set-temps">
    <h3>🌡️ Temperatures</h3>
    <div class="row">
      {#if usesSurfaces}
        <div class="field">Room without the PC <span class="computed">computed from the walls and surroundings below</span></div>
      {:else}
        <label>Room without the PC <span><input type="number" min="-20" max="35" step="0.5" bind:value={settings.base_c} /> °C</span></label>
      {/if}
      <label>Target <span><input type="number" min="5" max="35" step="0.5" bind:value={settings.target_c} /> °C</span></label>
    </div>
    <p class="muted small">"Without the PC" is a starting guess, not a fixed truth. Use <b>📍 Correct</b> on the Room card to tell HashHeater the real temperature right now.</p>
  </section>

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
      <RoomBox {changed} />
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
                    changed()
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
                  <button class="linkish" title="Follows the room size; click to type it yourself" onclick={() => { b.area_m2 = Math.round(resolved[i] * 10) / 10; b.auto_area = false; changed() }}>{resolved[i].toFixed(1)} auto</button>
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
    <h4>Outdoor temperature from the weather</h4>
    {#if weatherCfg}
      <label class="inline-check"><input type="checkbox" checked={weatherCfg.enabled} disabled={!placeName} onchange={(e) => saveWeather({ ...weatherCfg!, enabled: e.currentTarget.checked })} /> Use the weather for "outdoors" (hourly, from Open-Meteo)</label>
      <div class="row">
        <label>Place <span><input maxlength="80" placeholder="your city" bind:value={placeQuery} onkeydown={(e) => e.key === 'Enter' && findPlace()} /> <button class="ghost" onclick={findPlace} disabled={!placeQuery.trim()}>Find</button></span></label>
      </div>
      {#if places.length}
        <ul class="fleet-rooms">
          {#each places as p (`${p.latitude},${p.longitude}`)}
            <li><button class="linkish" onclick={() => pickPlace(p)}>{p.name}{p.admin1 ? `, ${p.admin1}` : ''}{p.country ? `, ${p.country}` : ''}</button></li>
          {/each}
        </ul>
      {/if}
      {#if placeName}
        <p class="small">
          {placeName}{#if weather?.outdoor_c != null}: <b>{weather.outdoor_c.toFixed(1)} °C</b> now{/if}{#if weather?.fetched_at} · updated {Math.round((Date.now() / 1000 - weather.fetched_at) / 60)} min ago{/if}{#if weather?.error} · <span class="warn">{weather.error}</span>{/if}
        </p>
      {/if}
      <p class="muted small">
        This machine asks once an hour, with the place rounded to about 10 km{#if sentCoords} ({sentCoords}){/if}. In a fleet all its machines use the same rounded place and each asks for itself; the place name stays here. Searching sends what you type to Open-Meteo's geocoding.
        Without internet the last reading counts for 48 hours, then the outdoor value above.
        <a href="https://open-meteo.com/" target="_blank" rel="noopener noreferrer">Weather data by Open-Meteo.com</a> · <a href="https://www.geonames.org/" target="_blank" rel="noopener noreferrer">Location data based on GeoNames</a>
      </p>
      {#if placeMsg}<p class="warn small">{placeMsg}</p>{/if}
    {/if}

  </section>

  <section class="card" id="set-sensor">
    <h3>🌡️ Room temperature from a sensor</h3>
    <p class="muted small">No thermometer? Pick a built-in sensor that follows the room (often the coolest board sensor, near the case intake). Every 📍 Correct teaches HashHeater how far it reads from the real room. Always shown as an estimate.</p>
    <div class="row">
      <label>Sensor
        <select class="wide" bind:value={settings.room_sensor_id}>
          <option value={null}>Off</option>
          {#each sensorChoices as c (c.id)}
            <option value={c.id}>{c.label} — {c.value.toFixed(1)} °C now</option>
          {/each}
        </select>
      </label>
    </div>
    {#if !sensorChoices.length}<p class="muted small">No board or drive sensors found. On Windows, run LibreHardwareMonitor with its web server on.</p>{/if}
    {#if snap?.room.sensor_estimate}
      <p class="muted small">{snap.room.sensor_estimate.calibrations ? `Calibrated ${snap.room.sensor_estimate.calibrations}× — reads ${(snap.room.sensor_estimate.sensor_c - (snap.room.sensor_estimate.room_c ?? 0)).toFixed(1)} °C above the room.` : 'Not calibrated yet — use 📍 Correct on the Room card once you know the real temperature.'}</p>
    {/if}
  </section>

  <section class="card" id="set-power">
    <h3>⚡ Electricity</h3>
    <div class="row">
      <label>Price per kWh <span><input type="number" min="0" step="0.01" bind:value={settings.price_per_kwh} /></span></label>
      <label>Currency <input class="short" maxlength="3" bind:value={settings.currency} /></label>
    </div>
    <p class="muted small">Spot prices (ENTSO-E, OTE, aWATTar, Nord Pool…) and time-of-use tariffs are coming.</p>
  </section>

  {#if settings.pc}
    <section class="card" id="set-pc">
      <h3>🖥️ This PC</h3>
      <div class="row">
        <label>PSU efficiency <span><input type="number" min="50" max="100" step="1" value={Math.round(settings.pc.psu_efficiency * 100)} oninput={(e) => settings.pc && e.currentTarget.value.trim() && (settings.pc.psu_efficiency = Number(e.currentTarget.value) / 100)} /> %</span></label>
        <label>Rest of system <span><input type="number" min="0" max="1000" step="5" bind:value={settings.pc.rest_of_system_w} /> W</span></label>
        <label>Case airflow <span><input type="number" min="1" max="2000" step="5" bind:value={settings.pc.case_airflow_cfm} /> CFM</span></label>
      </div>
      <p class="muted small">Detected for this machine. Power supply losses are heat too; "rest" is what no sensor measures (board, RAM, drives, fans). Airflow sets the exhaust air estimate.</p>
    </section>
  {/if}

  {#if live && !tokenFromApp()}
    <section class="card" id="set-token">
      <h3>🔑 API token</h3>
      <p class="muted small">Needed to save settings from a browser. Run <code>hashheater token</code> and paste it here. It stays in this browser only.</p>
      <div class="row">
        <input class="token" type="password" placeholder={hasToken ? 'saved — paste a new one to replace' : 'paste token'} bind:value={tokenInput} oninput={(e) => e.stopPropagation()} />
        <button onclick={saveToken} disabled={!tokenInput}>Save token</button>
      </div>
    </section>
  {/if}

  <section class="card" id="set-fleet">
    <h3>🌐 Fleet</h3>
    <p class="muted small">See all HashHeaters in your home together. Turn it on or off in the <a href="#fleet">Fleet</a> tab.</p>
  </section>

  <section class="card" id="set-about">
    <h3>ℹ️ About</h3>
    <p class="muted">HashHeater <button class="ver" title={devMode ? 'Developer mode is on' : ''} onclick={versionClick}>{version ?? 'demo'}</button>{#if devMode}<span class="devtag">dev</span>{/if}</p>
    <p class="muted small">Open source (MIT) · <a href="https://github.com/anarchangeldev/hashheater" target="_blank" rel="noreferrer">github.com/anarchangeldev/hashheater</a></p>
    {#if isDesktop()}
      <StartWithComputer />
      <div class="row upd">
        <button onclick={() => openInBrowser('/')}>Open in browser</button>
      </div>
      <div class="row upd">
        <button onclick={check} disabled={checking}>{checking ? 'Checking…' : 'Check for updates'}</button>
        {#if updateVersion}<button class="go" onclick={install}>Install {updateVersion} and restart</button>{/if}
      </div>
      {#if updateMsg}<p class="muted small">{updateMsg}</p>{/if}
      <p class="muted small">Updates are signed; the app only installs packages signed with the HashHeater key.</p>
    {/if}
  </section>

  {#if devMode}
    <section class="card" id="set-dev">
      <h3>🛠️ Developer</h3>
      <div class="row">
        {#each DEV_LINKS as l (l.path)}
          <button onclick={() => open(l.path)}>{l.label}</button>
        {/each}
        {#if isDesktop()}<button onclick={openDataFolder}>Open data folder</button>{/if}
      </div>
      <p class="muted small">Click the version 5 times to hide this again.</p>
    </section>
  {/if}

  <footer>
    <!-- Pinned to the window: the page is long, and a save that failed must be seen where the person is. -->
    <span class={['status', saveState]} role="status">
      {#if saveState === 'saving'}Saving…
      {:else if saveState === 'saved'}Saved ✓
      {:else if saveState === 'local'}Saved in this browser (no HashHeater core running)
      {:else if saveState === 'needs-token'}Not saved to HashHeater — add the API token below
      {:else if saveState === 'error'}Not saved: {error}
      {/if}
    </span>
    <button onclick={reset} disabled={JSON.stringify(settings) === JSON.stringify(DEFAULTS)}>Reset to defaults</button>
  </footer>
</div>

<style>
  .fleet-rooms { list-style: none; padding: 0; margin: 6px 0; display: grid; gap: 6px; }
  .fleet-rooms li { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
  .fleet-rooms .badge { font-size: 0.75rem; padding: 1px 8px; border-radius: 999px; border: 1px solid var(--ember); color: var(--ember); }
  .scan { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; margin: 10px 0; }
  label.filebtn { display: inline-block; min-width: 0; color: var(--text); padding: 6px 12px; border-radius: 8px; border: 1px solid var(--line); cursor: pointer; }
  .filebtn:hover { border-color: var(--ember); }
  .filebtn input { display: none; }
  .scan-preview { display: grid; gap: 6px; padding: 10px 12px; border: 1px solid var(--ember); border-radius: 10px; margin: 8px 0; }
  label.inline-check { flex-direction: row; gap: 8px; align-items: center; margin: 8px 0; color: var(--text); }
  label.inline-check input { width: auto; padding: 0; }
  .jump { position: sticky; top: 0; z-index: 2; display: flex; gap: 4px; flex-wrap: wrap; padding: 8px 0; background: var(--bg, #120c09); }
  .jump button { font: inherit; font-size: 0.8rem; background: none; border: 1px solid var(--line); color: var(--muted); border-radius: 999px; padding: 3px 11px; cursor: pointer; }
  .jump button:hover { color: var(--text); }
  section[id] { scroll-margin-top: 52px; }
  .settings { display: grid; gap: 16px; max-width: 760px; padding-top: 16px; }
  .row { display: flex; flex-wrap: wrap; gap: 16px; align-items: flex-end; }
  label { display: flex; flex-direction: column; gap: 6px; font-size: 0.85rem; color: var(--muted); min-width: 150px; }
  label span { display: flex; align-items: center; gap: 6px; color: var(--muted); }
  input, select {
    font: inherit;
    color: var(--text);
    background: var(--panel-2);
    border: 1px solid var(--line);
    border-radius: 10px;
    padding: 8px 10px;
    width: 120px;
  }
  select { width: 260px; }
  input.short { width: 80px; text-transform: uppercase; }
  input.token { width: 340px; }
  input:focus, select:focus { outline: 2px solid var(--ember); outline-offset: 1px; }
  p { margin: 10px 0 0; }
  p.spaced { margin: 10px 0 16px; }
  .small { font-size: 0.8rem; }
  a { color: var(--ember-2); }
  .upd { margin-top: 12px; }
  .bounds { width: 100%; border-collapse: collapse; margin-top: 12px; font-size: 0.85rem; }
  .envelope { list-style: none; padding: 0; margin: 10px 0 6px; display: grid; gap: 4px; max-width: 520px; font-size: 0.85rem; }
  .envelope li { display: grid; grid-template-columns: 70px 1fr auto; gap: 10px; align-items: center; }
  .envelope .bar { height: 6px; background: var(--panel-2); border-radius: 3px; overflow: hidden; }
  .envelope .bar span { display: block; height: 100%; background: var(--ok); }
  .envelope li.gap .bar span { background: var(--warn, #ffcc4d); }
  .envelope li.over .bar span { background: var(--ember); }
  h4 { margin: 16px 0 4px; font-size: 0.9rem; font-weight: 600; color: var(--muted); }
  button.linkish { font: inherit; background: none; border: none; padding: 0; color: var(--ember-2); text-decoration: underline; cursor: pointer; }
  .bounds th { text-align: left; color: var(--muted); font-weight: 500; padding: 0 6px 6px 0; }
  .bounds td { padding: 3px 6px 3px 0; }
  .bounds input, .bounds select { width: 90px; padding: 5px 8px; }
  .bounds input.name { width: 260px; }
  .bounds select { width: 150px; }
  .x { padding: 2px 8px; }
  .computed { color: var(--text); font-size: 0.85rem; padding: 8px 0; }
  .field { display: flex; flex-direction: column; gap: 6px; font-size: 0.85rem; color: var(--muted); }
  .add { margin: 12px 0; }
  .add select { width: 420px; }
  select.wide { width: 460px; }
  button.ver { all: unset; cursor: default; font-weight: 600; font-variant-numeric: tabular-nums; color: var(--text); }
  .devtag { margin-left: 8px; font-size: 0.7rem; color: var(--warn); border: 1px solid #5a4a1f; border-radius: 999px; padding: 1px 8px; }
  button.go { background: linear-gradient(180deg, var(--ember-2), var(--ember)); border: none; color: #1a0e08; font-weight: 600; }
  code { background: var(--panel-2); padding: 1px 6px; border-radius: 6px; }
  footer { display: flex; align-items: center; justify-content: flex-end; gap: 16px; min-height: 32px; }
  button { font: inherit; color: var(--muted); background: none; border: 1px solid var(--line); padding: 6px 14px; border-radius: 999px; cursor: pointer; }
  button:hover:not(:disabled) { color: var(--text); }
  button:disabled { opacity: 0.4; cursor: default; }
  .status { font-size: 0.9rem; }
  .status:not(.idle) { position: fixed; right: 20px; bottom: 20px; z-index: 10; padding: 8px 14px; border-radius: 10px; background: var(--panel-2); border: 1px solid var(--line); }
  .status.needs-token, .status.error { border-color: var(--warn); }
  .status.saved { color: var(--ok); }
  .status.saving, .status.local { color: var(--muted); }
  .status.needs-token, .status.error { color: var(--warn); }
</style>
