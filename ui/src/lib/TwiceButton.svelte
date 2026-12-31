<script lang="ts">
  // A button for what is hard to take back: does it on the second click.
  // (The browser's own confirm() does nothing in the desktop app on a Mac.)
  import { onDestroy } from 'svelte'

  let { label, sure, disabled = false, onsure }: {
    label: string
    /** What the button says while it waits for the second click. */
    sure: string
    disabled?: boolean
    onsure: () => void
  } = $props()

  let asked = $state(false)
  let forget: ReturnType<typeof setTimeout> | undefined
  function click(e: MouseEvent) {
    if (e.detail > 1) return // a double click is one click, not two
    clearTimeout(forget)
    asked = !asked
    if (asked) forget = setTimeout(() => (asked = false), 4000)
    else onsure()
  }
  onDestroy(() => clearTimeout(forget))
</script>

<button class={{ asked }} {disabled} onclick={click}>{asked ? sure : label}</button>

<style>
  button { font-size: 0.85rem; }
  .asked { border-color: var(--warn); }
  .asked:not(:hover) { color: var(--warn); }
</style>
