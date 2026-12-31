// What the parts of the mining form save.

import type { MiningConfig } from './api'
import { refill, same } from './merge'

/** One entry per line; empty lines don't count. */
export const lines = (text: string) => text.split('\n').map((l) => l.trim()).filter(Boolean)

/** An emptied number is not a change in the options. */
function filled({ profiles: _, ...options }: MiningConfig, loaded: MiningConfig | null) {
  return refill(options, loaded)
}

/**
 * The setup with only what "How it runs" edits: profiles being typed, and the
 * choice of one that isn't saved yet, wait for the button.
 */
export function withOptionsOf(typed: MiningConfig, loaded: MiningConfig): MiningConfig {
  const options = filled(typed, loaded)
  const known = loaded.profiles.some((p) => p.id === options.cpu_lane.selected)
  const selected = known || options.cpu_lane.selected === null ? options.cpu_lane.selected : loaded.cpu_lane.selected

  return {
    ...options,
    cpu_lane: { ...options.cpu_lane, selected },
    profiles: loaded.profiles,
    selected: loaded.selected,
  }
}

/** The whole setup as typed, tidied up. In a profile an emptied number means "not known". */
export function wholeSetup(typed: MiningConfig, loaded: MiningConfig | null): MiningConfig {
  return {
    ...filled(typed, loaded),
    profiles: typed.profiles.map((p) => ({
      ...p,
      binary: p.binary?.trim() || null,
      pool: p.pool.trim(),
      wallet: p.wallet.trim(),
      worker: p.worker.trim(),
      algorithm: p.algorithm.trim(),
      api_port: p.api_port ? Number(p.api_port) : null,
      power_w: p.power_w ? Number(p.power_w) : null,
    })),
  }
}

/** Profiles were edited and wait for the button; the options save themselves. */
export const unsaved = (typed: MiningConfig, loaded: MiningConfig) => !same(wholeSetup(typed, loaded).profiles, loaded.profiles)
