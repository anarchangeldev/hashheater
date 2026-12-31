// Mirrors the JSON produced by hashheater-core (serde). Keep in sync.

export type Quality = 'measured' | 'estimated'

export interface Reading {
  value: number
  quality: Quality
}

export type DeviceKind = 'cpu' | 'gpu' | 'board' | 'storage' | 'computer'

export interface SensorValue {
  id: string
  label: string
  kind: string
  value: number
  unit: string
}

export interface DeviceSample {
  id: string
  kind: DeviceKind
  name: string
  power_w: Reading | null
  temp_c: Reading | null
  load_pct: number | null
  fan_pct: number | null
  power_limit_w: number | null
  sensors?: SensorValue[]
}

export type Availability =
  | { state: 'available' }
  | { state: 'unavailable'; reason: string; hint: string | null }

export type ProviderAction =
  | { kind: 'start'; label: string; note: string | null }
  | { kind: 'install'; label: string; url: string }

export interface ProviderStatus {
  id: string
  label: string
  availability: Availability
  /** A fix the UI can offer while unavailable; missing from older cores. */
  action?: ProviderAction
}

export interface HeatSummary {
  components_w: Reading
  rest_w: Reading
  psu_loss_w: Reading
  heat_w: Reading
  exhaust_delta_k: number | null
  /** Missing from older cores. */
  airflow_cfm?: number
}

export interface RoomForecast {
  equilibrium_c: number
  time_constant_h: number
  time_to_target_s: number | null
}

export interface Room {
  /** The room's name; missing when it isn't named. */
  name?: string
  width_m: number
  length_m: number
  height_m: number
  current_c: number
  target_c: number
  /** Missing from older cores. */
  base_c?: number
  detailed?: boolean
  activity?: { airing: boolean; space_heater: boolean; people?: number; cat?: boolean }
  heat_sources?: { source: 'space_heater' | 'people' | 'cat' | 'fleet'; watts: number }[]
  /** This machine isn't in a heated room right now. */
  away?: boolean
  /** What 📍 corrections taught (this machine only). */
  learned?: { offset_c: number; weight: number; corrections: number }
  /** Hours HashHeater was off or asleep since the last correction. */
  uncertain_after_h?: number
  /** How far off current_c may be (nine times out of ten within it), K. */
  doubt_c?: number
  /** A 📍 correction now would teach the model something. */
  ask_correction?: boolean
  /** Outdoor temperature the model uses now and where it comes from. */
  outdoor_c?: number
  outdoor_source?: 'weather' | 'setting'
  /** Other machines of the fleet in the same room; their heat counts. */
  peers?: { name: string; heat_w: number }[]
  other_heat_w?: number
  sensor_estimate?: { sensor_id: string; label: string; sensor_c: number; room_c: number | null; calibrations: number }
}

export type WorkloadMode = 'off' | 'heat' | 'science' | 'mining'

export type GuardState =
  | { state: 'ok' }
  | { state: 'tripped'; device: string; name: string; temp_c: number; stop_c: number; rearm_c: number }
  | { state: 'stale'; age_s: number }
  | { state: 'missing_sensor'; what: string }

export interface GuardLimits {
  gpu_stop_c: number
  cpu_stop_c: number
  drive_stop_c: number
  rearm_drop_c: number
  stale_after_s: number
}

/** Mirrors crates/core/src/workload/mod.rs (WorkloadStatus). */
export interface WorkloadStatus {
  mode: WorkloadMode
  state: 'off' | 'running' | 'paused' | 'waiting' | 'failed'
  running: boolean
  intensity_pct: number
  effective_pct: number
  workload: string | null
  threads: number | null
  guard: GuardState
  limits: GuardLimits
  added_w: Reading | null
  /** Expected extra power at 100 %, W (scales linearly). */
  hint_max_w: number | null
  since: number | null
  stopped: { ts: number; reason: string } | null
  /** Why the heat load can't start here (e.g. code "no_cpu_temp"); missing from older cores. */
  blocked?: { code: string; message: string } | null
  modes: {
    mode: WorkloadMode
    availability: Availability
    /** The workload behind the mode, e.g. "Folding@home"; missing from older cores. */
    workload?: string | null
    /** A temperature this mode needs is missing; missing from older cores. */
    blocked?: { code: string; message: string } | null
    /** What this mode's workload reports, also while it is off; missing from older cores. */
    stats?: { id: string; label: string; value: number; unit: string }[]
    /** Start or install the client; missing from older cores. */
    action?: ProviderAction
    /** Who the client credits points to (this machine only). */
    client?: { user: string; team: number | null; passkey_set: boolean }
  }[]
  /** What the running workload achieves (hashrate, points…); missing from older cores. */
  stats?: { id: string; label: string; value: number; unit: string }[]
  /** Whether intensity does anything for this mode; missing from older cores. */
  adjustable?: boolean
}

/** One message from the core, sent every second. */
export interface Snapshot {
  ts: number
  demo: boolean
  /** e.g. "0.1.0 (d5fde46)"; missing from older cores. */
  version?: string
  devices: DeviceSample[]
  providers: ProviderStatus[]
  heat: HeatSummary
  room: Room
  forecast: RoomForecast
  /** Missing from older cores and in demo data. */
  workload?: WorkloadStatus
}
