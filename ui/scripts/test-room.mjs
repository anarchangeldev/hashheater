// Tests for src/lib/room.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const room = await load('/src/lib/room.ts')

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

test('a scan of a room that is no box counts no wall twice', () => {
  const b = box()
  b.walls.push(wall('in', 1, 1, 0, 0, 0))
  b.windows = [{ category: { window: {} }, dimensions: [1.2, 1, 0], identifier: 'w', parentIdentifier: 'zm', transform: T(-1, 0, 0, -1.5) }]
  const old = [
    { name: 'Outer wall', kind: 'outdoor', area_m2: 0, u_value: 1, face: 'wall', side: 'back', auto_area: true },
    { name: 'Floor', kind: 'unheated', area_m2: 0, u_value: 1, face: 'floor', auto_area: true },
    { name: 'Window', kind: 'outdoor', area_m2: 2, u_value: 3, face: 'wall', side: 'back', opening: true },
  ]
  const r = room.parseRoomPlan(JSON.stringify(b))
  const all = room.withScan(r, old)
  const walls = all.reduce((s, x) => (room.faceOf(x) === 'wall' ? s + x.area_m2 : s), 0)
  assert.ok(Math.abs(walls - (4 + 4 + 3 + 3 + 1) * 2.5) < 0.01, `${walls} m² with the window`)
  assert.deepEqual(all.filter((x) => x.auto_area).map((x) => x.name), ['Floor'])
  // Scanned again as a box: the walls listed one by one go.
  const again = room.withScan(room.parseRoomPlan(JSON.stringify(box())), all)
  assert.deepEqual(again.map((x) => x.name), ['Floor', 'Window (from scan)'])
})

test('a box scan keeps what is behind the walls', () => {
  const old = [{ name: 'Outer wall', kind: 'outdoor', area_m2: 0, u_value: 1, face: 'wall', side: 'back', auto_area: true }]
  assert.deepEqual(room.withScan(room.parseRoomPlan(JSON.stringify(box())), old), old)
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


test("a wall's own temperature goes with what is behind it", () => {
  const b = { name: 'Wall', kind: 'unheated', area_m2: 5, u_value: 1, behind_c: 12 }
  room.setKind(b, 'unheated')
  assert.equal(b.behind_c, 12)
  room.setKind(b, 'outdoor')
  assert.equal(b.kind, 'outdoor')
  assert.equal(b.behind_c, null, 'outdoors is as warm as the weather says')
})

test('a door picked from the list is as big as a door, not as the wall that is left', () => {
  const g = { width_m: 4, length_m: 5, height_m: 2.5 }
  const preset = (name) => room.PRESETS.find((p) => p.name === name)
  assert.equal(room.firstArea(g, [], preset('Inner door')), 1.8)
  assert.equal(room.firstArea(g, [], preset('Window — triple glazing')), 1.5)
  const wall = preset('Wall to a heated room')
  assert.equal(room.firstArea(g, [], wall), 45, 'all four walls are missing')
  assert.equal(room.firstArea(g, [{ name: 'Walls', kind: 'heated', face: 'wall', area_m2: 40, u_value: 1 }], wall), 5)
  assert.equal(room.firstArea(g, [{ name: 'Walls', kind: 'heated', face: 'wall', area_m2: 45, u_value: 1 }], wall), 10)
  assert.equal(room.firstArea(g, [], preset('Roof')), 20)
})

test('a door larger than any door is pointed out, a wall or a window is not', () => {
  const surface = (name, area_m2, opening) => ({ name, kind: 'heated', face: 'wall', area_m2, u_value: 2, opening })
  const doors = [surface('Inner door', 45, true), surface('Balcony door', 4, true), surface('Window', 6, true), surface('Wall by the door', 10)]
  assert.deepEqual(room.hugeDoors(doors).map((b) => b.name), ['Inner door'])
})
