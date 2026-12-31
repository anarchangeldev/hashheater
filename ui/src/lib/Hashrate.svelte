<script lang="ts">
  // A hashrate, typed in the unit chosen next to it. The unit is remembered:
  // it may be picked before there is a number.
  import { UNITS } from './mining-presets'

  let { hs = $bindable() }: { hs: number | null } = $props()

  const fitting = (h: number | null) => (h == null ? 1e6 : ([...UNITS].reverse().find(([, f]) => h >= f) ?? UNITS[0])[1])
  // svelte-ignore state_referenced_locally
  let unit = $state(fitting(hs))
  const shown = $derived(hs == null ? null : Number((hs / unit).toPrecision(6)))
  function set(v: number | null) {
    hs = v != null && Number.isFinite(v) && v > 0 ? v * unit : null
  }
  function pickUnit(u: number) {
    const v = shown
    unit = u
    set(v)
  }
</script>

<input type="number" min="0" step="any" value={shown} onchange={(e) => set(e.currentTarget.valueAsNumber)} />
<select value={unit} onchange={(e) => pickUnit(Number(e.currentTarget.value))}>
  {#each UNITS as [u, f] (u)}<option value={f}>{u}</option>{/each}
</select>

<style>
  /* As in MiningSetup, whose styles end at its own elements. */
  input, select { font: inherit; background: var(--panel-2); color: var(--text); border: 1px solid var(--line); border-radius: 8px; padding: 5px 9px; min-width: 0; }
  input { flex: 1; }
</style>
