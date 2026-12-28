<script lang="ts">
  import { onMount } from 'svelte'
  import { checkUpdate, installUpdate, isDesktop, type UpdateInfo } from './desktop'

  let info = $state<UpdateInfo | null>(null)
  let dismissed = $state(false)
  let installing = $state(false)
  let error = $state('')

  onMount(async () => {
    if (!isDesktop()) return
    try {
      info = await checkUpdate()
    } catch {
      // offline, or no releases reachable — stay quiet here
    }
  })

  async function install() {
    installing = true
    error = ''
    try {
      await installUpdate() // the app restarts when done
    } catch (e) {
      error = String(e)
      installing = false
    }
  }
</script>

{#if info?.available && !dismissed}
  <div class="banner">
    <span>⬆ <b>HashHeater {info.version}</b> is available — you have {info.current}.</span>
    <button class="go" disabled={installing} onclick={install}>{installing ? 'Installing…' : 'Install and restart'}</button>
    <button class="later" disabled={installing} onclick={() => (dismissed = true)}>Later</button>
    {#if error}<span class="err">{error}</span>{/if}
  </div>
{/if}

<style>
  .banner { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; margin: 4px 0 12px; padding: 10px 14px; border: 1px solid var(--line); border-radius: 12px; background: var(--panel); font-size: 0.9rem; }
  button { font: inherit; border-radius: 999px; padding: 5px 14px; cursor: pointer; border: 1px solid var(--line); background: none; color: var(--muted); }
  button:disabled { opacity: 0.5; cursor: default; }
  .go { background: linear-gradient(180deg, var(--ember-2), var(--ember)); border: none; color: #1a0e08; font-weight: 600; }
  .err { color: var(--warn); }
</style>
