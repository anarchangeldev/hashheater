// Tests for src/lib/room.ts without extra dependencies: transpile with the
// project's TypeScript, then run plain assertions. `npm run test`.
import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { createRequire } from 'node:module'
import { fileURLToPath, pathToFileURL } from 'node:url'

const here = path.dirname(fileURLToPath(import.meta.url))
const ts = createRequire(import.meta.url)('typescript')
const src = fs.readFileSync(path.join(here, '../src/lib/room.ts'), 'utf8')
const js = ts.transpileModule(src, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } }).outputText
const out = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'hh-room-')), 'room.mjs')
fs.writeFileSync(out, js)
const room = await import(pathToFileURL(out).href)

let n = 0
function test(name, fn) {
  fn()
  n++
  console.log(`ok - ${name}`)
}

// Made-up rooms. Transforms are column-major 4×4 with y up (RoomPlan).
const T = (dx, dz, px, pz) => [dx, 0, dz, 0, 0, 1, 0, 0, -dz, 0, dx, 0, px, 1.25, pz, 1]
const wall = (id, w, dx, dz, px, pz) => ({ category: { wall: {} }, dimensions: [w, 2.5, 0], identifier: id, parentIdentifier: null, transform: T(dx, dz, px, pz) })
const door = (parent, dx, dz, px, pz) => ({ category: { door: { isOpen: false } }, dimensions: [0.9, 2, 0], identifier: 'd', parentIdentifier: parent, transform: T(dx, dz, px, pz) })
// 4 m along x (z = ±1.5), 3 m along z (x = ±2).
const box = () => ({
  walls: [wall('zp', 4, 1, 0, 0, 1.5), wall('zm', 4, -1, 0, 0, -1.5), wall('xp', 3, 0, 1, 2, 0), wall('xm', 3, 0, -1, -2, 0)],
  doors: [],
  windows: [],
  openings: [],
})

test('a box scan gives the size and four sides', () => {
  const r = room.parseRoomPlan(JSON.stringify(box()))
  assert.equal(r.box, true)
  assert.deepEqual(r.geometry, { width_m: 4, length_m: 3, height_m: 2.5 })
})

test('left and right as seen looking from the front wall to the back wall', () => {
  // Standing in the door (on the x+ wall) and facing −x with y up, the
  // right hand points to −z: a window on the z− wall is on the right.
  const b = box()
  b.doors = [door('xp', 0, 1, 2, 0)]
  b.windows = [{ category: { window: {} }, dimensions: [1.2, 1, 0], identifier: 'w', parentIdentifier: 'zm', transform: T(-1, 0, 0, -1.5) }]
  const r = room.parseRoomPlan(JSON.stringify(b))
  const side = (name) => r.openings.find((o) => o.name.startsWith(name)).side
  assert.equal(side('Door'), 'front')
  assert.equal(side('Window'), 'right')
})

test('an L-shaped room is not a box', () => {
  const b = box()
  b.walls.push(wall('in', 1, 1, 0, 0, 0))
  const r = room.parseRoomPlan(JSON.stringify(b))
  assert.equal(r.box, false)
  assert.equal(r.walls.length, 5)
})

test('bad files are refused with a message', () => {
  assert.throws(() => room.parseRoomPlan('nope'), /JSON/)
  assert.throws(() => room.parseRoomPlan('{"walls":[]}'), /at least 3/)
  assert.throws(() => room.parseRoomPlan('{"rooms":[]}'), /no walls/)
})

test('automatic areas: rest of the side, never twice', () => {
  const g = { width_m: 4, length_m: 5, height_m: 2.5 }
  const bs = [
    { name: 'back', kind: 'outdoor', area_m2: 0, u_value: 1, face: 'wall', side: 'back', auto_area: true },
    { name: 'back again', kind: 'outdoor', area_m2: 0, u_value: 1, face: 'wall', side: 'back', auto_area: true },
    { name: 'Window', kind: 'outdoor', area_m2: 2, u_value: 3, face: 'wall', side: 'back', opening: true },
    { name: 'other walls', kind: 'heated', area_m2: 0, u_value: 1, face: 'wall', side: null, auto_area: true },
    { name: 'Floor over cellar', kind: 'unheated', area_m2: 0, u_value: 1, auto_area: true },
    { name: 'Ceiling', kind: 'heated', area_m2: 0, u_value: 1.5, face: 'ceiling', auto_area: true },
  ]
  assert.deepEqual(room.resolveAreas(g, bs), [8, 0, 2, 35, 20, 20])
  assert.ok(room.describedShare(g, bs) > 0.99)
  assert.ok(room.describedShare(g, [bs[2]]) < room.MIN_DESCRIBED_SHARE)
})

test('a scan looks at the room from its door', () => {
  const b = box()
  b.doors = [door('xp', 0, 1, 2, 0)]
  b.windows = [{ category: { window: {} }, dimensions: [1.2, 1, 0], identifier: 'w', parentIdentifier: 'xm', transform: T(0, -1, -2, 0) }]
  const r = room.parseRoomPlan(JSON.stringify(b))
  const side = (name) => r.openings.find((o) => o.name.startsWith(name)).side
  assert.equal(side('Door'), 'front')
  assert.equal(side('Window'), 'back')
  // The door and window walls are the 3 m ones: they are now the width.
  assert.deepEqual(r.geometry, { width_m: 3, length_m: 4, height_m: 2.5 })
})

test('turning the room moves walls and swaps width and length', () => {
  const g = { width_m: 3, length_m: 5, height_m: 2.5 }
  const bs = [{ name: 'Window', kind: 'outdoor', area_m2: 2, u_value: 2, face: 'wall', side: 'back', opening: true }, { name: 'Floor', kind: 'unheated', area_m2: 0, u_value: 1, face: 'floor', auto_area: true }]
  const r = room.turnRoom(g, bs, 1)
  assert.equal(r.boundaries[0].side, 'left')
  assert.equal(r.boundaries[1].side, undefined)
  assert.deepEqual(r.geometry, { width_m: 5, length_m: 3, height_m: 2.5 })
  assert.deepEqual(room.turnRoom(r.geometry, r.boundaries, -1).boundaries[0].side, 'back')
  assert.deepEqual(room.turnRoom(g, bs, 4).geometry, g)
})

console.log(`${n} tests passed`)
