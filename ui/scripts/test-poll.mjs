// Tests for src/lib/poll.ts.
import assert from 'node:assert/strict'
import { mock } from 'node:test'
import { load, test } from './testing.mjs'

const { poll } = await load('/src/lib/poll.ts')

await test('polls while the page can be seen, and at once when it is seen again', () => {
  mock.timers.enable({ apis: ['setInterval'] })
  const page = new EventTarget()
  page.hidden = false
  const real = globalThis.document
  globalThis.document = page
  const show = (seen) => {
    page.hidden = !seen
    page.dispatchEvent(new Event('visibilitychange'))
  }
  try {
    let asked = 0
    const stop = poll(() => asked++, 1000)
    assert.equal(asked, 1, 'now')
    mock.timers.tick(2000)
    assert.equal(asked, 3)
    show(false)
    mock.timers.tick(5000)
    assert.equal(asked, 3, 'not while hidden')
    show(true)
    assert.equal(asked, 4)
    stop()
    mock.timers.tick(5000)
    show(true)
    assert.equal(asked, 4)
  } finally {
    globalThis.document = real
    mock.timers.reset()
  }
})
