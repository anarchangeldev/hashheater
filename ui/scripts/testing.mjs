// Runs every test-*.mjs here, without extra dependencies: `npm test`. The
// code under test goes through the project's own Vite, runes included.
import fs from 'node:fs'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { createServer } from 'vite'

const here = new URL('.', import.meta.url)
const vite = await createServer({ root: fileURLToPath(new URL('..', here)), server: { middlewareMode: true, ws: false, watch: null }, appType: 'custom', logLevel: 'error', optimizeDeps: { noDiscovery: true } })

/** A module of the page, by its path from ui/. */
export const load = (path) => vite.ssrLoadModule(path)

let passed = 0
export async function test(name, run) {
  await run()
  passed++
  console.log(`ok - ${name}`)
}

/** Every test file, one after another; the first failure stops the run. */
async function runAll() {
  const files = fs.readdirSync(here).filter((f) => /^test-.*\.mjs$/.test(f))
  for (const f of files) await import(new URL(f, here).href)
  console.log(`${passed} tests passed`)
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  // Not awaited: the test files import this one and wait for it to finish.
  runAll()
    .catch((e) => {
      console.error(e)
      process.exitCode = 1
    })
    .finally(() => vite.close())
}
