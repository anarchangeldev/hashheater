// Calls to the HashHeater core. State-changing calls need the API token:
// the desktop app injects it; in a browser, paste it once in Settings
// (`hashheater token` prints it).

import type { CurrencyTotals, Session } from './history'
import type { Boundary, Construction, Insulation, Settings, Surroundings } from './settings.svelte'
import { read, write } from './stored'
import type { GuardLimits, Snapshot, WorkloadMode, WorkloadStatus } from './types'

declare global {
  interface Window {
    __HASHHEATER_TOKEN__?: string
  }
}

const TOKEN_KEY = 'hashheater.token'

export function getToken(): string | null {
  if (window.__HASHHEATER_TOKEN__) return window.__HASHHEATER_TOKEN__
  return read(TOKEN_KEY)
}

/** True when the token came from the desktop app (nothing to paste). */
export const tokenFromApp = () => Boolean(window.__HASHHEATER_TOKEN__)

export function setToken(token: string) {
  write(TOKEN_KEY, token.trim() || null)
}

export class ApiError extends Error {
  constructor(public status: number, message: string) {
    super(message)
  }
}

/** What went wrong, in words. */
export const why = (e: unknown) => (e instanceof Error ? e.message : String(e))

/** Saves wait for each other, so one without an answer must not hold up the rest. */
const TIME_LIMIT_MS = 20_000

async function call(method: string, path: string, body?: unknown, needsToken = method !== 'GET'): Promise<Response> {
  const headers: Record<string, string> = {}
  if (body !== undefined) headers['content-type'] = 'application/json'
  if (needsToken) {
    const token = getToken()
    if (!token) throw new ApiError(401, 'Add the API token in Settings first.')
    headers.authorization = `Bearer ${token}`
  }
  const res = await fetch(path, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    keepalive: method !== 'GET', // a change is sent even if the page closes now
    signal: AbortSignal.timeout(TIME_LIMIT_MS),
  }).catch((e) => {
    throw e?.name === 'TimeoutError' ? new Error("HashHeater didn't answer in time.") : e
  })
  if (res.status === 401) throw new ApiError(401, "That isn't this machine's API token. Paste the right one in Settings.")
  if (!res.ok) throw new ApiError(res.status, (await res.text()) || res.statusText)
  return res
}

// Mirrors crates/core/src/config.rs.
export interface CoreConfig {
  room: {
    name: string
    /** Left out when it isn't. */
    away?: boolean
    geometry: { width_m: number; length_m: number; height_m: number }
    insulation: Insulation
    construction: Construction
    base_c: number
    target_c: number
    boundaries: Boundary[]
    surroundings: Surroundings
    space_heater_w: number
  }
  heat: { rest_of_system_w: number; psu_efficiency: number; case_airflow_cfm: number }
  electricity: { price_per_kwh: number; currency: string }
  weather: WeatherConfig
  room_sensor: { sensor_id: string | null }
  workload?: {
    intensity_pct: number
    cpu_threads: number | null
    guard: GuardLimits
    /** 'off' = heating is always off after a start; 'resume' = back to the last mode. */
    on_start?: 'off' | 'resume'
    last_mode?: WorkloadMode
    /** Science mode identity; missing from older cores. The passkey reads back empty on other machines. */
    folding?: FoldingSettings
  }
}

export interface FoldingSettings {
  user: string
  team: number | null
  passkey: string
  /** Write user, team and passkey into the Folding@home client. */
  set_on_client: boolean
  /** What folds while Science is on. */
  devices?: FoldDevices
}
/** Mirrors HASHHEATER_TEAM in crates/core/src/workload/folding.rs. */
export const HASHHEATER_TEAM = 1068802
export type FoldDevices = 'auto' | 'gpu' | 'cpu' | 'client'
/** Mirrors crates/core/src/workload/miner.rs. Wallet, password and binary
 *  read "(hidden)" when this dashboard runs on another machine. */
