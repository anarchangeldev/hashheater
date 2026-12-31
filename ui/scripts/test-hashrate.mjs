// Tests for src/lib/mining-presets.ts: how a hashrate is written.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { hashrate } = await load('/src/lib/mining-presets.ts')

await test('a hashrate is written in the unit that fits', () => {
  const digits = (text) => text.replace(',', '.')
  assert.equal(digits(hashrate(135.5e12)), '135.5 TH/s')
  assert.equal(digits(hashrate(8250)), '8.25 kH/s')
  assert.equal(hashrate(1e6), '1 MH/s')
  assert.equal(hashrate(0), '0 H/s')
  assert.equal(hashrate(null), '—')
})
