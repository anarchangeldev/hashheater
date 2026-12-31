// Tests for src/lib/form.svelte.ts, against a made-up core.
import assert from 'node:assert/strict'
import { mock } from 'node:test'
import { load, test } from './testing.mjs'

const stored = new Map([['hashheater.token', 'made-up']])
globalThis.localStorage = {
  getItem: (k) => stored.get(k) ?? null,
  setItem: (k, v) => stored.set(k, String(v)),
  removeItem: (k) => stored.delete(k),
}
globalThis.window ??= {}
globalThis.document = { hidden: false, activeElement: null, addEventListener() {}, removeEventListener() {} }

const { form } = await load('/src/lib/form.svelte.ts')
const { settings } = await load('/src/lib/settings.svelte.ts')

const isObject = (v) => typeof v === 'object' && v !== null && !Array.isArray(v)
const merged = (a, b) => (isObject(a) && isObject(b) ? Object.fromEntries([...new Set([...Object.keys(a), ...Object.keys(b)])].map((k) => [k, k in b ? merged(a[k], b[k]) : a[k]])) : b)

/** What the core holds, and what the page sent it. */
let core
let sent = []
let refuse = null
let broken = false
/** Runs after the core has made its answer, before the page gets it. */
let meanwhile = async () => {}
globalThis.fetch = async (url, { method = 'GET', body } = {}) => {
  assert.ok(String(url).endsWith('/api/config'), String(url))
  if (broken) return new Response('the disk is full', { status: 500 })
  if (method === 'PATCH') {
    const refused = typeof refuse === 'function' ? refuse(JSON.parse(body)) : refuse
    if (refused) {
      const during = meanwhile
      meanwhile = async () => {}
      await during()
      return new Response('refused', { status: refused })
    }
    sent.push(JSON.parse(body))
    core = merged(core, JSON.parse(body))
  }
  const answer = JSON.stringify(core)
  const during = meanwhile
  meanwhile = async () => {}
  await during()
  return new Response(answer, { status: 200 })
}

core = {
  room: { name: 'Office', away: false, geometry: { width_m: 4, length_m: 5, height_m: 3 }, insulation: 'average', construction: 'medium', base_c: 20, target_c: 21, boundaries: [], surroundings: { outdoor_c: 5, unheated_c: 10, heated_c: 20, air_changes_per_h: 0.5 }, space_heater_w: 2000 },
  heat: { psu_efficiency: 0.9, rest_of_system_w: 8, case_airflow_cfm: 20 },
  electricity: { price_per_kwh: 5, currency: 'CZK' },
  room_sensor: { sensor_id: null },
  weather: { enabled: false, label: '', latitude: 0, longitude: 0 },
}

await test('nothing can be edited before the settings are there, except in the demo', async () => {
  assert.equal(form.ready, false)
  form.follow(false, true)
  assert.equal(form.ready, true)
  form.follow(false)
  assert.equal(form.ready, false)
})

await test('a first read that fails is told and tried again', async () => {
  mock.timers.enable({ apis: ['setTimeout', 'setInterval'] })
  const answered = () => new Promise((done) => setImmediate(done))
  try {
    broken = true
    form.follow(true)
    await answered()
    assert.equal(form.core, null)
    assert.equal(form.loadError, 'the disk is full')
    await form.push()
    assert.equal(form.state, 'error', 'a core runs, so this is not "saved in this browser"')

    broken = false
    mock.timers.tick(5000)
    await answered()
    assert.equal(form.core?.room.name, 'Office')
    assert.equal(form.loadError, '')
    assert.equal(form.ready, true)
    form.follow(false)
  } finally {
    mock.timers.reset()
  }
  form.live = true
})

await test('the page shows what the core holds', () => {
  assert.equal(settings.room_name, 'Office')
  assert.equal(settings.target_c, 21)
  assert.deepEqual(settings.pc, core.heat, 'also in a browser that never saw this machine')
})

await test('what is typed in a field that is never left is saved when the page goes away', async () => {
  settings.target_c = 22 // typed, but no `change` yet
  settings.space_heater_w = null // and one just emptied
  await form.flush()
  assert.deepEqual(sent, [{ room: { target_c: 22 } }])
  assert.equal(settings.space_heater_w, 2000)
  await form.flush()
  assert.equal(sent.length, 1, 'nothing new, nothing sent')
  sent = []
})

await test('only what was edited is sent', async () => {
  settings.target_c = 23
  await form.push()
  assert.deepEqual(sent, [{ room: { target_c: 23 } }])
  assert.equal(form.state, 'saved')
})

