<script lang="ts">
  // The frame of a page that edits settings: saves by itself, says how that
  // went, and gives the page's cards one look.
  import { onMount, type Snippet } from 'svelte'
  import { form } from './form.svelte'
  import { DEFAULTS, settings, type Settings } from './settings.svelte'
  import { same } from './merge'

  let { live, cards, edits, children }: {
    live: boolean
    /** The cards to jump to; each has the element id `set-<id>`. */
    cards: { id: string; label: string }[]
    /** What "Reset to defaults" on this page puts back. */
    edits: (keyof Settings)[]
    children: Snippet
  } = $props()

  const isDefault = $derived(edits.every((k) => same($state.snapshot(settings[k]), DEFAULTS[k])))

  /** Asked once more: the room may be shared with the whole fleet. */
  let sure = $state(false)
  let unsure: ReturnType<typeof setTimeout> | undefined
  function reset() {
    if (sure) form.reset(edits)
    sure = !sure
    clearTimeout(unsure)
    unsure = setTimeout(() => (sure = false), 4000)
  }

  const jump = (id: string) => document.getElementById(`set-${id}`)?.scrollIntoView({ behavior: 'smooth', block: 'start' })
  /** #room/walls opens the page at that card. */
  const jumpToHash = () => {
    const id = location.hash.split('/')[1]
    if (id) setTimeout(() => jump(id), 50)
  }

  $effect(() => {
    form.live = live
    if (live) form.load()
  })
  onMount(() => {
    jumpToHash()
    const every = setInterval(form.refresh, 10000)
    return () => clearInterval(every)
  })
</script>

<svelte:window onfocus={form.refresh} onhashchange={jumpToHash} />

<div class="settings-form" oninput={form.changed} onchange={form.changed}>
  <nav class="jump" aria-label="Sections of this page">
    {#each cards as c (c.id)}
      <button onclick={() => jump(c.id)}>{c.label}</button>
    {/each}
  </nav>

  {@render children()}

  <footer>
    <!-- Pinned to the window: the page is long, and a save that failed must be seen where the person is. -->
    <span class={['status', form.state]} role="status">
      {#if form.state === 'saving'}Saving…
      {:else if form.state === 'saved'}Saved ✓
      {:else if form.state === 'local'}Saved in this browser (no HashHeater core running)
      {:else if form.state === 'needs-token'}Not saved to HashHeater — <a href="#settings/token">add the API token</a>
      {:else if form.state === 'error'}Not saved: {form.error}
      {/if}
    </span>
    <button onclick={reset} disabled={isDefault}>{sure ? 'Click again to reset' : 'Reset this page to defaults'}</button>
  </footer>
</div>

<style>
  .settings-form { display: grid; grid-template-columns: minmax(0, 1fr); gap: 16px; max-width: 760px; padding-top: 16px; }
  .jump { position: sticky; top: 0; z-index: 2; display: flex; gap: 4px; flex-wrap: wrap; padding: 8px 0; background: var(--bg, #120c09); }
  .settings-form .jump button { font-size: 0.8rem; padding: 3px 11px; }
  footer { display: flex; align-items: center; justify-content: flex-end; gap: 16px; min-height: 32px; }
  .status { font-size: 0.9rem; }
  .status:not(.idle) { position: fixed; right: 20px; bottom: 20px; z-index: 10; padding: 8px 14px; border-radius: 10px; background: var(--panel-2); border: 1px solid var(--line); }
  .status.needs-token, .status.error { border-color: var(--warn); color: var(--warn); }
  .status.saved { color: var(--ok); }
  .status.saving, .status.local { color: var(--muted); }

  /* What is inside the cards. `:where` keeps these weak: a component's own style wins. */
  :global {
    :where(.settings-form) section[id] { scroll-margin-top: 52px; }
    :where(.settings-form) :where(.row) { display: flex; flex-wrap: wrap; gap: 16px; align-items: flex-end; }
    :where(.settings-form) :where(.row + .row, p + .row) { margin-top: 12px; }
    :where(.settings-form) :where(label) { display: flex; flex-direction: column; gap: 6px; font-size: 0.85rem; color: var(--muted); min-width: 150px; max-width: 100%; }
    :where(.settings-form) :where(label span) { display: flex; align-items: center; gap: 6px; color: var(--muted); }
    :where(.settings-form) :where(label.inline-check) { flex-direction: row; align-items: center; gap: 8px; margin: 8px 0; color: var(--text); }
    :where(.settings-form) :where(input, select) { font: inherit; color: var(--text); background: var(--panel-2); border: 1px solid var(--line); border-radius: 10px; padding: 8px 10px; width: 120px; max-width: 100%; }
    :where(.settings-form) :where(select) { width: 260px; }
    :where(.settings-form) :where(input[type='checkbox']) { width: auto; padding: 0; }
    :where(.settings-form) :where(input, select):focus { outline: 2px solid var(--ember); outline-offset: 1px; }
    :where(.settings-form) :where(p) { margin: 10px 0 0; }
    :where(.settings-form) :where(h4) { margin: 16px 0 4px; font-size: 0.9rem; font-weight: 600; color: var(--muted); }
    :where(.settings-form) :where(.small) { font-size: 0.8rem; }
    :where(.settings-form) :where(.warn) { color: var(--warn); }
    :where(.settings-form) :where(a) { color: var(--ember-2); }
    :where(.settings-form) :where(button) { font: inherit; color: var(--muted); background: none; border: 1px solid var(--line); padding: 6px 14px; border-radius: 999px; cursor: pointer; }
    :where(.settings-form) :where(button:hover:not(:disabled)) { color: var(--text); }
    :where(.settings-form) :where(button:disabled) { opacity: 0.4; cursor: default; }
    :where(.settings-form) :where(button.linkish) { background: none; border: none; padding: 0; color: var(--ember-2); text-decoration: underline; }
  }
</style>
