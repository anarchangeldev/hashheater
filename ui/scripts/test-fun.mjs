// Tests for src/lib/fun.ts: what the heat is compared to.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { comparisons } = await load('/src/lib/fun.ts')
const said = (watts) => comparisons(watts).map((c) => c.text)

await test('a few watts are not a whole person', () => {
  assert.deepEqual(said(4), ['0.002 space heaters', '1/25 of a person sitting in the room', '1/20 of a candle', 'a cup of tea every 6 h'])
})

await test('a working computer is compared in whole things', () => {
  assert.deepEqual(said(100), ['0.05 space heaters', 'a person sitting in the room', 'a candle', 'a cup of tea every 14 min'])
  assert.deepEqual(said(420), ['0.21 space heaters', '4 people sitting in the room', '5 candles', 'a cup of tea every 3 min'])
})
