// The room's box: which surface is on which side, and their real areas.
// Mirrors `physics::resolve_areas` in the core.

import type { Boundary, BoundaryKind, Face, Side } from './settings.svelte'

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

/** A window or door: the stored flag, or (older configs) its name. */
export const isOpening = (b: Boundary) => b.opening === true || /window|door|okno|dveř|dvere/i.test(b.name)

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

export const KIND_LABEL: Record<BoundaryKind, string> = { outdoor: 'outdoors', unheated: 'unheated space', heated: 'heated room' }
