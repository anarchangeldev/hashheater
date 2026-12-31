// Demo data source, used when no HashHeater core is reachable.
// Mirrors crates/core/src/sensors/sim.rs and the physics in physics.rs —
// real installs never use this; the core does all the maths.

import type { Snapshot } from './types'
import { LOSS_PER_M3, MASS_MULTIPLIER, type Settings } from './settings.svelte'

const AIR_RHO = 1.204
const AIR_CP = 1005
const CFM = 0.000471947
// Speed up room warming in the demo so something visibly happens.
const ROOM_TIME_WARP = 120

/** Nothing runs in the demo; the limits (the core's defaults) colour the temperatures. */
const OFF: Snapshot['workload'] = {
  mode: 'off', state: 'off', running: false, intensity_pct: 30, effective_pct: 0, workload: null, threads: null,
  guard: { state: 'ok' },
  limits: { gpu_stop_c: 83, cpu_stop_c: 90, drive_stop_c: 70, rearm_drop_c: 10, stale_after_s: 5 },
  added_w: null, hint_max_w: null, since: null, stopped: null, modes: [],
}

const approach = (x: number, target: number, dt: number, tau: number) =>
  target + (x - target) * Math.exp(-dt / tau)

export function createDemo(getSettings: () => Settings, onSnapshot: (s: Snapshot) => void): () => void {
  let gpuW = 15, cpuW = 16, gpuT = 35, cpuT = 38
  let roomC = getSettings().base_c
  const start = performance.now()

  const tick = () => {
    const cfg = getSettings()
    const volume = cfg.room.width_m * cfg.room.length_m * cfg.room.height_m
    const ua = volume * LOSS_PER_M3[cfg.insulation]
    const c = volume * AIR_RHO * AIR_CP * MASS_MULTIPLIER[cfg.construction]

    const t = (performance.now() - start) / 1000
    const wobble = 1 + 0.03 * Math.sin(t / 7)
    gpuW = approach(gpuW, 250 * wobble, 1, 3)
    cpuW = approach(cpuW, 88, 1, 2)
    gpuT = approach(gpuT, 30 + gpuW * 0.17, 1, 60)
    cpuT = approach(cpuT, 32 + cpuW * 0.45, 1, 30)

    const comp = gpuW + cpuW
    const dc = comp + 40
    const heat = dc / 0.9
    const eq = cfg.base_c + heat / ua
    const tau = c / ua
    roomC = eq + (roomC - eq) * Math.exp(-ROOM_TIME_WARP / tau)
    const target = cfg.target_c
    const ttt = target <= roomC ? 0 : target >= eq ? null : tau * Math.log((eq - roomC) / (eq - target))

    onSnapshot({
      ts: Date.now() / 1000,
      demo: true,
      version: 'demo',
      devices: [
        {
          id: 'sim:gpu', kind: 'gpu', name: 'Demo GPU',
          power_w: { value: gpuW, quality: 'measured' },
          temp_c: { value: gpuT, quality: 'measured' },
          load_pct: 100, fan_pct: Math.min(100, Math.max(30, 30 + (gpuT - 40) * 1.5)), power_limit_w: 250,
        },
        {
          id: 'sim:cpu', kind: 'cpu', name: 'Demo CPU',
          power_w: { value: cpuW, quality: 'estimated' },
          temp_c: { value: cpuT, quality: 'measured' },
          load_pct: 100, fan_pct: null, power_limit_w: null,
        },
      ],
      providers: [
        { id: 'sim', label: 'Simulated hardware', availability: { state: 'available' } },
        { id: 'core', label: 'HashHeater core', availability: { state: 'unavailable', reason: 'not running', hint: 'Start `hashheater serve` to see real data' } },
        { id: 'plug', label: 'Smart plug', availability: { state: 'unavailable', reason: 'not configured', hint: 'Add a Shelly or Tasmota plug for real wall power' } },
      ],
      heat: {
        components_w: { value: comp, quality: 'estimated' },
        rest_w: { value: 40, quality: 'estimated' },
        psu_loss_w: { value: heat - dc, quality: 'estimated' },
        heat_w: { value: heat, quality: 'estimated' },
        exhaust_delta_k: heat / (AIR_RHO * AIR_CP * 100 * CFM),
        airflow_cfm: 100,
      },
      room: { ...cfg.room, current_c: roomC, target_c: target },
      forecast: { equilibrium_c: eq, time_constant_h: tau / 3600, time_to_target_s: ttt },
      workload: OFF,
    })
  }
  tick()
  const id = setInterval(tick, 1000)
  return () => clearInterval(id)
}
