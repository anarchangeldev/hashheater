// Tests for src/lib/modes.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { fixable, ready } = await load('/src/lib/modes.ts')

const off = (reason) => ({ state: 'unavailable', reason, hint: null })
/** What the core says; `more` is by mode. */
const status = (more, mode = 'off') => ({
  mode,
  modes: ['off', 'heat', 'science', 'mining'].map((m) => ({ mode: m, availability: { state: 'available' }, workload: m === 'off' ? null : m, blocked: null, ...more[m] })),
})
const can = (w) => ['heat', 'science', 'mining'].map((m) => (ready(w, m) ? 'pick' : fixable(w, m) ? 'fix' : 'no'))

await test('a mode is picked, or fixed with a click, or neither', () => {
  assert.deepEqual(can(status({})), ['pick', 'pick', 'pick'])
  assert.deepEqual(can(status({ science: { availability: off('not running') }, mining: { workload: null, availability: off('no miner set up') } })), ['pick', 'fix', 'fix'])
  assert.deepEqual(can(status({ science: { workload: null, availability: off('not available here') } })), ['pick', 'no', 'pick'])
  assert.deepEqual(can(status({ heat: { blocked: { code: 'x', message: 'no temperature' } } })), ['no', 'pick', 'pick'])
})

await test('where another HashHeater heats, mining is not a matter of setting it up', () => {
  const none = { workload: null, availability: off('another HashHeater on this computer does the heating') }
  assert.deepEqual(can(status({ heat: none, science: none, mining: none })), ['no', 'no', 'no'])
})