await test('nothing edited sends nothing', async () => {
  sent = []
  await form.push()
  assert.deepEqual(sent, [])
})

await test('a config read before a save does not undo it', async () => {
  core.electricity.price_per_kwh = 6
  meanwhile = async () => {
    settings.target_c = 24
    await form.push()
  }
  await form.load()
  assert.equal(settings.target_c, 24)
  assert.equal(core.room.target_c, 24)
})

await test('an edit not saved yet stays when others change something', async () => {
  settings.target_c = 19
  core.electricity.price_per_kwh = 7
  await form.load()
  assert.equal(settings.target_c, 19)
  assert.equal(settings.price_per_kwh, 7)
  await form.push()
  assert.equal(core.room.target_c, 19)
  assert.equal(core.electricity.price_per_kwh, 7)
})

await test('what is typed while a save is on its way stays', async () => {
  settings.target_c = 20
  meanwhile = async () => {
    settings.room_name = 'Study'
  }
  await form.push()
  assert.equal(settings.room_name, 'Study')
  await form.push()
  assert.equal(core.room.name, 'Study')
})

await test('saving the weather shows what others changed and keeps an edit', async () => {
  core.room.base_c = 18
  settings.target_c = 22
  await form.patch({ weather: { enabled: true, label: 'Testville', latitude: 1, longitude: 2 } })
  assert.equal(form.core.weather.enabled, true)
  assert.equal(settings.base_c, 18)
  assert.equal(settings.target_c, 22)
  await form.push()
})

await test('a refused value goes back to the saved one', async () => {
  refuse = 422
  settings.target_c = 999
  await form.push()
  assert.equal(form.state, 'error')
  assert.equal(settings.target_c, 22)
  refuse = null
})

await test('a refused value takes no other edit back with it', async () => {
  core.room.boundaries = [{ name: 'a', u_value: 1 }, { name: 'b', u_value: 1 }]
  await form.load()
  refuse = 422
  settings.room = { ...settings.room, width_m: 999 }
  settings.boundaries = [{ name: 'a', u_value: 999 }, settings.boundaries[1]]
  meanwhile = async () => {
    settings.room = { ...settings.room, length_m: 6 }
    settings.boundaries = [settings.boundaries[0], { name: 'b', u_value: 2 }]
    settings.room_name = 'Den'
  }
  await form.push()
  refuse = null
  assert.equal(form.error, 'refused')
  assert.deepEqual([settings.room.width_m, settings.boundaries[0].u_value], [4, 1])
  await form.push()
  assert.deepEqual([core.room.name, core.room.geometry.length_m, core.room.boundaries[1].u_value], ['Den', 6, 2])
})

await test('an edit saved while an earlier one is being refused is not refused with it', async () => {
  refuse = (change) => (change.electricity ? 422 : null)
  settings.currency = 'CZ'
  let second
  meanwhile = async () => {
    settings.target_c = 18
    second = form.push()
  }
  await form.push()
  await second
  refuse = null
  assert.equal(settings.currency, 'CZK')
  assert.equal(core.room.target_c, 18)
  assert.equal(settings.target_c, 18)
})

await test('an edit keeps what others changed right next to it', async () => {
  settings.room = { ...settings.room, width_m: 5 }
  core.room.geometry.height_m = 2.5
  await form.load()
  await form.push()
  assert.deepEqual(core.room.geometry, { width_m: 5, length_m: 6, height_m: 2.5 })
})

await test('without a token the edit waits for one', async () => {
  stored.delete('hashheater.token')
  settings.target_c = 20
  await form.push()
  assert.equal(form.state, 'needs-token')
  stored.set('hashheater.token', 'made-up')
  await form.push()
  assert.equal(core.room.target_c, 20)
})

await test('a failure right after a success stays on the page', async () => {
  settings.target_c = 21
  await form.push()
  assert.equal(form.state, 'saved')
  refuse = 500
  settings.target_c = 23
  await form.push()
  await new Promise((done) => setTimeout(done, 1700))
  assert.equal(form.state, 'error')
  refuse = null
})

await test('an edit made while the core restarts is saved once it is back', async () => {
  refuse = null
  form.follow(true)
  await form.push()
  form.follow(false)
  settings.target_c = 24
  await form.push()
  assert.equal(form.state, 'local')
  assert.notEqual(core.room.target_c, 24)

  form.follow(true)
  await new Promise((done) => setTimeout(done, 50))
  form.follow(false)
  assert.equal(core.room.target_c, 24)
  assert.equal(form.state, 'saved')
})