export type MinerKind = 'none' | 'srb_miner' | 'one_zero_miner' | 'lol_miner' | 'xmrig' | 'custom'
export type CustomHeats = 'gpu' | 'cpu' | 'both'
/** Mirrors Revenue in crates/core/src/workload/profit.rs. */
export type Revenue =
  | { source: 'none' }
  | { source: 'nicehash'; algorithm: string }
  | { source: 'zpool'; algorithm: string }
  | { source: 'kryptex'; coin: string; price_id: string; miner_fee_pct: number }
  | { source: 'fixed'; per_day: number }
  | { source: 'script'; command: string; args: string[] }
export interface MinerProfile {
  id: string
  name: string
  miner: MinerKind
  binary: string | null
  algorithm: string
  pool: string
  wallet: string
  worker: string
  password: string
  api_port: number | null
  extra_args: string[]
  /** Custom miner only. */
  custom_heats?: CustomHeats
  /** Custom miner only: whose API it speaks ('none' = none). */
  api_like?: MinerKind
  revenue: Revenue
  /** Expected hashrate, H/s. */
  hashrate_hs: number | null
  /** Expected power, W. */
  power_w: number | null
}
export interface MiningConfig {
  profiles: MinerProfile[]
  switching: 'manual' | 'auto'
  selected: string | null
  auto: { min_minutes: number; min_gain_pct: number; subtract_power: boolean }
  prices: { enabled: boolean; refresh_min: number; account_stats: boolean }
  /** A second miner on the processor (CPU-only profiles). */
  cpu_lane: { enabled: boolean; switching: 'manual' | 'auto'; selected: string | null }
  /** Pause while a game runs. */
  gaming: GamePause
}
export interface GamePause {
  enabled: boolean
  detect_libraries: boolean
  programs: string[]
  ignore: string[]
  resume_after_s: number
}
export interface KryptexWorker {
  worker: string
  online: boolean
  hashrate_30m: number | null
  hashrate_24h: number | null
  valid: number
  stale: number
  invalid: number
  last_share: number | null
}
export interface KryptexAccount {
  workers: KryptexWorker[]
  unpaid: number | null
  paid: number | null
  reward_week: number | null
  reward_month: number | null
}
export interface MiningEstimate {
  source: string
  hashrate_hs: number | null
  hashrate_measured: boolean
  power_w: number | null
  revenue_btc_day: number | null
  /** Coins per day (Kryptex pools). */
  coins_day?: number | null
  revenue_day: number | null
  power_cost_day: number | null
  profit_day: number | null
  note: string | null
}
/** GET /api/workload/mining/status (no wallets in it). */
export interface MiningState {
  switching: 'manual' | 'auto'
  active: string | null
  running: string | null
  profiles: {
    id: string
    name: string
    ready: boolean
    reason: string | null
    estimate: MiningEstimate
    /** Kryptex account stats (only on this machine, when turned on). */
    account?: KryptexAccount
  }[]
  last_switch: { ts: number; from: string | null; to: string; reason: string } | null
  prices: { enabled: boolean; age_s: number | null; btc_price: number | null; error: string | null }
  currency: string
  /** The processor's miner, when the CPU lane is on. */
  cpu_lane?: MiningState
  /** Waiting for a game to close (the game's name only on this machine). */
  paused?: { game: string | null; resume_in_s: number | null }
  /** A miner quit and is started again. */
  restart?: { reason: string; in_s: number; attempt: number }
}
/** Mirrors FoldingDetails in crates/core/src/workload/folding.rs. */
export interface FoldingUnit {
  number: number | null
  project: number | null
  prcg: string | null
  gpu: boolean
  cpus: number
  state: string
  pause_reason: string | null
  progress: number | null
  eta_s: number | null
  ppd: number
  credit: number | null
  run_time_s: number | null
  /** When the core last started on it (ISO, UTC). */
  start_time: string | null
  deadline_s: number | null
  timeout_s: number | null
}
export interface FoldingDetails {
  connected: boolean
  version: string
  folding: boolean
  cpus: number
  cpus_total: number
  gpus: { id: string; description: string; supported: boolean; enabled: boolean }[]
  units: FoldingUnit[]
  ppd: number
  units_done: number | null
  points_done: number | null
  user: string
  team: number | null
  passkey_set: boolean
  web_control: string
}
export const getScienceStatus = async (): Promise<FoldingDetails> =>
  (await call('GET', '/api/workload/science/status')).json()
