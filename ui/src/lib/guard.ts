// The guard's limits.

import { edits, refill } from './merge'
import type { DeviceKind, DeviceSample, GuardLimits } from './types'

/** What is typed into the limits; a field not touched isn't in it, an emptied one is `null`. */
export type TypedLimits = Partial<Record<keyof GuardLimits, number | null>>

/** What of it to send; `undefined` when nothing changes. */
export const limitEdits = (saved: GuardLimits, typed: TypedLimits) => edits(saved, refill({ ...saved, ...typed }, saved))

/** Where the guard stops the work for a kind of part; `null` = not guarded. */
export const stopOf = (kind: DeviceKind, l: GuardLimits) =>
  kind === 'gpu' ? l.gpu_stop_c : kind === 'cpu' ? l.cpu_stop_c : kind === 'storage' ? l.drive_stop_c : null

/** `hot`: the guard stops at this. `warm`: at most 5 °C to go. */
export function warmth(d: Pick<DeviceSample, 'kind' | 'temp_c'>, limits: GuardLimits | undefined): '' | 'warm' | 'hot' {
  const stop = limits && stopOf(d.kind, limits)
  if (stop == null || !d.temp_c) return ''
  const left = stop - d.temp_c.value

  return left <= 0 ? 'hot' : left <= 5 ? 'warm' : ''
}
