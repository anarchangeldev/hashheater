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
const { mergeEdits } = await import(pathToFileURL(out).href)

let n = 0
function test(name, fn) {
  fn()
  n++
  console.log(`ok - ${name}`)
}

const loaded = { room: { name: 'Office', target_c: 21, walls: [{ a: 1 }, { a: 2 }] }, weather: { on: false } }
const edit = (change) => mergeEdits(loaded, change(structuredClone(loaded)), {
  room: { name: 'Office', target_c: 23, walls: [{ a: 1 }, { a: 2 }] },
  weather: { on: true },
  newer: 1,
})

test('an edit keeps what changed elsewhere meanwhile', () => {
  const r = edit((c) => ((c.room.name = 'Study'), c))
  assert.deepEqual(r, { room: { name: 'Study', target_c: 23, walls: [{ a: 1 }, { a: 2 }] }, weather: { on: true }, newer: 1 })
})
test('the same field edited in both places: the edit made here wins', () => {
  assert.equal(edit((c) => ((c.room.target_c = 19), c)).room.target_c, 19)
})
test('a list is one value', () => {
  assert.deepEqual(edit((c) => (c.room.walls.pop(), c)).room.walls, [{ a: 1 }])
})
test('nothing edited changes nothing', () => {
  assert.equal(edit((c) => c).room.target_c, 23)
})
test('null and missing fields', () => {
  assert.deepEqual(mergeEdits({ s: null }, { s: 'x' }, { s: null }), { s: 'x' })
  assert.deepEqual(mergeEdits({ s: 'x' }, {}, { s: 'x', t: 1 }), { t: 1 })
})
console.log(`${n} tests passed`)
