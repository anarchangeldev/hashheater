import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { unsaved, withOptionsOf, wholeSetup } = await load('/src/lib/mining-form.ts')
const { edits } = await load('/src/lib/merge.ts')

const profile = (id, more = {}) => ({ id, name: id, binary: null, pool: 'p', wallet: 'w', worker: '', algorithm: 'a', api_port: null, power_w: 100, ...more })
const loaded = {
  profiles: [profile('one'), profile('cpu')],
  switching: 'manual',
  selected: 'one',
  auto: { min_minutes: 10, min_gain_pct: 5, subtract_power: true },
  prices: { enabled: true, refresh_min: 10 },
  cpu_lane: { enabled: true, switching: 'manual', selected: 'cpu' },
}

await test('an option is saved without the profiles being typed', () => {
  const typed = structuredClone(loaded)
  typed.profiles[0].wallet = 'half a wal'
  typed.profiles.push(profile('new', { pool: '' }))
  typed.selected = 'new'
  typed.cpu_lane.selected = 'new'
  typed.auto.min_minutes = null
  typed.prices.enabled = false

  assert.deepEqual(edits(loaded, withOptionsOf(typed, loaded)), { prices: { enabled: false } })
})

await test('a saved profile can be chosen for the processor', () => {
  const typed = structuredClone(loaded)
  typed.cpu_lane.selected = 'one'
  assert.deepEqual(edits(loaded, withOptionsOf(typed, loaded)), { cpu_lane: { selected: 'one' } })
  typed.cpu_lane.selected = null
  assert.deepEqual(edits(loaded, withOptionsOf(typed, loaded)), { cpu_lane: { selected: null } })
})

await test('the button saves everything, tidied up', () => {
  const typed = structuredClone(loaded)
  typed.profiles = [profile('one', { wallet: ' w2 ', power_w: null, binary: '  ' })]
  typed.prices.refresh_min = null

  const sent = edits(loaded, wholeSetup(typed, loaded))

  assert.deepEqual(sent, { profiles: [profile('one', { wallet: 'w2', power_w: null })] })
})

await test('typed and not saved yet: only what the button saves counts', () => {
  const typed = structuredClone(loaded)
  assert.equal(unsaved(typed, loaded), false)
  typed.auto.min_minutes = 30
  typed.profiles[0].wallet = 'w '
  assert.equal(unsaved(typed, loaded), false, 'an option, or a space that is not saved')
  typed.profiles[0].wallet = 'w2'
  assert.equal(unsaved(typed, loaded), true)
  assert.equal(unsaved({ ...loaded, profiles: [loaded.profiles[1]] }, loaded), true, 'removed')
  assert.equal(unsaved({ ...loaded, profiles: loaded.profiles.toReversed() }, loaded), true, 'moved')
})
