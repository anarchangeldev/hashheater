// Tests for src/lib/merge.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { edits, rebase, refill, same } = await load('/src/lib/merge.ts')

const loaded = { room: { name: 'Office', target_c: 21, walls: [{ a: 1 }, { a: 2 }] }, sensor: 'x', weather: { on: false } }
const edit = (change) => edits(loaded, change(structuredClone(loaded)))

test('only the edited field is sent, nested like the original', () => {
  assert.deepEqual(edit((c) => ((c.room.name = 'Study'), c)), { room: { name: 'Study' } })
})
test('nothing edited sends nothing', () => {
  assert.equal(edit((c) => c), undefined)
})
test('a list is one value', () => {
  assert.deepEqual(edit((c) => (c.room.walls.pop(), c)), { room: { walls: [{ a: 1 }] } })
  assert.equal(edit((c) => ((c.room.walls = [{ a: 1 }, { a: 2 }]), c)), undefined)
})
test('turning something off sends null', () => {
  assert.deepEqual(edit((c) => ((c.sensor = null), c)), { sensor: null })
})
test('a field the page started without', () => {
  assert.deepEqual(edits({ room: {} }, { room: { away: true } }), { room: { away: true } })
})
test('same compares by value', () => {
  assert.ok(same({ a: [1, { b: 2 }] }, { a: [1, { b: 2 }] }))
  assert.ok(!same({ a: [1] }, { a: [1, 2] }))
})
test('an emptied number goes back to the saved one, nothing else does', () => {
  const saved = { room: { height_m: 3, name: 'Office' }, walls: [{ area_m2: 12, behind_c: null }], sensor: 'x' }
  const typed = { room: { height_m: null, name: '' }, walls: [{ area_m2: NaN, behind_c: null }, { area_m2: null }], sensor: null }
  assert.deepEqual(refill(typed, saved), {
    room: { height_m: 3, name: '' },
    walls: [{ area_m2: 12, behind_c: null }, { area_m2: null }],
    sensor: null,
  })
  assert.equal(edits(saved.room, refill({ height_m: null, name: 'Office' }, saved.room)), undefined)
})
test('what was sent gives way to what is saved now, what was typed since stays', () => {
  const sent = { room: { width_m: 999, length_m: 5 }, walls: [{ u: 9 }, { u: 1 }], sensor: 'x' }
  const saved = { room: { width_m: 4, length_m: 5 }, walls: [{ u: 1 }, { u: 1 }], sensor: null }
  assert.deepEqual(rebase(sent, sent, saved), saved)
  assert.deepEqual(rebase({ room: { width_m: 999, length_m: 6 }, walls: [{ u: 9 }, { u: 2 }], sensor: 'x' }, sent, saved), {
    room: { width_m: 4, length_m: 6 },
    walls: [{ u: 1 }, { u: 2 }],
    sensor: null,
  })
  const longer = [{ u: 9 }, { u: 1 }, { u: 3 }]
  assert.deepEqual(rebase({ ...sent, walls: longer }, sent, saved).walls, longer, 'a wall added since: the list stays as typed')
})
test('a field that turns up or goes away in what is saved', () => {
  assert.deepEqual(rebase({ a: 1 }, { a: 1 }, { a: 1, side: 'left' }), { a: 1, side: 'left' })
  assert.ok(same(rebase({ a: 1, side: 'left' }, { a: 1, side: 'left' }, { a: 1 }), { a: 1 }))
})
