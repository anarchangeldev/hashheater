// What a page says about the last thing done there.

import { why } from './api'

export class Note {
  said = $state<{ ok: boolean; text: string } | null>(null)
  #timer: ReturnType<typeof setTimeout> | undefined

  /** It worked. `forMs`: how long to say so (until the next thing if left out). */
  done(text: string, forMs?: number) {
    this.#say({ ok: true, text })
    if (forMs) this.#timer = setTimeout(() => (this.said = null), forMs)
  }

  failed(e: unknown) {
    this.#say({ ok: false, text: why(e) })
  }

  clear() {
    this.#say(null)
  }

  #say(what: { ok: boolean; text: string } | null) {
    clearTimeout(this.#timer)
    this.said = what
  }
}
