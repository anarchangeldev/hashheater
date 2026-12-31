// Tests for the MQTT broker calls in src/lib/api.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

globalThis.window ??= {}

const { forgetMqtt, getMqtt, setMqtt, setToken } = await load('/src/lib/api.ts')
const { brokerChange } = await load('/src/lib/mqtt.ts')

/** What the page asked for, each answered with an empty object. */
async function asked(run) {
  const real = globalThis.fetch
  const calls = []
  globalThis.fetch = async (url, options) => {
    calls.push({ url, ...options })
    return new Response('{}', { status: 200 })
  }
  try {
    return { calls, error: await run().then(() => null, (e) => e) }
  } finally {
    globalThis.fetch = real
  }
}

const broker = { enabled: true, host: '192.168.1.5', port: 1883, user: 'heater' }

await test('where the broker is is not even asked without the token', async () => {
  setToken('')
  for (const run of [getMqtt, () => setMqtt(broker), forgetMqtt]) {
    const { calls, error } = await asked(run)
    assert.deepEqual(calls, [])
    assert.equal(error.status, 401)
  }
})

await test('reading, setting and forgetting the broker all carry the token', async () => {
  setToken('made-up')
  const { calls } = await asked(async () => {
    await getMqtt()
    await setMqtt(broker)
    await forgetMqtt()
  })
  assert.deepEqual(calls.map((c) => [c.method, c.url, c.headers.authorization]), [
    ['GET', '/api/mqtt', 'Bearer made-up'],
    ['PUT', '/api/mqtt', 'Bearer made-up'],
    ['DELETE', '/api/mqtt', 'Bearer made-up'],
  ])
  assert.deepEqual(JSON.parse(calls[1].body), broker, 'a password that was not typed is not sent')
  setToken('')
})

await test('a password that was not touched is kept, one emptied on purpose is cleared', () => {
  const form = { host: ' 192.168.1.5 ', port: 1883, user: ' heater ', password: '', passwordTouched: false }
  assert.deepEqual(brokerChange(form, true), broker, 'not touched: not sent, so the saved one stays')
  assert.deepEqual(brokerChange({ ...form, passwordTouched: true }, true), { ...broker, password: '' }, 'emptied: sent empty')
  assert.deepEqual(brokerChange({ ...form, password: 'made-up', passwordTouched: true }, false), { ...broker, enabled: false, password: 'made-up' })
})
