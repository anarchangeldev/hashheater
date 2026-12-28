// Mirrors the JSON produced by hashheater-core (serde). Keep in sync.

export type Quality = 'measured' | 'estimated'

export interface Reading {
  value: number
  quality: Quality
}

export type DeviceKind = 'cpu' | 'gpu' | 'board' | 'storage'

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

export interface ProviderStatus {
  id: string
  label: string
  availability: Availability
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
  width_m: number
  length_m: number
  height_m: number
  current_c: number
  target_c: number
  /** Missing from older cores. */
  base_c?: number
  detailed?: boolean
  activity?: { airing: boolean; space_heater: boolean; people?: number; cat?: boolean }
  heat_sources?: { source: 'space_heater' | 'people' | 'cat'; watts: number }[]
  other_heat_w?: number
  sensor_estimate?: { sensor_id: string; label: string; sensor_c: number; room_c: number | null; calibrations: number }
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
}
