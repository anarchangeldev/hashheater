// Tests for src/lib/note.svelte.ts.
import assert from 'node:assert/strict'
import { mock } from 'node:test'
import { load, test } from './testing.mjs'

const { Note } = await load('/src/lib/note.svelte.ts')

await test('a passing note goes by itself, and takes nothing said since with it', () => {
  mock.timers.enable({ apis: ['setTimeout'] })
  try {
    const note = new Note()
    note.done('Thanks', 4000)
    assert.deepEqual(note.said, { ok: true, text: 'Thanks' })
    mock.timers.tick(4000)
    assert.equal(note.said, null)

    note.done('Thanks', 4000)
    mock.timers.tick(3000)
    note.failed(new Error('out of range'))
    mock.timers.tick(4000)
    assert.deepEqual(note.said, { ok: false, text: 'out of range' })
  } finally {
    mock.timers.reset()
  }
})
