// Tests for src/lib/connection.ts: whose numbers are shown, and when.
import assert from 'node:assert/strict'
import { mock } from 'node:test'
import { load, test } from './testing.mjs'

const { connect } = await load('/src/lib/connection.ts')
const { DEFAULTS } = await load('/src/lib/settings.svelte.ts')

/** A page talking to a core that the test plays. */
async function page(demo, run) {
  mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'] })
  const real = globalThis.WebSocket
  const sockets = []
  globalThis.WebSocket = class {
    constructor() {
      sockets.push(this)
    }
    close() {}
  }
  const p = { snap: null, live: false, updated: 0, sockets }
  const stop = connect({ url: 'ws://core', demo, getSettings: () => DEFAULTS, onSnapshot: (s) => (p.snap = s), onLive: (l) => (p.live = l), onUpdated: () => p.updated++ })
  p.says = (s) => sockets.at(-1).onmessage({ data: JSON.stringify(s) })
  try {
    run(p)
  } finally {
    stop()
    globalThis.WebSocket = real
    mock.timers.reset()
  }
}

await test('a core that goes away leaves no numbers, least of all made-up ones', () =>
  page(true, (p) => {
    p.says({ ts: 1 })
    assert.deepEqual([p.snap, p.live], [{ ts: 1 }, true])
    p.sockets[0].onclose()
    assert.deepEqual([p.snap, p.live], [null, false])
    mock.timers.tick(5000)
    assert.equal(p.snap, null)
    p.says({ ts: 2 })
    assert.deepEqual([p.snap, p.live], [{ ts: 2 }, true], 'and back again')
  }))

await test('the demo shows only where no core ever answered', async () => {
  await page(true, (p) => {
    assert.equal(p.snap, null, 'not while still connecting')
    p.sockets[0].onclose()
    assert.ok(p.snap.demo)
    assert.equal(p.live, false)
  })
  await page(false, (p) => {
    p.sockets[0].onclose()
    assert.equal(p.snap, null, 'never in the desktop app')
  })
})

await test('a core that fell silent counts as gone', () =>
  page(true, (p) => {
    p.says({ ts: 1 })
    for (let s = 2; s < 40; s++) {
      mock.timers.tick(1000)
      p.says({ ts: s })
    }
    assert.deepEqual([p.live, p.sockets.length], [true, 1])
    mock.timers.tick(20_000)
    assert.deepEqual([p.snap, p.live], [null, false])
    mock.timers.tick(1000)
    assert.equal(p.sockets.length, 2, 'and is tried again')
  }))

await test('a core that comes back in another version is noticed', () =>
  page(true, (p) => {
    p.says({ ts: 1, version: '1.0.0' })
    p.sockets[0].onclose()
    mock.timers.tick(5000)
    p.says({ ts: 2, version: '1.0.0' })
    assert.equal(p.updated, 0, 'only restarted')
    p.sockets.at(-1).onclose()
    mock.timers.tick(5000)
    p.says({ ts: 3, version: '1.0.1' })
    assert.equal(p.updated, 1)
  }))
