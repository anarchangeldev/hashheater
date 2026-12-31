<script lang="ts" module>
  import { read, write } from './stored'

  const ANSWERED_KEY = 'hashheater.autostart.answered'

  /** One truth for the question and the switch, which can both be on screen.
   *  `on` is `null` when not known, or when this copy can't start with the computer. */
  const autostart = $state({ on: null as boolean | null, answered: read(ANSWERED_KEY) === '1' })

  function answer() {
    autostart.answered = true
    write(ANSWERED_KEY, '1')
  }
</script>

<script lang="ts">
  // Start with the computer: asked once on the first run, off until the
  // person says yes, and a switch in Settings. Desktop app only.
  import { onMount } from 'svelte'
  import { getAutostart, isDesktop, setAutostart } from './desktop'

  let { ask = false }: { ask?: boolean } = $props()

  let error = $state('')

  onMount(async () => {
    if (!isDesktop()) return
    autostart.on = await getAutostart().catch(() => null)
  })

  async function set(want: boolean) {
    error = ''
    try {
      autostart.on = await setAutostart(want)
      answer()
    } catch (e) {
      error = `Couldn't change it: ${e}`
    }
  }

  /** The switch shows what is true, also when changing it failed. */
  async function flip(box: HTMLInputElement) {
    await set(box.checked)
    box.checked = autostart.on === true
  }
</script>

{#if autostart.on != null}
  {#if !ask}
    <label class="switch"><input type="checkbox" checked={autostart.on} onchange={(e) => flip(e.currentTarget)} /> Start HashHeater with the computer</label>
    <p class="muted small">It starts quietly in the tray (the menu bar on a Mac). Heating stays off, unless you chose to resume the last mode.</p>
  {:else if !autostart.on && !autostart.answered}
    <div class="ask">
      <span>Start HashHeater with the computer? It keeps track of the room from the tray; heating stays off, unless you chose to resume the last mode.</span>
      <button class="yes" onclick={() => set(true)}>Yes</button>
      <button onclick={answer}>No, thanks</button>
    </div>
  {/if}
  {#if error}<p class="muted small" role="alert">{error}</p>{/if}
{/if}

<style>
  .switch { display: flex; align-items: center; gap: 8px; margin-top: 12px; }
  .small { font-size: 0.8rem; }
  .ask { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; margin: 12px 0; padding: 12px 16px; border: 1px solid var(--line); border-radius: 12px; background: var(--panel); }
  .ask span { flex: 1 1 260px; }
  button { font: inherit; font-size: 0.85rem; padding: 5px 14px; border-radius: 999px; border: 1px solid var(--line); background: transparent; color: var(--text); cursor: pointer; }
  .yes { border: none; font-weight: 600; color: #1a0e08; background: linear-gradient(180deg, var(--ember-2), var(--ember)); }
</style>
