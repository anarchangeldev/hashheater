<script lang="ts">
  import { onMount } from 'svelte'
  import { isDesktop } from './desktop'
  import { check, install, update } from './update.svelte'

  /** The version answered with "Later"; the next one asks again. */
  let later = $state<string | null>(null)

  const EVERY_MS = 12 * 3600_000
  let looked = 0
  /** The app stays in the tray for weeks, so looking once at the start isn't enough. */
  async function look() {
    if (!isDesktop() || update.installing || Date.now() - looked < EVERY_MS) return
    looked = Date.now()
    try {
      await check()
    } catch {
      looked = 0 // offline, or no releases reachable: quiet here, and tried again next time
    }
  }
  onMount(() => {
    look()
    const t = setInterval(look, 3600_000)
    return () => clearInterval(t)
  })
</script>

<svelte:window onfocus={look} />

{#if update.info?.available && update.info.version !== later}
  <div class="banner">
    <span>⬆ <b>HashHeater {update.info.version}</b> is available — you have {update.info.current}.</span>
    <button class="go" disabled={update.installing} onclick={install}>{update.installing ? 'Installing…' : 'Install and restart'}</button>
    <button class="later" disabled={update.installing} onclick={() => (later = update.info?.version ?? null)}>Later</button>
    {#if update.error}<span class="err">{update.error}</span>{/if}
  </div>
{/if}

<style>
  .banner { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; margin: 4px 0 12px; padding: 10px 14px; border: 1px solid var(--line); border-radius: 12px; background: var(--panel); font-size: 0.9rem; }
  button { font: inherit; border-radius: 999px; padding: 5px 14px; cursor: pointer; border: 1px solid var(--line); background: none; color: var(--muted); }
  button:disabled { opacity: 0.5; cursor: default; }
  .go { background: linear-gradient(180deg, var(--ember-2), var(--ember)); border: none; color: #1a0e08; font-weight: 600; }
  .err { color: var(--warn); }
</style>
