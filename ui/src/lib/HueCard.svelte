<script lang="ts">
  // A Philips Hue bridge: lamps lit add a little heat and hint that somebody
  // is in; its thermometer can be the room sensor. This machine's alone.
  import { ApiError, findHue, forgetHue, getHue, pairHue, patchHue, why, type HueFound, type HueStatus } from './api'
  import { sameNamedRoom, seenLine } from './hue'
  import { poll } from './poll'
  import { settings } from './settings.svelte'
  import TwiceButton from './TwiceButton.svelte'

  let { live }: { live: boolean } = $props()

  let hue = $state<HueStatus | null>(null)
  /** Hue is set up on the machine itself, not from another one. */
  let elsewhere = $state(false)
  let msg = $state('')
  let address = $state('')
  let found = $state<HueFound[]>([])
  let busy = $state(false)
  /** The room picked in the list, until it is used. */
  let picked = $state<string | null>(null)

  async function load() {
    try {
      hue = await getHue()
      elsewhere = false
    } catch (e) {
      hue = null
      elsewhere = e instanceof ApiError && e.status === 403
      if (!elsewhere) msg = why(e)
    }
  }
  /** Do `what` (one at a time) and show its answer. */
  async function act(what: () => Promise<HueStatus | void>) {
    if (busy) return
    busy = true
    msg = ''
    try {
      const now = await what()
      if (now) hue = now
    } catch (e) {
      msg = why(e)
    } finally {
      busy = false
    }
  }
  const find = () =>
    act(async () => {
      found = await findHue()
      if (found.length === 1) address = found[0].address
      if (!found.length) msg = 'No bridge answered. Type its address (the Hue app shows it under Settings → Bridges).'
    })
  const pair = () => act(() => pairHue(address.trim()))
  const forget = () => act(forgetHue)

  // Not at mount: a page opened directly is there before the core answers.
  $effect(() => {
    if (live) return poll(load, 10_000)
  })

  /** The chosen room, else the Hue room named like this one. */
  const suggested = $derived(hue ? (hue.room_id ?? sameNamedRoom(hue.rooms, settings.room_name) ?? '') : '')
  const shown = $derived(picked ?? suggested)
</script>

<!-- Its own route saves it: changes here are not the settings page's. -->
<section class="card" id="set-hue" onchange={(e) => e.stopPropagation()}>
  <h3>💡 Philips Hue</h3>
  <p class="muted small">Lamps lit in the room add their heat and hint that somebody is in (on this machine only; other machines never see any of it). The bridge's thermometer can be the room sensor above. Only the bridge on your home network is asked, never Philips' cloud. Not tried on real Hue hardware.</p>
  {#if elsewhere}
    <p class="muted small">Hue is set up on the machine itself.</p>
  {:else if hue && !hue.paired}
    <div class="row">
      <label>Bridge address <span><input placeholder="e.g. 192.168.1.20" bind:value={address} onkeydown={(e) => e.key === 'Enter' && address.trim() && pair()} /> <button class="ghost" onclick={find} disabled={busy}>Find bridge</button></span></label>
    </div>
    {#if found.length > 1}
      <ul>
        {#each found as b (b.address)}
          <li><button class="linkish" onclick={() => (address = b.address)}>{b.address}{b.bridge_id ? ` (${b.bridge_id})` : ''}</button></li>
        {/each}
      </ul>
    {/if}
    <p class="small">Press the button on the bridge, then pair. <button onclick={pair} disabled={busy || !address.trim()}>Pair</button></p>
  {:else if hue}
    <p class="small">Paired with the bridge at {hue.address}{hue.bridge_id ? ` (${hue.bridge_id})` : ''}. {#if hue.enabled}{seenLine(hue.seen)}{:else}Off.{/if}</p>
    <div class="row">
      <label>Hue room
        <select value={shown} onchange={(e) => (picked = e.currentTarget.value)}>
          <option value="" disabled>{hue.rooms.length ? 'Choose the room' : 'Reading the rooms…'}</option>
          {#each hue.rooms as r (r.id)}
            <option value={r.id}>{r.name || r.id}</option>
          {/each}
        </select>
      </label>
      {#if shown && shown !== hue.room_id}
        <button onclick={() => act(async () => { const now = await patchHue({ room_id: shown }); picked = null; return now })} disabled={busy}>Use this room</button>
      {/if}
      <label>One lamp at full <span><input type="number" step="0.5" min="0" max="100" value={hue.lamp_w} onchange={(e) => act(() => patchHue({ lamp_w: e.currentTarget.valueAsNumber }))} /> W</span></label>
    </div>
    <label class="inline-check"><input type="checkbox" checked={hue.enabled} disabled={busy} onchange={(e) => act(() => patchHue({ enabled: e.currentTarget.checked }))} /> Use the bridge</label>
    <p class="small"><TwiceButton label="Forget the bridge" sure="Click again to forget it" disabled={busy} onsure={forget} /></p>
  {/if}
  {#if hue?.error}<p class="warn small" role="alert">{hue.error}</p>{/if}
  {#if msg}<p class="warn small" role="alert">{msg}</p>{/if}
</section>

<style>
  ul { margin: 8px 0 0; padding-left: 18px; }
</style>
