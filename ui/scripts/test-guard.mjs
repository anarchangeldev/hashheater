// Tests for src/lib/guard.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { ApiError } = await load('/src/lib/api.ts')
const { limitEdits, stillTyped, stopOf, warmth } = await load('/src/lib/guard.ts')

const saved = { gpu_stop_c: 83, cpu_stop_c: 90, drive_stop_c: 60, rearm_drop_c: 8, stale_after_s: 10 }

await test('only the limits typed here are sent', () => {
  assert.deepEqual(limitEdits(saved, { gpu_stop_c: 80 }), { gpu_stop_c: 80 })
  assert.deepEqual(limitEdits({ ...saved, cpu_stop_c: 70 }, { gpu_stop_c: 80 }), { gpu_stop_c: 80 }, 'also when another was changed elsewhere')
})

await test('an emptied limit is not a change', () => {
  assert.equal(limitEdits(saved, { gpu_stop_c: null }), undefined)
  assert.deepEqual(limitEdits(saved, { gpu_stop_c: null, cpu_stop_c: 85 }), { cpu_stop_c: 85 })
})

await test('a limit stays typed until the core took or refused it', () => {
  const sent = { gpu_stop_c: 80 }
  const typed = { gpu_stop_c: 80, cpu_stop_c: 85 } // the second one meanwhile
  assert.deepEqual(stillTyped(typed, sent), { cpu_stop_c: 85 }, 'saved')
  assert.deepEqual(stillTyped(typed, sent, new ApiError(422, 'too hot')), { cpu_stop_c: 85 }, 'refused')
  assert.deepEqual(stillTyped(typed, sent, new Error("HashHeater didn't answer in time.")), typed)
  assert.deepEqual(stillTyped(typed, sent, new ApiError(401, 'no token')), typed)
})

await test('hot is what the guard stops at, warm what comes close', () => {
  const part = (kind, value) => ({ kind, temp_c: { value } })
  assert.deepEqual([75, 75.1, 82.9, 83].map((t) => warmth(part('gpu', t), saved)), ['', 'warm', 'warm', 'hot'])
  assert.equal(warmth(part('gpu', 75.1), { ...saved, rearm_drop_c: 5 }), '', 'close is within the re-arm drop')
  assert.equal(warmth(part('cpu', 82), saved), '', 'each part by its own limit')
  assert.equal(warmth(part('storage', 60), saved), 'hot')
  assert.equal(warmth(part('board', 200), saved), '', 'not guarded')
  assert.equal(warmth({ kind: 'gpu', temp_c: null }, saved), '')
  assert.equal(warmth(part('gpu', 95), undefined), '', 'no limits known')
  assert.equal(stopOf('cpu', saved), 90)
})
