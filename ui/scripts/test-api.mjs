// Tests for src/lib/api.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

globalThis.window ??= {}

const { getConfig, getHue, observeRoom, setToken, showPassword } = await load('/src/lib/api.ts')

/** What the page asked for, answered with `status`. */
async function asked(status, run) {
  const real = globalThis.fetch
  const calls = []
  globalThis.fetch = async (url, options) => {
    calls.push({ url, ...options })
    return new Response(status === 200 ? '{"password":"made-up"}' : 'missing or wrong API token', { status })
  }
  try {
    return { calls, error: await run().then(() => null, (e) => e) }
  } finally {
    globalThis.fetch = real
  }
}

await test('a change without a token is not even sent', async () => {
  setToken('')
  const { calls, error } = await asked(200, () => observeRoom(21))
  assert.deepEqual(calls, [])
  assert.deepEqual([error.status, error.message], [401, 'Add the API token in Settings first.'])
  assert.equal((await asked(200, getConfig)).error, null, 'reading needs none')
  assert.equal((await asked(200, showPassword)).error.status, 401, 'the password does')
})

await test('a token that is refused is told in one sentence', async () => {
  setToken('made-up')
  for (const run of [() => observeRoom(21), showPassword]) {
    const { calls, error } = await asked(401, run)
    assert.equal(calls[0].headers.authorization, 'Bearer made-up')
    assert.deepEqual([error.status, error.message], [401, "That isn't this machine's API token. Paste the right one in Settings."])
  }
})

await test('Hue is read with the token: it says which lamps are lit', async () => {
  setToken('made-up')
  const { calls } = await asked(200, getHue)
  assert.deepEqual([calls[0].url, calls[0].method, calls[0].headers.authorization], ['/api/hue', 'GET', 'Bearer made-up'])
})

await test('the token goes only where it is needed', async () => {
  const { calls } = await asked(200, getConfig)
  assert.equal(calls[0].headers.authorization, undefined)
  setToken('')
})

await test('a request nobody answers ends, and says so', async () => {
  const [fetched, limited] = [globalThis.fetch, AbortSignal.timeout]
  let end
  AbortSignal.timeout = () => {
    const c = new AbortController()
    end = () => c.abort(new DOMException('timed out', 'TimeoutError'))
    return c.signal
  }
  globalThis.fetch = (_, { signal } = {}) => new Promise((_, no) => signal?.addEventListener('abort', () => no(signal.reason)))
  try {
    const read = getConfig().then(() => null, (e) => e)
    end?.()
    const ended = await Promise.race([read, new Promise((done) => setTimeout(done, 50, 'still waiting'))])
    assert.equal(ended.message, "HashHeater didn't answer in time.")
  } finally {
    globalThis.fetch = fetched
    AbortSignal.timeout = limited
  }
})
