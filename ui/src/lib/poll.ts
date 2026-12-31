// What the page asks for again and again.

import { untrack } from 'svelte'

/** Runs `ask` now and every `everyMs` while the page can be seen, and at once when it is seen again. Returns how to stop. */
export function poll(ask: () => unknown, everyMs: number): () => void {
  // Often started in an effect, which must not run again for what `ask` reads.
  const tick = () => {
    if (!document.hidden) untrack(ask)
  }
  tick()
  const timer = setInterval(tick, everyMs)
  document.addEventListener('visibilitychange', tick)

  return () => {
    clearInterval(timer)
    document.removeEventListener('visibilitychange', tick)
  }
}
