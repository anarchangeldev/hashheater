// The room's box: which surface is on which side, and their real areas.
// Mirrors `physics::resolve_areas` in the core.

import type { Boundary, BoundaryKind, Face, Side, Surroundings } from './settings.svelte'

export interface Geometry {
  width_m: number
  length_m: number
  height_m: number
}

/** A place on the box: a wall (with its side), the floor or the ceiling. */
export interface Spot {
  face: Face
  side: Side | null
}

export const SPOTS: Spot[] = [
  { face: 'wall', side: 'back' },
  { face: 'wall', side: 'left' },
  { face: 'wall', side: 'right' },
  { face: 'wall', side: 'front' },
  { face: 'floor', side: null },
  { face: 'ceiling', side: null },
]

export const spotLabel = (s: Spot): string =>
  s.face === 'wall' ? (s.side ? `${s.side} wall` : 'walls (not placed)') : s.face

export const spotKey = (s: Spot) => `${s.face}:${s.side ?? ''}`

/** Which side of the box a surface is on (older configs don't say). */
export const faceOf = (b: Boundary): Face =>
  b.face ?? (/floor|podlah/i.test(b.name) ? 'floor' : /ceiling|strop|attic|roof/i.test(b.name) ? 'ceiling' : 'wall')

export const onSpot = (b: Boundary, s: Spot) => faceOf(b) === s.face && (s.face !== 'wall' || (b.side ?? null) === s.side)

export function spotArea(g: Geometry, s: Spot): number {
  if (s.face !== 'wall') return g.width_m * g.length_m
  if (s.side === 'front' || s.side === 'back') return g.width_m * g.height_m
  if (s.side === 'left' || s.side === 'right') return g.length_m * g.height_m
  return 2 * (g.width_m + g.length_m) * g.height_m
}

/**
 * Areas with `auto_area` filled in: the whole side minus the other surfaces
 * on it. Only the first automatic surface of a side gets the rest; an
 * unplaced automatic wall takes what's left of all four walls.
 * Mirrors `physics::resolve_areas`.
 */
export function resolveAreas(g: Geometry, bs: Boundary[]): number[] {
  const spot = (b: Boundary): Spot => {
    const face = faceOf(b)
    return { face, side: face === 'wall' ? (b.side ?? null) : null }
  }
  const out = bs.map((b) => b.area_m2)
  const taken = new Set<string>()
  for (const pass of [0, 1]) {
    bs.forEach((b, i) => {
      if (!b.auto_area) return
      const s = spot(b)
      const unplaced = s.face === 'wall' && s.side === null
      if (unplaced !== (pass === 1)) return
      if (taken.has(spotKey(s))) {
        out[i] = 0
        return
      }
      taken.add(spotKey(s))
      let others = 0
      bs.forEach((o, j) => {
        const os = spot(o)
        if (j === i || os.face !== s.face) return
        if (!unplaced && s.face === 'wall' && os.side !== s.side) return
        if (o.auto_area && !(unplaced && os.side !== null)) return
        others += Math.max(0, out[j])
      })
      out[i] = Math.max(0, spotArea(g, s) - others)
    })
  }
  return out
}

/** Share of the room's box the surfaces describe, 0–1 (mirrors `physics::described_share`). */
export function describedShare(g: Geometry, bs: Boundary[]): number {
  const r = resolveAreas(g, bs)
  let total = 0
  let described = 0
  for (const face of ['wall', 'floor', 'ceiling'] as Face[]) {
    const all = spotArea(g, { face, side: null })
    const here = bs.reduce((s, b, i) => (faceOf(b) === face ? s + Math.max(0, r[i]) : s), 0)
    total += all
    described += Math.min(here, all)
  }
  return total > 0 ? described / total : 0
}
/** The core uses the surfaces once they describe this much of the box. */
export const MIN_DESCRIBED_SHARE = 0.5
export const usesSurfaces = (g: Geometry, bs: Boundary[]) => describedShare(g, bs) >= MIN_DESCRIBED_SHARE

/** How warm it is behind surfaces of a kind. */
export const behind = (s: Surroundings, kind: BoundaryKind) => s[`${kind}_c`]

/** Something else is behind a surface now: a temperature typed for what was there before goes. */
export function setKind(b: Boundary, kind: BoundaryKind) {
  if (b.kind !== kind) b.behind_c = null
  b.kind = kind
}

/** A window or door: the stored flag, or (older configs) its name. */
export const isOpening = (b: Boundary) => b.opening === true || /window|door|okno|dveř|dvere/i.test(b.name)

