// Tests for src/lib/hue.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const hue = await load('/src/lib/hue.ts')

// Made-up Hue rooms.
const rooms = [
  { id: 'room-made-up-1', name: 'Kitchen' },
  { id: 'room-made-up-2', name: ' office ' },
]

await test('the Hue room named like this room is offered first', () => {
  assert.equal(hue.sameNamedRoom(rooms, 'Office'), 'room-made-up-2')
  assert.equal(hue.sameNamedRoom(rooms, 'Bedroom'), null)
  assert.equal(hue.sameNamedRoom(rooms, ''), null, 'an unnamed room is named like none')
})

await test('a Hue thermometer can be picked for the room, by its own id', () => {
  const devices = [
    { id: 'cpu', kind: 'cpu', name: 'CPU', temp_c: { value: 50, quality: 'measured' } },
    { id: 'hue:temp-made-up-1', kind: 'board', name: 'Hue sensor', temp_c: { value: 19.5, quality: 'measured' } },
    { id: 'hue:temp-made-up-2', kind: 'board', name: 'Hue sensor' },
  ]
  assert.deepEqual(hue.roomThermometers(devices), [{ id: 'hue:temp-made-up-1', label: 'Hue sensor (room thermometer)', value: 19.5 }])
})

await test('a Hue thermometer is the room, not the board', () => {
  assert.equal(hue.kindLabel({ id: 'hue:temp-made-up-1', kind: 'board' }), 'ROOM')
  assert.equal(hue.kindLabel({ id: 'lpc/0', kind: 'board' }), 'BOARD')
  assert.equal(hue.kindLabel({ id: 'nvidia:0', kind: 'gpu' }), 'GPU')
})

await test('what the bridge sees, in one line', () => {
  const line = (seen) => hue.seenLine({ room_id: 'room-made-up-1', rooms, seen })
  assert.equal(line({ lit: 2, temperature_c: 19.25, age_s: 12 }), '💡 2 lamps lit · 🌡️ 19.3 °C')
  assert.equal(line({ lit: 1, temperature_c: null, age_s: 12 }), '💡 1 lamp lit')
  assert.equal(line({ lit: 0, temperature_c: null, age_s: 12 }), 'No lamp lit')
  assert.equal(line(null), 'Nothing read yet')
})

await test('no lamp is said to be out before a room is chosen, or once the bridge lost it', () => {
  const seen = { lit: 0, temperature_c: null, age_s: 12 }
  for (const room_id of [null, 'room-gone']) {
    assert.equal(hue.seenLine({ room_id, rooms, seen }), 'Choose its room to see the lamps there')
  }
})

await test('rooms are waited for only while the bridge is asked', () => {
  assert.equal(hue.roomsHint({ enabled: true, rooms: [] }), 'Reading the rooms…')
  assert.equal(hue.roomsHint({ enabled: false, rooms: [] }), 'Turn the bridge on to see its rooms')
  assert.equal(hue.roomsHint({ enabled: false, rooms }), 'Choose the room')
})

await test('a room the bridge has not listed shows the hint, not an empty choice', () => {
  assert.equal(hue.roomShown({ room_id: 'room-made-up-2', rooms }, null, 'Kitchen'), 'room-made-up-2')
  assert.equal(hue.roomShown({ room_id: null, rooms }, null, 'Kitchen'), 'room-made-up-1', 'the one named like this room')
  assert.equal(hue.roomShown({ room_id: 'room-made-up-2', rooms }, 'room-made-up-1', ''), 'room-made-up-1', 'the one just picked')
  assert.equal(hue.roomShown({ room_id: 'room-made-up-2', rooms: [] }, null, 'Kitchen'), '', 'Hue is off')
})
