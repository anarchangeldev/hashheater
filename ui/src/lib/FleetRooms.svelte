<script lang="ts">
  // The fleet's rooms: who is in which, whose temperature counts, and
  // moving this machine into another room.
  import { onMount } from 'svelte'
  import { addRoom, ApiError, deleteRoom, forgetMachine, getRooms, moveToRoom, setMain, type CatalogueRoom } from './api'
  import TwiceButton from './TwiceButton.svelte'

  let rooms = $state<CatalogueRoom[]>([])
  let linked = $state<string[]>([])
  let msg = $state('')
  let newName = $state('')
  async function refresh() {
    try {
      const c = await getRooms()
      rooms = c.rooms
      linked = c.linked
    } catch {
      // try again on the next round
    }
  }
  onMount(() => {
    refresh()
    const t = setInterval(refresh, 3000)
    return () => clearInterval(t)
  })
  async function act(f: () => Promise<void>) {
    msg = ''
    try {
      await f()
    } catch (e) {
      msg = e instanceof ApiError ? e.message : String(e)
    }
    refresh()
  }
  const mine = $derived(rooms.find((r) => r.mine))
  /** Another room with the same name: probably the same room, described twice. */
  const called = (r: CatalogueRoom) => r.name.trim().toLocaleLowerCase()
  const twin = $derived(mine && called(mine) ? rooms.find((r) => !r.mine && called(r) === called(mine)) : undefined)
</script>

{#if rooms.length}
  <section class="card rooms">
    <h3>🏠 Rooms in the fleet</h3>
    {#if twin}
      <div class="twin">
        <b>Another machine has a room called "{twin.name}" too. Is it the same room?</b>
        <span class="muted small">Moving takes that room's description; both machines then share it.</span>
        <div><button onclick={() => act(() => moveToRoom(twin.id))}>Yes, same room</button></div>
      </div>
    {/if}
    <ul>
      {#each rooms as r (r.id)}
        <li class={{ mine: r.mine }}>
          <div class="head">
            <b>{r.name || 'Room without a name'}</b>
            {#if r.mine}<span class="badge">this machine</span>{:else}<button class="ghost" onclick={() => act(() => moveToRoom(r.id))}>Move this machine here</button>{/if}
            {#if !r.machines.length}<TwiceButton label="Delete" sure="Delete this room for everyone? Click again" onsure={() => act(() => deleteRoom(r.id))} />{/if}
          </div>
          <div class="machines">
            {#each r.machines as m (m.id)}
              <span class={['m', { off: m.away || (!m.you && !linked.includes(m.id)) }]}>
                {m.name}{m.you ? ' (this one)' : ''}
                {#if m.main}<span class="tag">main</span>{:else if m.leads && r.machines.some((x) => x.main)}<span class="tag">fills in</span>{/if}
                {#if m.away}<span class="muted small">away</span>{/if}
                {#if !m.main && !m.away}<button class="linkish" onclick={() => act(() => setMain(r.id, m.id))}>make main</button>{/if}
                {#if !m.you && !linked.includes(m.id)}<TwiceButton label="remove" sure="Never coming back? Click again" onsure={() => act(() => forgetMachine(m.id))} />{/if}
              </span>
            {/each}
            {#if !r.machines.length}<span class="muted small">No machine in it right now.</span>{/if}
          </div>
        </li>
      {/each}
    </ul>
    <p class="muted small">The main machine's temperature counts for the room; when it's off or away, the next one fills in.</p>
    <details>
      <summary class="muted small">Put this machine in a new room</summary>
      <form class="new" onsubmit={(e) => { e.preventDefault(); act(async () => { await addRoom(newName); newName = '' }) }}>
        <input placeholder="name of the room" maxlength="40" bind:value={newName} />
        <button disabled={!newName.trim()}>Add and move</button>
      </form>
      <span class="muted small">It starts as a copy of the room this machine is in now, with nobody there. Describe it on the <a href="#room">Room page</a>.</span>
    </details>
    {#if msg}<p class="warn small">{msg}</p>{/if}
  </section>
{/if}

<style>
  .rooms { display: grid; gap: 8px; margin: 12px 0; }
  ul { list-style: none; padding: 0; margin: 0; display: grid; gap: 8px; }
  li { padding: 8px 10px; border: 1px solid var(--line); border-radius: 10px; display: grid; gap: 6px; }
  li.mine { border-color: var(--ember); }
  .head { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
  .machines { display: flex; gap: 12px; flex-wrap: wrap; }
  .m { display: inline-flex; gap: 6px; align-items: center; }
  .m.off { opacity: 0.55; }
  .tag, .badge { white-space: nowrap; font-size: 0.72rem; padding: 1px 7px; border-radius: 999px; border: 1px solid var(--ember); color: var(--ember); }
  .twin { display: grid; gap: 6px; padding: 10px 12px; border: 1px solid var(--ember); border-radius: 10px; }
  .new { display: flex; gap: 8px; flex-wrap: wrap; margin: 8px 0; }
  .small { font-size: 0.8rem; }
  .muted { color: var(--muted); }
  .warn { color: var(--warn); }
  button { font: inherit; font-size: 0.85rem; font-weight: 600; border: 1px solid transparent; border-radius: 999px; padding: 6px 14px; cursor: pointer; background: linear-gradient(180deg, var(--ember-2), var(--ember)); color: #1a0e08; }
  button.ghost { background: none; border-color: var(--line); color: var(--muted); font-weight: 400; }
  button.ghost:hover { color: var(--text); }
  button.linkish { padding: 0; font-weight: 400; background: none; border: none; color: var(--muted); cursor: pointer; font: inherit; font-size: 0.8rem; text-decoration: underline; }
</style>
