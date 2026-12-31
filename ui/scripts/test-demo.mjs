// Tests for src/lib/demo.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { createDemo } = await load('/src/lib/demo.ts')
const { settings } = await load('/src/lib/settings.svelte.ts')
const { warmth } = await load('/src/lib/guard.ts')

await test('the demo has the limits its temperatures are coloured by', () => {
  let snap
  createDemo(() => settings, (s) => (snap = s))()
  const [gpu] = snap.devices
  assert.equal(warmth({ ...gpu, temp_c: { value: 75 } }, snap.workload?.limits), 'warm')
  assert.equal(warmth({ ...gpu, temp_c: { value: 83 } }, snap.workload?.limits), 'hot')
})
