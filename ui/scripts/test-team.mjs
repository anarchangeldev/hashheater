// Tests for src/lib/team.ts.
import assert from 'node:assert/strict'
import { load, test } from './testing.mjs'

const { choiceOf, teamFor } = await load('/src/lib/team.ts')
const { HASHHEATER_TEAM } = await load('/src/lib/api.ts')

await test('the three choices and their numbers', () => {
  assert.deepEqual([null, HASHHEATER_TEAM, 0, 1234].map(choiceOf), ['hashheater', 'hashheater', 'none', 'other'])
  assert.equal(teamFor('hashheater', 1234, 1234), null)
  assert.equal(teamFor('none', 1234, 1234), 0)
  assert.equal(teamFor('other', 1234, 0), 1234)
})

await test('another team waits for its number', () => {
  assert.equal(teamFor('other', null, 0), 0)
  assert.equal(teamFor('other', null, null), null)
})