export const getMiningState = async (): Promise<MiningState> =>
  (await call('GET', '/api/workload/mining/status')).json()
export const getMining = async (): Promise<MiningConfig> => (await call('GET', '/api/workload/mining')).json()
/** Change only the parts named; the profiles are one value. */
export const patchMining = async (change: unknown): Promise<MiningConfig> =>
  (await call('PATCH', '/api/workload/mining', change)).json()

export const getConfig = async (): Promise<CoreConfig> => (await call('GET', '/api/config')).json()
/** Change only the fields named, e.g. `{ workload: { on_start: 'resume' } }`;
 * the core keeps everything else as it is now. A list is one value. */
export const patchConfig = async (change: unknown): Promise<CoreConfig> => (await call('PATCH', '/api/config', change)).json()
export interface FleetMember {
  id?: string
  name: string
  address: string
  port: number
  version: string | null
  online: boolean
  last_seen: number | null
  error: string | null
  snapshot: Snapshot | null
}
export interface Fleet {
  enabled: boolean
  /** Visible on the network right now (older cores: same as enabled). */
  active?: boolean
  pending_networks?: string[]
  approved_networks?: string[]
  /** Home-network adapters found now (physical only; VPNs never appear). */
  candidates?: { interface: string; ip: string; network: string; subnet?: string; router?: string | null; approved: boolean; temporary?: boolean }[]
  listening?: string[]
  name?: string
  error?: string | null
  /** The page is open on the machine itself: only then may it turn the fleet on or off, or set up mining. */
  can_change?: boolean
  /** This machine first. */
  members: FleetMember[]
  total_heat_w: number
  online: number
}
export const getFleet = async (): Promise<Fleet> => (await call('GET', '/api/fleet')).json()
/** `approve`: networks the user left ticked (omit = all found here). */
export const setFleet = async (enabled: boolean, approve?: string[]): Promise<void> => {
  await call('PUT', '/api/fleet', approve ? { enabled, approve } : { enabled })
}
/** Past and current work in a mode, newest first. */
export const getSessions = async (mode: string, limit: number): Promise<Session[]> =>
  (await call('GET', `/api/sessions?mode=${mode}&limit=${limit}`)).json()
export const getSessionTotals = async (mode: string): Promise<CurrencyTotals[]> => (await call('GET', `/api/sessions/totals?mode=${mode}`)).json()
export interface WeatherConfig {
  enabled: boolean
  label: string
  latitude: number
  longitude: number
}
export interface WeatherStatus {
  enabled: boolean
  label: string
  outdoor_c: number | null
  fetched_at: number | null
  error: string | null
  /** The exact request this machine sends (rounded coordinates only). */
  sent: string | null
}
/** GET /api/hue: a Philips Hue bridge, this machine only; never the key.
 *  Mirrors crates/server/src/api/hue.rs. */
export interface HueStatus {
  paired: boolean
  enabled: boolean
  polling: boolean
  address: string | null
  bridge_id: string
  room_id: string | null
  /** The bridge's rooms, to choose from. */
  rooms: { id: string; name: string }[]
  /** The last fresh reading of the chosen room. */
  seen: HueSeen | null
  error: string | null
}
export interface HueSeen {
  lit: number
  temperature_c: number | null
  age_s: number
}
/** A bridge found on the home network. */
export interface HueFound {
  address: string
  bridge_id: string
}
/** With the token, reading too: it says which lamps are lit. */
export const getHue = async (): Promise<HueStatus> => (await call('GET', '/api/hue', undefined, true)).json()
/** Bridges announcing themselves on the home network (mDNS; takes a few seconds). */
export const findHue = async (): Promise<HueFound[]> => (await call('POST', '/api/hue/discover')).json()
/** Pair with the bridge at a private IPv4 address; its button pressed just before. */
export const pairHue = async (address: string): Promise<HueStatus> => (await call('POST', '/api/hue/pair', { address })).json()
export const patchHue = async (change: { room_id?: string; enabled?: boolean }): Promise<HueStatus> =>
  (await call('PATCH', '/api/hue', change)).json()
