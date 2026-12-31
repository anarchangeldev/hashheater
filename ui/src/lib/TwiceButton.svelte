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
  button { font: inherit; font-size: 0.85rem; color: var(--muted); background: none; border: 1px solid var(--line); padding: 6px 14px; border-radius: 999px; cursor: pointer; }
  button:hover:not(:disabled) { color: var(--text); }
  button:disabled { opacity: 0.4; cursor: default; }
  button.asked { color: var(--warn); border-color: var(--warn); }
</style>
