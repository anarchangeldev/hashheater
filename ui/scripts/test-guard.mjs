// Tests for src/lib/guard.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { limitEdits } = await load('/src/lib/guard.ts')

const saved = { gpu_stop_c: 83, cpu_stop_c: 90, drive_stop_c: 60, rearm_drop_c: 8, stale_after_s: 10 }

await test('only the limits typed here are sent', () => {
  assert.deepEqual(limitEdits(saved, { gpu_stop_c: 80 }), { gpu_stop_c: 80 })
  assert.deepEqual(limitEdits({ ...saved, cpu_stop_c: 70 }, { gpu_stop_c: 80 }), { gpu_stop_c: 80 }, 'also when another was changed elsewhere')
})

await test('an emptied limit is not a change', () => {
  assert.equal(limitEdits(saved, { gpu_stop_c: null }), undefined)
  assert.deepEqual(limitEdits(saved, { gpu_stop_c: null, cpu_stop_c: 85 }), { cpu_stop_c: 85 })
})
