// What can be done with each mode on this machine.

import type { WorkloadMode, WorkloadStatus } from './types'

export const modeInfo = (w: WorkloadStatus, m: WorkloadMode) => w.modes.find((x) => x.mode === m)

/** A temperature the mode needs is missing. Not said of the mode that is on. */
export const blockedFor = (w: WorkloadStatus, m: WorkloadMode) => (w.mode === m ? null : (modeInfo(w, m)?.blocked ?? null))

export const ready = (w: WorkloadStatus, m: WorkloadMode) => modeInfo(w, m)?.availability.state === 'available' && !blockedFor(w, m)

/** Why a mode isn't ready, as the core says it. */
export function whyNot(w: WorkloadStatus, m: WorkloadMode): string {
  const a = modeInfo(w, m)?.availability
  return blockedFor(w, m)?.message ?? (a?.state === 'unavailable' ? (a.hint ?? a.reason) : '')
}

/** Not ready, but one click away: start its program, or open its setup. */
export function fixable(w: WorkloadStatus, m: WorkloadMode): boolean {
  if (ready(w, m) || blockedFor(w, m)) return false
  // Without a miner Mining reports no workload, like a mode that can't be here
  // at all. That is so only where not even Heat is.
  const here = m === 'mining' ? 'heat' : m
  return m !== 'heat' && !!modeInfo(w, here)?.workload
}