/** Forget the key, the certificate and the room; polling stops. */
export const forgetHue = async (): Promise<HueStatus> => (await call('DELETE', '/api/hue')).json()

/** Change only the named room fields. */
export const patchRoom = async (change: Record<string, unknown>): Promise<unknown> => (await call('PATCH', '/api/room', change)).json()
/** The MQTT broker of this machine, as its own pages may see it (never the password). */
export interface MqttStatus {
  enabled: boolean
  host: string | null
  port: number | null
  user: string | null
  password_set: boolean
  link: 'off' | 'connecting' | 'connected' | 'failed'
  error: string | null
  /** The broker could not be told to take this machine out of Home Assistant. */
  left_behind: boolean
}
/** `password` left out keeps the saved one, as long as broker and user stay the same; empty clears it. */
export interface MqttChange {
  enabled: boolean
  host: string
  port: number
  user: string
  password?: string
}
// With the token, also to read: where the broker is is this machine's business.
export const getMqtt = async (): Promise<MqttStatus> => (await call('GET', '/api/mqtt', undefined, true)).json()
export const setMqtt = async (change: MqttChange): Promise<MqttStatus> => (await call('PUT', '/api/mqtt', change)).json()
export const forgetMqtt = async (): Promise<MqttStatus> => (await call('DELETE', '/api/mqtt')).json()
export const getWeather = async (): Promise<WeatherStatus> => (await call('GET', '/api/weather')).json()
/** City search through Open-Meteo's geocoding (only when you search). */
export async function searchPlace(name: string): Promise<{ name: string; country?: string; admin1?: string; latitude: number; longitude: number }[]> {
  const r = await fetch(`https://geocoding-api.open-meteo.com/v1/search?count=5&language=en&format=json&name=${encodeURIComponent(name)}`)
  if (!r.ok) throw new Error(`search failed (${r.status})`)
  return ((await r.json()) as { results?: [] }).results ?? []
}

/** A room as other machines can copy it (no people, no cat). Mirrors core RoomDescription. */
export interface RoomDescription {
  name: string
  geometry: { width_m: number; length_m: number; height_m: number }
  insulation: Insulation
  construction: Construction
  boundaries: Boundary[]
  surroundings: Surroundings
  base_c?: number
}
/** Another fleet machine's room, fetched by this machine. */
export const getFleetRoom = async (member: string): Promise<RoomDescription> =>
  (await call('GET', `/api/fleet/room/${encodeURIComponent(member)}`)).json()
// ---- Fleet password, links and joining (this machine only) ----
export interface LinksView {
  available: boolean
  password?: boolean
  id?: string
  links?: { id: string; name: string; version: string; since: number; outbound: boolean }[]
}
export const getLinks = async (): Promise<LinksView> => (await call('GET', '/api/fleet/links')).json()
export const startFleet = async (): Promise<{ password: string }> => (await call('POST', '/api/fleet/password', { create: true })).json()
export const usePassword = async (password: string): Promise<{ password: string }> =>
  (await call('POST', '/api/fleet/password', { password })).json()
export const leaveFleet = async (): Promise<void> => {
  await call('DELETE', '/api/fleet/password')
}
/** Shown on this machine only, and only with the token. */
export const showPassword = async (): Promise<string | null> =>
  ((await (await call('GET', '/api/fleet/password', undefined, true)).json()) as { password: string | null }).password
export interface JoinRequest {
  name: string
  id: string
  digits: string | null
  approved: boolean
  expires_in_s: number
}
export const getRequests = async (): Promise<{ request: JoinRequest | null; abandoned: number }> =>
  (await call('GET', '/api/fleet/requests')).json()
export const decideRequest = async (decision: 'approve' | 'reject' | 'block', digits: string): Promise<void> => {
  await call('POST', '/api/fleet/requests', { decision, digits })
}
export type JoinState =
  | { state: 'idle' }
  | { state: 'asking'; member: string }
  | { state: 'compare'; member: string; digits: string }
  | { state: 'waiting'; member: string; digits: string }
  | { state: 'joined'; member: string }
  | { state: 'failed'; member: string; error: string }
