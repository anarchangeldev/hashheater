// Tests for src/lib/merge.ts, set up like test-room.mjs.
import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { createRequire } from 'node:module'
import { fileURLToPath, pathToFileURL } from 'node:url'

const here = path.dirname(fileURLToPath(import.meta.url))
const ts = createRequire(import.meta.url)('typescript')
const src = fs.readFileSync(path.join(here, '../src/lib/merge.ts'), 'utf8')
const js = ts.transpileModule(src, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } }).outputText
const out = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'hh-merge-')), 'merge.mjs')
fs.writeFileSync(out, js)
const { edits, refill, same } = await import(pathToFileURL(out).href)

let n = 0
function test(name, fn) {
  fn()
  n++
  console.log(`ok - ${name}`)
}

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
console.log(`${n} tests passed`)
