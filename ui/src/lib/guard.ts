// The guard's limits.

import { ApiError } from './api'
import { edits, refill } from './merge'
import type { DeviceKind, DeviceSample, GuardLimits } from './types'

/** What is typed into the limits; a field not touched isn't in it, an emptied one is `null`. */
export type TypedLimits = Partial<Record<keyof GuardLimits, number | null>>

/** What of it to send; `undefined` when nothing changes. */
export const limitEdits = (saved: GuardLimits, typed: TypedLimits) => edits(saved, refill({ ...saved, ...typed }, saved))

/** What is still typed once `sent` was answered. What the core refused goes back to the value in force; what it never got to judge stays. */
export function stillTyped(typed: TypedLimits, sent: TypedLimits, error?: unknown): TypedLimits {
  const refused = error instanceof ApiError && error.status === 422
  if (error !== undefined && !refused) return typed
  return Object.fromEntries(Object.entries(typed).filter(([key, value]) => value !== sent[key as keyof GuardLimits]))
}

/** Where the guard stops the work for a kind of part; `null` = not guarded. */
export const stopOf = (kind: DeviceKind, l: GuardLimits) =>
  kind === 'gpu' ? l.gpu_stop_c : kind === 'cpu' ? l.cpu_stop_c : kind === 'storage' ? l.drive_stop_c : null

/** `hot`: the guard stops at this. `warm`: too warm to start again after a stop. The terminal colours by the same rule. */
export function warmth(d: Pick<DeviceSample, 'kind' | 'temp_c'>, limits: GuardLimits | undefined): '' | 'warm' | 'hot' {
  const stop = limits && stopOf(d.kind, limits)
  if (!limits || stop == null || !d.temp_c) return ''
  const t = d.temp_c.value

  return t >= stop ? 'hot' : t > stop - limits.rearm_drop_c ? 'warm' : ''
}
