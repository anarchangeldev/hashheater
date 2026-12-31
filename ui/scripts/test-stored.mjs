// Tests for src/lib/stored.ts: what the browser remembers for the page.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { read, write } = await load('/src/lib/stored.ts')

async function withStorage(descriptor, run) {
  const before = Object.getOwnPropertyDescriptor(globalThis, 'localStorage')
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, ...descriptor })
  try {
    await run()
  } finally {
    if (before) Object.defineProperty(globalThis, 'localStorage', before)
    else delete globalThis.localStorage
  }
}

await test('a browser that refuses storage remembers until the page closes', () =>
  withStorage({ get: () => { throw new Error('insecure') } }, () => {
    assert.equal(read('a'), null)
    write('a', '1')
    assert.equal(read('a'), '1')
    write('a', null)
    assert.equal(read('a'), null)
  }))

await test('a full storage does not bring the old value back', () => {
  const kept = new Map([['a', 'old']])
  const full = { getItem: (k) => kept.get(k) ?? null, setItem: () => { throw new Error('full') }, removeItem: (k) => kept.delete(k) }
  return withStorage({ value: full }, () => {
    write('a', 'new')
    assert.equal(read('a'), 'new')
    write('a', null)
    assert.equal(read('a'), null)
  })
})