/** Doors no door is as large as. The list of surfaces used to add them as large as the wall. */
export const hugeDoors = (bs: Boundary[]) => bs.filter((b) => b.opening && /door|dveř|dvere/i.test(b.name) && b.area_m2 > 4)

// Typical U-values, W/(m²·K). Rough guides; calibration refines the room later.
export interface Preset {
  group: string
  kind: BoundaryKind
  face: Face
  name: string
  u: number
  /** A window or door: a set size, sits in a wall. */
  opening?: boolean
}
export const PRESETS: Preset[] = [
  { group: 'Window', kind: 'outdoor', face: 'wall', name: 'Window — single glazing', u: 5.0, opening: true },
  { group: 'Window', kind: 'outdoor', face: 'wall', name: 'Window — old double glazing', u: 2.8, opening: true },
  { group: 'Window', kind: 'outdoor', face: 'wall', name: 'Window — modern double glazing', u: 1.3, opening: true },
  { group: 'Window', kind: 'outdoor', face: 'wall', name: 'Window — triple glazing', u: 0.8, opening: true },
  { group: 'Door', kind: 'heated', face: 'wall', name: 'Inner door', u: 2.0, opening: true },
  { group: 'Door', kind: 'outdoor', face: 'wall', name: 'Outer door / balcony door', u: 2.0, opening: true },
  { group: 'Outer wall', kind: 'outdoor', face: 'wall', name: 'Outer wall — stone/brick, uninsulated', u: 1.5 },
  { group: 'Outer wall', kind: 'outdoor', face: 'wall', name: 'Outer wall — older, some insulation', u: 0.8 },
  { group: 'Outer wall', kind: 'outdoor', face: 'wall', name: 'Outer wall — modern insulated', u: 0.3 },
  { group: 'Floor/ceiling', kind: 'unheated', face: 'floor', name: 'Floor over cellar — uninsulated', u: 1.2 },
  { group: 'Floor/ceiling', kind: 'unheated', face: 'floor', name: 'Floor over cellar — insulated', u: 0.4 },
  { group: 'Floor/ceiling', kind: 'outdoor', face: 'floor', name: 'Floor on the ground', u: 0.6 },
  { group: 'Floor/ceiling', kind: 'unheated', face: 'ceiling', name: 'Ceiling to cold attic', u: 0.8 },
  { group: 'Floor/ceiling', kind: 'outdoor', face: 'ceiling', name: 'Roof', u: 0.5 },
  { group: 'Floor/ceiling', kind: 'heated', face: 'ceiling', name: 'Ceiling to a heated flat', u: 1.5 },
  { group: 'Floor/ceiling', kind: 'heated', face: 'floor', name: 'Floor over a heated flat', u: 1.5 },
  { group: 'Inner wall', kind: 'heated', face: 'wall', name: 'Wall to a heated room', u: 1.5 },
  { group: 'Inner wall', kind: 'unheated', face: 'wall', name: 'Wall to an unheated stairwell', u: 1.2 },
]

/** A first guess at how big a picked surface is, m². A wall gets what the others leave of all four walls. */
export function firstArea(g: Geometry, bs: Boundary[], p: Preset): number {
  if (p.opening) return p.group === 'Door' ? 1.8 : 1.5
  if (p.face !== 'wall') return spotArea(g, { face: p.face, side: null })
  const r = resolveAreas(g, bs)
  const left = bs.reduce((s, b, i) => (faceOf(b) === 'wall' ? s - r[i] : s), spotArea(g, { face: 'wall', side: null }))
  return left > 0.5 ? left : g.width_m * g.height_m
}

export const KIND_LABEL: Record<BoundaryKind, string> = { outdoor: 'outdoors', unheated: 'unheated space', heated: 'heated room' }

/** Where each wall goes when you turn to your right by 90°: you now face the old right wall. */
const TURN_RIGHT: Record<Side, Side> = { right: 'back', back: 'left', left: 'front', front: 'right' }

/**
 * Turn the view of the room by 90° steps to the right (negative: left).
 * Walls move to their new sides; width and length swap on odd steps.
 */
export function turnRoom(g: Geometry, bs: Boundary[], steps: number): { geometry: Geometry; boundaries: Boundary[] } {
  const n = ((steps % 4) + 4) % 4
  const turn = (s: Side | null | undefined): Side | null | undefined => {
    if (!s) return s
    let out = s
    for (let i = 0; i < n; i++) out = TURN_RIGHT[out]
    return out
  }
  return {
    geometry: n % 2 ? { width_m: g.length_m, length_m: g.width_m, height_m: g.height_m } : { ...g },
    boundaries: bs.map((b) => (faceOf(b) === 'wall' && b.side ? { ...b, side: turn(b.side) } : { ...b })),
  }
}