export const getJoining = async (): Promise<JoinState> => (await call('GET', '/api/fleet/joining')).json()
export const askToJoin = async (member: string): Promise<void> => {
  await call('POST', '/api/fleet/joining', { member })
}
export const confirmJoin = async (same: boolean): Promise<void> => {
  await call('POST', '/api/fleet/joining/confirm', { same })
}

export interface CatalogueRoom {
  id: string
  name: string
  mine: boolean
  machines: { id: string; name: string; away: boolean; main: boolean; leads: boolean; you: boolean }[]
}
export const getRooms = async (): Promise<{ rooms: CatalogueRoom[]; linked: string[] }> => (await call('GET', '/api/rooms')).json()
export const moveToRoom = async (room: string): Promise<void> => {
  await call('POST', '/api/rooms/move', { room })
}
export const addRoom = async (name: string): Promise<void> => {
  await call('POST', '/api/rooms', { name })
}
export const setMain = async (room: string, machine: string): Promise<void> => {
  await call('POST', '/api/rooms/main', { room, machine })
}

export const deleteRoom = async (room: string): Promise<void> => {
  await call('DELETE', `/api/rooms/${encodeURIComponent(room)}`)
}
export const forgetMachine = async (machine: string): Promise<void> => {
  await call('DELETE', `/api/rooms/machines/${encodeURIComponent(machine)}`)
}

export const forgetMember = async (name: string): Promise<void> => {
  await call('DELETE', `/api/fleet/members/${encodeURIComponent(name)}`)
}

export const setActivity = async (change: { airing?: boolean; space_heater?: boolean; people?: number; cat?: boolean }) =>
  (await call('POST', '/api/room/activity', change)).json() as Promise<{ airing: boolean; space_heater: boolean; people: number; cat: boolean }>

/** Heat mode on/off and intensity (0–100 %). */
export const setWorkload = async (change: { mode?: WorkloadMode; intensity_pct?: number }): Promise<WorkloadStatus> =>
  (await call('POST', '/api/workload', change)).json()

/** Start a sensor helper program on this machine (e.g. LibreHardwareMonitor). */
export const startProvider = async (id: string): Promise<void> => {
  await call('POST', `/api/providers/${encodeURIComponent(id)}/start`)
}
/** Start the Folding@home client on this machine. */
export const startFolding = () => startProvider('fah')
export const observeRoom = async (temp_c: number): Promise<void> => {
  await call('POST', '/api/room/observe', { temp_c })
}

export function fromCore(c: CoreConfig): Settings {
  return {
    room: { ...c.room.geometry },
    room_name: c.room.name,
    room_away: c.room.away ?? false,
    insulation: c.room.insulation,
    construction: c.room.construction,
    base_c: c.room.base_c,
    target_c: c.room.target_c,
    price_per_kwh: c.electricity.price_per_kwh,
    currency: c.electricity.currency,
    boundaries: c.room.boundaries.map((b) => ({ ...b })),
    surroundings: { ...c.room.surroundings },
    space_heater_w: c.room.space_heater_w,
    room_sensor_id: c.room_sensor.sensor_id,
    pc: { ...c.heat },
  }
}

export function toCore(s: Settings, base: CoreConfig): CoreConfig {
  return {
    ...base,
    room: {
      // Keep what this page doesn't edit (people/cat heat, presence…).
      ...base.room,
      name: s.room_name.trim(),
      away: s.room_away,
      geometry: { ...s.room },
      insulation: s.insulation,
      construction: s.construction,
      base_c: s.base_c,
      target_c: s.target_c,
      boundaries: s.boundaries.map((b) => ({ ...b })),
      surroundings: { ...s.surroundings },
      space_heater_w: s.space_heater_w,
    },
    heat: s.pc ? { ...s.pc } : base.heat,
    electricity: { price_per_kwh: s.price_per_kwh, currency: s.currency.toUpperCase() },
    room_sensor: { ...base.room_sensor, sensor_id: s.room_sensor_id },
  }
}
