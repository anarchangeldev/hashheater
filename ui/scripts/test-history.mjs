// Tests for src/lib/history.ts: what past work adds up to.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { perDay, profit, totals } = await load('/src/lib/history.ts')
const at = (day, hour) => new Date(2026, 2, day, hour).getTime() / 1000
const session = (start, last, more = {}) => ({ id: start, mode: 'mining', label: 'x', start, last, seconds: last - start, energy_kwh: 0, revenue: null, cost: null, btc: null, currency: 'CZK', ...more })

await test('a miner that runs for days counts on each of them', () => {
  const days = perDay([session(at(10, 18), at(12, 6), { revenue: 36 })])
  assert.deepEqual(days.map((d) => [new Date(d.day * 1000).getDate(), d.seconds / 3600, d.revenue]), [[12, 6, 6], [11, 24, 24], [10, 6, 6]])
})

await test('a day has all of its sessions, also one just started', () => {
  const [day, ...others] = perDay([session(at(10, 20), at(10, 20)), session(at(10, 8), at(10, 9))])
  assert.equal(others.length, 0)
  assert.deepEqual([day.sessions, day.seconds], [2, 3600])
  assert.equal(perDay([session(at(10, 22), at(11, 0))]).length, 1, 'ended at midnight')
})

await test('crowns and euros are not added together', () => {
  const all = [session(at(11, 8), at(11, 9), { revenue: 2, currency: 'EUR' }), session(at(10, 8), at(10, 9), { revenue: 50 })]
  assert.deepEqual([totals(all).revenue, totals(all).seconds], [2, 7200])
  assert.deepEqual(perDay(all).map((d) => d.revenue), [2, 0])
})

await test('electricity of folding and heating is added up in one currency too', () => {
  for (const mode of ['science', 'heat']) {
    const all = [
      session(at(12, 8), at(12, 9), { mode, cost: 2 }),
      session(at(11, 8), at(11, 9), { mode, cost: 1, currency: 'EUR' }),
      session(at(10, 8), at(10, 9), { mode, currency: null }),
    ]
    assert.equal(totals(all).cost, 2)
    assert.deepEqual(perDay(all).map((d) => d.cost), [2, null, null], 'not known, or in other money, is not free')
  }
})

await test('what mining made is not known without the price of its electricity', () => {
  const made = (cost) => profit(totals([session(at(10, 8), at(10, 9), { revenue: 5, cost })]))
  assert.deepEqual([made(2), made(7), made(0)], [3, -2, 5])
  assert.equal(made(null), null)
})
