// The one place that reads and saves the core's config. The Room and Settings
// pages edit the same `settings`; only what was changed here is sent.

import { untrack } from 'svelte'
import { ApiError, fromCore, getConfig, patchConfig, toCore, why, type CoreConfig } from './api'
import { edits, rebase, refill, same } from './merge'
import { poll } from './poll'
import { DEFAULTS, saveSettings, settings, type Settings } from './settings.svelte'

type SaveState = 'idle' | 'saving' | 'saved' | 'local' | 'needs-token' | 'error'

const shown = () => $state.snapshot(settings) as Settings

class Form {
  /** The core's config as last read; `null` until then. */
  core = $state<CoreConfig | null>(null)
  state = $state<SaveState>('idle')
  error = $state('')
  /** Why the config can't be read; empty once it was. */
  loadError = $state('')
  /** Whether a core answers; see `follow`. */
  live = false
  /** There is no core at all, only the demo. */
  #demo = $state(false)
  /** Edits made before the core's settings are here would be lost when they come. */
  ready = $derived(this.core !== null || this.#demo)

  /** The settings the page started from; only what differs from them is saved. */
  #loaded: Settings | null = null
  #lastEdit = 0
  /** Counts saves, so that a config read before one can't undo it. */
  #saves = 0
  #stop: (() => void) | undefined
  #pushes = Promise.resolve()
  #timer: ReturnType<typeof setTimeout> | undefined
  #flash: ReturnType<typeof setTimeout> | undefined

  /** Show the core's settings. A field that differs from `sent` was typed in since and stays. */
  #adopt(fresh: CoreConfig, sent: Settings | null) {
    const asSaved = (s: Settings) => fromCore(toCore(s, fresh))
    const now = asSaved(shown())
    this.core = fresh
    this.#loaded = fromCore(fresh)
    const next = rebase(now, asSaved(sent ?? shown()), fromCore(fresh))
    for (const k of Object.keys(next) as (keyof Settings)[]) {
      // `now` fills in what this browser never knew (`pc`), so look at that too.
      if (settings[k] === null || !same(now[k], next[k])) Object.assign(settings, { [k]: next[k] })
    }
    saveSettings()
  }

  /** A core answers now, or doesn't: read its settings, and pick up changes made elsewhere (another window, the TUI, the API). */
  follow(live: boolean, demo = false) {
    this.live = live
    this.#demo = demo
    this.#stop?.()
    this.#stop = live ? poll(this.#refresh, 5000) : undefined
    // Edited while the core was away, for example restarting. The page
    // follows in an effect, which must not run again for what is read here.
    if (live && untrack(() => this.core && this.state === 'local')) untrack(this.push)
  }

  /** Read the core's settings. What was edited and not saved yet stays. */
  async load() {
    const saves = this.#saves
    try {
      const fresh = await getConfig()
      if (saves === this.#saves && !same(fresh, this.core)) this.#adopt(fresh, this.#loaded)
      this.loadError = ''
    } catch (e) {
      this.loadError = why(e)
    }
  }

  /** Not while someone is editing here, once there is something to edit. */
  #refresh = () => {
    if (this.core && (Date.now() - this.#lastEdit < 15000 || document.activeElement?.matches('input, select, textarea'))) return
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

  /** One save at a time: an edit is not refused together with an earlier one. */
  push = () => (this.#pushes = this.#pushes.then(() => this.#push()))

  async #push() {
    clearTimeout(this.#flash)
    if (!this.live) {
      this.state = 'local'
      return
    }
    if (!this.core || !this.#loaded) {
      this.state = 'error'
      this.error = "HashHeater's settings couldn't be read yet"
      return
    }
    this.state = 'saving'
    const sent = shown()
    try {
      // Only what was edited here: the core keeps the rest as it is now,
      // whatever another window or machine changed meanwhile.
      const change = edits(toCore(this.#loaded, this.core), toCore(sent, this.core))
      if (change === undefined) {
        this.state = 'idle'
        return
      }
      this.#adopt(await this.#send(change), sent)
      this.state = 'saved'
      this.#flash = setTimeout(() => (this.state = 'idle'), 1500)
    } catch (e) {
      this.#failed(e, sent)
    }
  }

  #failed(e: unknown, sent: Settings) {
    this.error = why(e)
    if (e instanceof ApiError && e.status === 401) {
      this.state = 'needs-token'
      return
    }
    this.state = 'error'
    // What was refused goes back to the saved value, so it can't hold up the next edit.
    if (e instanceof ApiError && e.status === 422) Object.assign(settings, rebase(shown(), sent, structuredClone(this.#loaded)))
    saveSettings()
  }

  /**
   * Something was edited: save it in a moment. For `change` (a choice, Enter,
   * leaving the field), not `input`: "3" on the way to "3.6" would be a
   * different room, and "CZ" on the way to "CZK" would be refused.
   */
  changed = (e?: Event) => {
    this.#lastEdit = Date.now()
    saveSettings()
    clearTimeout(this.#timer)
    // An emptied number is not a change: the saved value comes back, and
    // the other fields are saved as usual.
    if (e?.target instanceof HTMLInputElement && e.target.type === 'number' && e.target.value.trim() === '') this.#fillIn()
    this.#timer = setTimeout(() => this.push(), 400)
  }

  #fillIn() {
    Object.assign(settings, refill(shown(), this.#loaded ?? DEFAULTS))
    saveSettings()
  }

  /** The page goes away: save at once, also what is in a field nobody left. */
  flush = () => {
    if (!this.live || !this.core) return
    clearTimeout(this.#timer)
    this.#fillIn()
    return this.push()
  }

  /** Put these settings back to the defaults. */
  reset(keys: (keyof Settings)[]) {
    for (const k of keys) Object.assign(settings, { [k]: structuredClone(DEFAULTS[k]) })
    this.changed()
  }
}

export const form = new Form()
