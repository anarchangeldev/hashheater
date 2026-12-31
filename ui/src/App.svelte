<script lang="ts">
  import { onDestroy } from 'svelte'
  import DevicesView from './lib/DevicesView.svelte'
  import FleetView from './lib/FleetView.svelte'
  import HeaterView from './lib/HeaterView.svelte'
  import WorkloadView from './lib/WorkloadView.svelte'
  import RoomView from './lib/RoomView.svelte'
  import SettingsView from './lib/SettingsView.svelte'
  import StartWithComputer from './lib/StartWithComputer.svelte'
  import UpdateBanner from './lib/UpdateBanner.svelte'
  import { why } from './lib/api'
  import { isDesktop, startCore } from './lib/desktop'
  import { connect } from './lib/connection'
  import { form } from './lib/form.svelte'
  import { settings } from './lib/settings.svelte'
  import type { Snapshot } from './lib/types'

  type Tab = 'heater' | 'room' | 'fleet' | 'workload' | 'devices' | 'settings'
  const TABS: { id: Tab; label: string; ready: boolean }[] = [
    { id: 'heater', label: 'Heater', ready: true },
    { id: 'room', label: 'Room', ready: true },
    { id: 'fleet', label: 'Fleet', ready: true },
    { id: 'workload', label: 'Workload', ready: true },
    { id: 'devices', label: 'Devices', ready: true },
    { id: 'settings', label: 'Settings', ready: true },
  ]

  const fromHash = (): Tab => {
    const h = location.hash.slice(1).split('/')[0] as Tab
    return TABS.some((t) => t.id === h && t.ready) ? h : 'heater'
  }
  let tab = $state<Tab>(fromHash())
  function onHash() {
    if (tab === fromHash()) return
    tab = fromHash()
    window.scrollTo(0, 0)
  }

  let snap = $state<Snapshot | null>(null)
  let live = $state(false)
  $effect(() => {
    document.title = live && snap?.demo ? 'HashHeater — simulated' : 'HashHeater'
  })
  const version = $derived(snap && !live ? 'demo' : (snap?.version ?? ''))
  let starting = $state(false)
  let startError = $state('')
  async function start() {
    starting = true
    startError = ''
    try {
      await startCore()
      setTimeout(() => (starting = false), 4000)
    } catch (e) {
      startError = why(e)
      starting = false
    }
  }
  /** A page left open in a browser is still the old version's. */
  const reload = () => !isDesktop() && location.reload()
  const stop = connect({ demo: !isDesktop(), getSettings: () => settings, onSnapshot: (s) => (snap = s), onLive: (l) => (live = l), onUpdated: reload })
  onDestroy(stop)
  $effect(() => form.follow(live))
</script>

<svelte:document onvisibilitychange={() => document.hidden && form.flush()} />
<svelte:window onhashchange={onHash} onpagehide={form.flush} />

<main>
  <header>
    <div class="brand">🔥 <b>HashHeater</b></div>
    <nav>
      {#each TABS as t (t.id)}
        {#if t.ready}
          <a class={['tab', { active: tab === t.id }]} href="#{t.id}">{t.label}</a>
        {:else}
          <span class="tab soon" title="Coming soon">{t.label}</span>
        {/if}
      {/each}
    </nav>
    {#if !live && isDesktop()}<span class="pill">core not running</span><button class="start" disabled={starting} onclick={start}>{starting ? 'Starting…' : 'Start HashHeater'}</button>{#if startError}<span class="error" role="alert">{startError}</span>{/if}
    {:else if !live && snap}<span class="pill" title="No HashHeater core found — showing simulated data">demo data</span>
    {:else if !live}<span class="pill" title="HashHeater isn't answering; the page keeps trying">not connected</span>
    {:else if snap?.demo}<span class="pill" title="The core is running on simulated hardware (--sim)">simulated</span>{/if}
  </header>

  <UpdateBanner />
  <StartWithComputer ask />
  {#if live && !form.core && form.loadError}<p class="error" role="alert">HashHeater's settings couldn't be read: {form.loadError}. Trying again…</p>{/if}

  {#if !snap && (tab === 'heater' || tab === 'devices')}
    <p class="waiting">Waiting for HashHeater… The numbers appear by themselves once it answers.</p>
  {:else if tab === 'heater'}
    <HeaterView {snap} baseC={snap?.room.base_c ?? settings.base_c} {live} />
  {:else if tab === 'workload'}
    <WorkloadView {snap} {live} />
  {:else if tab === 'devices'}
    <DevicesView {snap} />
  {:else if tab === 'fleet'}
    <FleetView {live} />
  {:else if tab === 'room'}
    <RoomView {live} {snap} />
  {:else if tab === 'settings'}
    <SettingsView {live} {version} />
  {/if}

  <footer class="ver">HashHeater {version}</footer>
</main>

<style>
  main { max-width: 1100px; margin: 0 auto; padding: 24px; }
  header { display: flex; align-items: center; gap: 24px; margin-bottom: 8px; flex-wrap: wrap; }
  .brand { font-size: 1.2rem; }
  nav { display: flex; gap: 4px; flex-wrap: wrap; }
  .tab { color: var(--muted); padding: 6px 14px; border-radius: 999px; border: 1px solid transparent; text-decoration: none; }
  .tab:hover { color: var(--text); }
  .tab.active { color: var(--text); border-color: var(--line); background: var(--panel); }
  .tab.soon { opacity: 0.45; cursor: default; }
  .tab.soon:hover { color: var(--muted); }
  .ver { margin-top: 32px; text-align: center; font-size: 0.75rem; color: var(--line); }
  .waiting { padding: 32px 8px; color: var(--muted); }
  .start { font: inherit; font-size: 0.8rem; border: none; border-radius: 999px; padding: 4px 12px; cursor: pointer; background: linear-gradient(180deg, var(--ember-2), var(--ember)); color: #1a0e08; font-weight: 600; }
  .start:disabled { opacity: 0.6; }
  .error { font-size: 0.8rem; color: var(--warn); }
  .pill { margin-left: auto; font-size: 0.75rem; color: var(--warn); border: 1px solid #5a4a1f; padding: 3px 10px; border-radius: 999px; cursor: help; }
</style>