/** Steps to the right that bring `side` to the front. */
export const stepsToFront = (side: Side): number => ({ front: 0, left: 1, back: 2, right: 3 })[side]

// ---- Room scan import: Apple RoomPlan's CapturedRoom JSON ----
// Files are untrusted: only numbers are read, and only from walls, doors,
// windows and openings. Names, ids, furniture and the 3D model are dropped.

export interface ScanResult {
  geometry: Geometry
  /** Windows, doors and openings, each on the wall it sits in. */
  openings: Boundary[]
  /** Wall surfaces, for a room that isn't a box (empty for a box). */
  walls: Boundary[]
  /** Four walls, one per side: the box describes the room. */
  box: boolean
  counts: { walls: number; doors: number; windows: number; openings: number }
}

const FROM_SCAN = '(from scan)'

/**
 * The surfaces after taking in a scan. Its windows replace the old windows
 * only if it found any (scans miss windows), likewise doors. A box keeps its
 * walls and what's behind them; otherwise the scan's walls replace them.
 */
export function withScan(scan: ScanResult, old: Boundary[]): Boundary[] {
  // A door says so in its name; any other opening counts as a window.
  const isWindow = (b: Boundary) => !/door|dveř|dvere|opening|průchod/i.test(b.name)
  const hasDoors = scan.counts.doors + scan.counts.openings > 0
  const keep = old.filter((b) => {
    if (isOpening(b)) return isWindow(b) ? scan.counts.windows === 0 : !hasDoors
    if (faceOf(b) !== 'wall') return true
    return scan.box && !b.name.endsWith(FROM_SCAN)
  })

  return [...keep, ...scan.walls, ...scan.openings]
}

export const SCAN_MAX_BYTES = 30 * 1024 * 1024

type V2 = [number, number]
const num = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null)

/** A column-major 4×4 transform as 16 numbers (flat or nested). */
function matrix(t: unknown): number[] | null {
  if (!Array.isArray(t)) return null
  const flat = t.length === 4 && t.every(Array.isArray) ? (t as unknown[][]).flat() : t
  if (flat.length !== 16) return null
  const m = flat.map(num)
  return m.every((x) => x !== null) ? (m as number[]) : null
}

interface Piece {
  w: number
  h: number
  /** Centre in the floor plan (x, z). */
  c: V2
  /** Direction along the surface in the plan, unit length. */
  d: V2
  id: string | null
  parent: string | null
}

function piece(e: unknown): Piece | null {
  if (!e || typeof e !== 'object') return null
  const o = e as Record<string, unknown>
  const dims = Array.isArray(o.dimensions) ? o.dimensions.map(num) : []
  const m = matrix(o.transform)
  const w = dims[0]
  const h = dims[1]
  if (!m || w == null || h == null || w <= 0 || h <= 0 || w > 100 || h > 30) return null
  const len = Math.hypot(m[0], m[2])
  if (len < 1e-6) return null
  return {
    w,
    h,
    c: [m[12], m[14]],
    d: [m[0] / len, m[2] / len],
    id: typeof o.identifier === 'string' ? o.identifier : null,
    parent: typeof o.parentIdentifier === 'string' ? o.parentIdentifier : null,
  }
}

const list = (o: Record<string, unknown>, k: string): Piece[] =>
  (Array.isArray(o[k]) ? (o[k] as unknown[]) : []).slice(0, 500).map(piece).filter((p): p is Piece => p !== null)

const round = (n: number, step = 0.05) => Number((Math.round(n / step) * step).toFixed(2))

