// Tests for src/lib/format.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { ago, big, duration, money, roughly, sats } = await load('/src/lib/format.ts')

await test('a duration has at most two units', () => {
  assert.deepEqual([20, 2700, 3570, 11_100, 187_200].map(duration), ['0 min', '45 min', '1 h 0 min', '3 h 5 min', '2 d 4 h'])
  assert.deepEqual([45, 720, 12_240, 181_440].map(roughly), ['45 s', '12 min', '3.4 h', '2.1 days'])
})

await test('how long ago something was', () => {
  assert.deepEqual([1000, 995, 940, 400].map((ts) => ago(ts, 1000)), ['just now', 'just now', '60 s ago', '10 min ago'])
})

await test('money and large numbers', () => {
  const plain = (text) => text.replace(',', '.')
  assert.deepEqual([1.234, 31.8, -0.5].map((v) => plain(money(v, 'CZK'))), ['1.23 CZK', '32 CZK', '-0.50 CZK'])
  assert.equal(plain(money(31.8, 'EUR', 1)), '31.8 EUR')
  assert.equal(money(null, 'CZK'), '—')
  assert.deepEqual([sats(0.0000012), sats(null)], ['120 sat', '—'])
  assert.deepEqual([950, 12_345, 1_234_567].map(big), ['950', '12.3 k', '1.23 M'])
})
