// The guard's limits.

import { edits, refill } from './merge'
import type { GuardLimits } from './types'

/** What is typed into the limits; a field not touched isn't in it, an emptied one is `null`. */
export type TypedLimits = Partial<Record<keyof GuardLimits, number | null>>

/** What of it to send; `undefined` when nothing changes. */
export const limitEdits = (saved: GuardLimits, typed: TypedLimits) => edits(saved, refill({ ...saved, ...typed }, saved))
