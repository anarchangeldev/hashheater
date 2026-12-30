// User settings. Stored in the browser for now; will move to the core's
// config once the API exists (the core is the source of truth then).

export type Insulation = 'poor' | 'average' | 'good'
export type BoundaryKind = 'outdoor' | 'unheated' | 'heated'
export type Face = 'wall' | 'floor' | 'ceiling'
export type Side = 'front' | 'right' | 'back' | 'left'
export interface Boundary {
  name: string
  kind: BoundaryKind
  area_m2: number
  u_value: number
  /** Wall (windows and doors included), floor or ceiling; older configs leave it out. */
  face?: Face | null
  /** Which wall, for walls placed on the box. */
  side?: Side | null
  /** Area follows the room size: the whole side minus the other surfaces on it. */
  auto_area?: boolean
  /** Own temperature behind it, °C; null = the shared one for its kind. */
  behind_c?: number | null
  /** A window or door (drawn in its wall). */
  opening?: boolean
}
export interface Surroundings {
  outdoor_c: number
  unheated_c: number
  heated_c: number
  air_changes_per_h: number
}
export type Construction = 'light' | 'medium' | 'heavy'

export interface Settings {
  room: { width_m: number; length_m: number; height_m: number }
  /** What the room is called; the fleet groups machines by it. */
  room_name: string
  /** This machine isn't in a heated room right now (a laptop at work). */
  room_away: boolean
  insulation: Insulation
  construction: Construction
  /** Room temperature without the PC running. */
  base_c: number
  target_c: number
  /** Price per kWh in `currency`. */
  price_per_kwh: number
  currency: string
  boundaries: Boundary[]
  surroundings: Surroundings
  space_heater_w: number
  /** Built-in sensor used to estimate the room temperature (null = off). */
  room_sensor_id: string | null
  /** This PC's assumptions; `null` until loaded from the core (it knows the hardware). */
  pc: { psu_efficiency: number; rest_of_system_w: number; case_airflow_cfm: number } | null
}

export const DEFAULTS: Settings = {
  room: { width_m: 3.5, length_m: 5, height_m: 3 },
  room_name: '',
  room_away: false,
  insulation: 'average',
  construction: 'medium',
  base_c: 20,
  target_c: 23,
  price_per_kwh: 5.5,
  currency: 'CZK',
  boundaries: [],
  surroundings: { outdoor_c: 5, unheated_c: 10, heated_c: 20, air_changes_per_h: 0.5 },
  space_heater_w: 2000,
  room_sensor_id: null,
  pc: null,
}

const KEY = 'hashheater.settings.v1'

function load(): Settings {
  try {
    const raw = localStorage.getItem(KEY)
    if (raw) {
      const s = JSON.parse(raw)
      return { ...DEFAULTS, ...s, room: { ...DEFAULTS.room, ...s.room }, surroundings: { ...DEFAULTS.surroundings, ...s.surroundings }, boundaries: s.boundaries ?? [] }
    }
  } catch {
    // ignore corrupt or unavailable storage
  }
  return structuredClone(DEFAULTS)
}

export const settings = $state<Settings>(load())

export function saveSettings() {
  try {
    localStorage.setItem(KEY, JSON.stringify(settings))
  } catch {
    // storage unavailable (private mode) — settings live for this session only
  }
}

export function resetSettings() {
  Object.assign(settings, structuredClone(DEFAULTS))
  saveSettings()
}

// Model presets — must match crates/core/src/physics.rs.
export const LOSS_PER_M3: Record<Insulation, number> = { poor: 1.0, average: 0.6, good: 0.35 }
export const MASS_MULTIPLIER: Record<Construction, number> = { light: 10, medium: 20, heavy: 40 }
