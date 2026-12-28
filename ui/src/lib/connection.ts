// Live data from the HashHeater core over WebSocket, with demo fallback.
//
// Tries `ws(s)://<host>/api/ws`. While it is unreachable, demo data is shown
// and reconnects are attempted with backoff. As soon as the core answers,
// real snapshots replace the demo.

import { createDemo } from './demo'
import type { Settings } from './settings.svelte'
import type { Snapshot } from './types'

export interface ConnectionOptions {
  url?: string
  getSettings: () => Settings
  onSnapshot: (s: Snapshot) => void
  /** true while snapshots come from a real core, false while on demo data. */
  onLive?: (live: boolean) => void
}

function defaultUrl(): string {
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:'
  return `${proto}//${location.host}/api/ws`
}

export function connect({ url = defaultUrl(), getSettings, onSnapshot, onLive }: ConnectionOptions): () => void {
  let ws: WebSocket | null = null
  let stopDemo: (() => void) | null = null
  let retry: ReturnType<typeof setTimeout> | null = null
  let backoff = 1000
  let closed = false

  const startDemo = () => {
    if (!stopDemo) {
      stopDemo = createDemo(getSettings, onSnapshot)
      onLive?.(false)
    }
  }
  const endDemo = () => {
    stopDemo?.()
    stopDemo = null
  }

  const open = () => {
    if (closed) return
    try {
      ws = new WebSocket(url)
    } catch {
      schedule()
      return
    }
    ws.onmessage = (ev) => {
      try {
        const snap = JSON.parse(ev.data) as Snapshot
        if (stopDemo) onLive?.(true)
        endDemo()
        backoff = 1000
        onSnapshot(snap)
      } catch {
        // ignore malformed frames
      }
    }
    ws.onclose = () => {
      ws = null
      startDemo()
      schedule()
    }
    ws.onerror = () => ws?.close()
  }

  const schedule = () => {
    if (closed || retry) return
    retry = setTimeout(() => {
      retry = null
      open()
    }, backoff)
    backoff = Math.min(backoff * 2, 30_000)
  }

  startDemo()
  open()

  return () => {
    closed = true
    if (retry) clearTimeout(retry)
    ws?.close()
    endDemo()
  }
}
