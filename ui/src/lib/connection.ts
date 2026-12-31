// Live data from the HashHeater core over WebSocket.
//
// Tries `ws(s)://<host>/api/ws`, again and again with backoff. When the core
// goes away or falls silent there are no numbers until it's back: old or
// made-up ones would look real. The demo shows only where no core has ever
// answered.

import { createDemo } from './demo'
import type { Settings } from './settings.svelte'
import type { Snapshot } from './types'

export interface ConnectionOptions {
  url?: string
  /** Show demo data where there is no core at all. */
  demo: boolean
  getSettings: () => Settings
  onSnapshot: (s: Snapshot | null) => void
  /** Whether snapshots come from a real core. */
  onLive: (live: boolean) => void
  /** The core came back in another version than this page was opened with. */
  onUpdated: () => void
}

/** The core sends about one snapshot a second. */
const SILENT_AFTER_MS = 15_000

function defaultUrl(): string {
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:'
  return `${proto}//${location.host}/api/ws`
}

export function connect({ url = defaultUrl(), demo, getSettings, onSnapshot, onLive, onUpdated }: ConnectionOptions): () => void {
  let ws: WebSocket | null = null
  let stopDemo: (() => void) | null = null
  let retry: ReturnType<typeof setTimeout> | undefined
  let backoff = 1000
  let live = false
  let answered = false
  let heard = 0
  let version: string | undefined

  const setLive = (now: boolean) => {
    if (live !== now) onLive((live = now))
  }
  const endDemo = () => {
    stopDemo?.()
    stopDemo = null
  }

  /** Lets go of the socket at once: closing a dead one can take minutes. */
  const drop = () => {
    if (!ws) return
    ws.onmessage = ws.onclose = ws.onerror = null
    ws.close()
    ws = null
  }

  const lost = () => {
    drop()
    if (live) onSnapshot(null)
    setLive(false)
    if (demo && !answered) stopDemo ??= createDemo(getSettings, onSnapshot)
    clearTimeout(retry)
    retry = setTimeout(open, backoff)
    backoff = Math.min(backoff * 2, 30_000)
  }

  const open = () => {
    try {
      ws = new WebSocket(url)
    } catch {
      lost()
      return
    }
    ws.onmessage = (ev) => {
      let snap: Snapshot
      try {
        snap = JSON.parse(ev.data)
      } catch {
        return // a malformed frame
      }
      endDemo()
      answered = true
      heard = Date.now()
      backoff = 1000
      onSnapshot(snap)
      setLive(true)
      if (version && snap.version && snap.version !== version) onUpdated()
      version = snap.version ?? version
    }
    ws.onclose = ws.onerror = lost
  }

  const watch = setInterval(() => {
    if (live && Date.now() - heard > SILENT_AFTER_MS) lost()
  }, 5000)
  open()

  return () => {
    clearInterval(watch)
    clearTimeout(retry)
    drop()
    endDemo()
  }
}
