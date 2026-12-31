<script lang="ts">
  import { onMount } from 'svelte'
  import { checkUpdate, installUpdate, isDesktop, type UpdateInfo } from './desktop'

  let info = $state<UpdateInfo | null>(null)
  /** The version answered with "Later"; the next one asks again. */
  let later = $state<string | null>(null)
  let installing = $state(false)
  let error = $state('')

  const EVERY_MS = 12 * 3600_000
  let looked = 0
  /** The app stays in the tray for weeks, so looking once at the start isn't enough. */
  async function look() {
    if (!isDesktop() || installing || Date.now() - looked < EVERY_MS) return
    looked = Date.now()
    try {
      info = await checkUpdate()
    } catch {
      looked = 0 // offline, or no releases reachable: quiet here, and tried again next time
    }
  }
  onMount(() => {
    look()
    const t = setInterval(look, 3600_000)
    return () => clearInterval(t)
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

<svelte:window onfocus={look} />

{#if info?.available && info.version !== later}
  <div class="banner">
    <span>⬆ <b>HashHeater {info.version}</b> is available — you have {info.current}.</span>
    <button class="go" disabled={installing} onclick={install}>{installing ? 'Installing…' : 'Install and restart'}</button>
    <button class="later" disabled={installing} onclick={() => (later = info?.version ?? null)}>Later</button>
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