export function parseRoomPlan(text: string): ScanResult {
  let data: unknown
  try {
    data = JSON.parse(text)
  } catch {
    throw new Error("This isn't a JSON file.")
  }
  if (!data || typeof data !== 'object' || !Array.isArray((data as Record<string, unknown>).walls)) {
    throw new Error("This doesn't look like a RoomPlan scan (no walls in it).")
  }
  const o = data as Record<string, unknown>
  const walls = list(o, 'walls')
  if (walls.length < 3) throw new Error(`The scan has ${walls.length} usable wall${walls.length === 1 ? '' : 's'}; it needs at least 3.`)
  const doors = list(o, 'doors')
  const windows = list(o, 'windows')
  const holes = list(o, 'openings')

  // Line the room up with its longest wall: u along it, v across (y is up).
  // Facing +v (from the front wall to the back), +u is on your right:
  // right = forward × up = (−v_z, v_x) in the (x, z) plan, which is U here.
  const longest = walls.reduce((a, b) => (b.w > a.w ? b : a))
  const U: V2 = longest.d
  const Vv: V2 = [U[1], -U[0]]
  const proj = (p: V2): V2 => [p[0] * U[0] + p[1] * U[1], p[0] * Vv[0] + p[1] * Vv[1]]
  const ends = walls.flatMap((w) => [
    proj([w.c[0] - (w.d[0] * w.w) / 2, w.c[1] - (w.d[1] * w.w) / 2]),
    proj([w.c[0] + (w.d[0] * w.w) / 2, w.c[1] + (w.d[1] * w.w) / 2]),
  ])
  const umin = Math.min(...ends.map((e) => e[0]))
  const umax = Math.max(...ends.map((e) => e[0]))
  const vmin = Math.min(...ends.map((e) => e[1]))
  const vmax = Math.max(...ends.map((e) => e[1]))
  const heights = walls.map((w) => w.h).sort((a, b) => a - b)
  const height = heights[Math.floor(heights.length / 2)]
  const geometry: Geometry = {
    width_m: Math.max(0.5, round(umax - umin)),
    length_m: Math.max(0.5, round(vmax - vmin)),
    height_m: Math.max(1.5, round(height)),
  }

  // Which side of the box each wall is on (null: not on the box's outline).
  const TOL = 0.35
  const sideOf = (w: Piece): Side | null => {
    const along = Math.abs(w.d[0] * U[0] + w.d[1] * U[1])
    const [cu, cv] = proj(w.c)
    if (along > 0.96) return Math.abs(cv - vmin) < TOL ? 'front' : Math.abs(cv - vmax) < TOL ? 'back' : null
    if (along < 0.26) return Math.abs(cu - umin) < TOL ? 'left' : Math.abs(cu - umax) < TOL ? 'right' : null
    return null
  }
  const sides = walls.map(sideOf)
  const box =
    walls.length === 4 &&
    new Set(sides.filter(Boolean)).size === 4 &&
    walls.every((w, i) => Math.abs(w.w - (sides[i] === 'front' || sides[i] === 'back' ? umax - umin : vmax - vmin)) < 2 * TOL)

  // An opening sits on its parent wall, else on the nearest one.
  const nearest = (p: Piece) =>
    walls.reduce((bi, w, i) => (Math.hypot(w.c[0] - p.c[0], w.c[1] - p.c[1]) < Math.hypot(walls[bi].c[0] - p.c[0], walls[bi].c[1] - p.c[1]) ? i : bi), 0)
  const wallOf = (p: Piece) => {
    const byParent = p.parent ? walls.findIndex((w) => w.id === p.parent) : -1
    return byParent >= 0 ? byParent : nearest(p)
  }
  const sideFor = (i: number): Side | null => sides[i] ?? null
  const opening = (p: Piece, name: string, kind: BoundaryKind, u: number): Boundary => ({
    name,
    kind,
    face: 'wall',
    side: sideFor(wallOf(p)),
    area_m2: round(p.w * p.h, 0.1),
    u_value: u,
    opening: true,
  })
  const openings = [
    ...windows.map((p) => opening(p, 'Window (from scan)', 'outdoor', 1.3)),
    ...doors.map((p) => opening(p, 'Door (from scan)', 'heated', 2.0)),
    ...holes.map((p) => opening(p, 'Opening without a door (from scan)', 'heated', 3.0)),
  ]
  /** What the windows and doors take of a wall. */
  const holesIn = (i: number) => [...windows, ...doors, ...holes].reduce((s, p) => (wallOf(p) === i ? s + p.w * p.h : s), 0)
  const wallSurfaces: Boundary[] = box
    ? []
    : walls.map((w, i) => ({
        name: `Wall ${i + 1} ${FROM_SCAN}`,
        kind: 'heated',
        face: 'wall',
        side: sides[i],
        area_m2: round(Math.max(0, w.w * w.h - holesIn(i)), 0.1),
        u_value: 1.5,
      }))
  // Look at the room from its door: the first door's wall becomes the front
  // (behind you), so the wall opposite the door is the back.
  const doorSide = box ? openings.find((o) => /door/i.test(o.name))?.side : null
  if (doorSide) {
    const t = turnRoom(geometry, [...wallSurfaces, ...openings], stepsToFront(doorSide))
    return {
      geometry: t.geometry,
      openings: t.boundaries.slice(wallSurfaces.length),
      walls: t.boundaries.slice(0, wallSurfaces.length),
      box,
      counts: { walls: walls.length, doors: doors.length, windows: windows.length, openings: holes.length },
    }
  }
  return {
    geometry,
    openings,
    walls: wallSurfaces,
    box,
    counts: { walls: walls.length, doors: doors.length, windows: windows.length, openings: holes.length },
  }
}
