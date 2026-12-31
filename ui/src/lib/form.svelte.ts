// The one place that saves what the Room and Settings pages edit. Both show
// the same `settings`; only what was changed here is sent to the core.

import { ApiError, fromCore, getConfig, getToken, patchConfig, toCore, type CoreConfig } from './api'
import { edits, refill, same } from './merge'
import { DEFAULTS, saveSettings, settings, type Settings } from './settings.svelte'

type SaveState = 'idle' | 'saving' | 'saved' | 'local' | 'needs-token' | 'error'

const shown = () => $state.snapshot(settings) as Settings

class Form {
  /** The core's config as last read; `null` until then. */
  core = $state<CoreConfig | null>(null)
  state = $state<SaveState>('idle')
  error = $state('')
  /** Whether a core answers; the page sets it. */
  live = false

  /** The settings the page started from; only what differs from them is saved. */
  #loaded: Settings | null = null
  #lastEdit = 0
  /** Counts saves, so that a config read before one can't undo it. */
  #saves = 0
  #timer: ReturnType<typeof setTimeout> | undefined
  #flash: ReturnType<typeof setTimeout> | undefined

  /** Show the core's settings. A field that differs from `sent` was typed in since and stays. */
  #adopt(fresh: CoreConfig, sent: Settings | null) {
    const asSaved = (s: Settings) => fromCore(toCore(s, fresh))
    const now = asSaved(shown())
    const was = sent && asSaved(sent)
    this.core = fresh
    this.#loaded = fromCore(fresh)
    for (const k of Object.keys(this.#loaded) as (keyof Settings)[]) {
      if (was && !same(now[k], was[k])) continue
      // `now` fills in what this browser never knew (`pc`), so look at that too.
      if (settings[k] === null || !same(now[k], this.#loaded[k])) Object.assign(settings, { [k]: this.#loaded[k] })
    }
    saveSettings()
  }

  /** Read the core's settings. What was edited and not saved yet stays. */
  async load() {
    const saves = this.#saves
    try {
      const fresh = await getConfig()
      if (saves === this.#saves && !same(fresh, this.core)) this.#adopt(fresh, this.#loaded)
    } catch {
      // offline for a moment: keep what's shown
    }
  }

  /** Pick up changes made elsewhere (another window, the TUI, the API), unless someone is editing here right now. */
  refresh = () => {
    if (!this.live || !this.core || document.hidden || Date.now() - this.#lastEdit < 15000) return
    const el = document.activeElement
    if (el instanceof HTMLInputElement || el instanceof HTMLSelectElement || el instanceof HTMLTextAreaElement) return
    this.load()
  }

  /** Save a part of the config that isn't in `settings`, such as the weather. */
  async patch(change: unknown) {
    this.#adopt(await this.#send(change), this.#loaded)
  }

  async #send(change: unknown): Promise<CoreConfig> {
    this.#saves++
    try {
      return await patchConfig(change)
    } finally {
      this.#saves++
    }
  }

  async push() {
    if (!this.live || !this.core || !this.#loaded) {
      this.state = 'local'
      return
    }
    if (!getToken()) {
      this.state = 'needs-token'
      return
    }
    this.state = 'saving'
    try {
      // Only what was edited here: the core keeps the rest as it is now,
      // whatever another window or machine changed meanwhile.
      const sent = shown()
      const change = edits(toCore(this.#loaded, this.core), toCore(sent, this.core))
      if (change === undefined) {
        this.state = 'idle'
        return
      }
      this.#adopt(await this.#send(change), sent)
      this.state = 'saved'
      clearTimeout(this.#flash)
      this.#flash = setTimeout(() => (this.state = 'idle'), 1500)
    } catch (e) {
      this.#failed(e)
    }
  }

  #failed(e: unknown) {
    if (e instanceof ApiError && e.status === 401) {
      this.state = 'needs-token'
      return
    }
    this.state = 'error'
    this.error = e instanceof Error ? e.message : String(e)
    // A refused value goes back to the saved one, so it can't hold up the next edit.
    if (e instanceof ApiError && e.status === 422) Object.assign(settings, structuredClone(this.#loaded))
    saveSettings()
  }

  /** Something was edited: save it in a moment. */
  changed = (e?: Event) => {
    this.#lastEdit = Date.now()
    saveSettings()
    clearTimeout(this.#timer)
    // A number is saved once it is typed whole (Enter, or leaving the
    // field): "3" on the way to "3.6" would be a different room, and what
    // the room learned would start over.
    const number = e?.target instanceof HTMLInputElement && e.target.type === 'number' ? e.target : null
    if (number && e?.type === 'input') return
    // An emptied number is not a change: the saved value comes back, and
    // the other fields are saved as usual.
    if (number && number.value.trim() === '') {
      Object.assign(settings, refill(shown(), this.#loaded ?? DEFAULTS))
      saveSettings()
    }
    this.#timer = setTimeout(() => this.push(), 400)
  }

  /** Put these settings back to the defaults. */
  reset(keys: (keyof Settings)[]) {
    for (const k of keys) Object.assign(settings, { [k]: structuredClone(DEFAULTS[k]) })
    this.changed()
  }
}

export const form = new Form()
