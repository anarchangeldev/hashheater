<script lang="ts">
  import { untrack } from 'svelte'
  import { getFleetMembers, getFleetRoom, getRooms, type RoomDescription } from './api'
  import { form } from './form.svelte'
  import { settings } from './settings.svelte'

  let { live }: { live: boolean } = $props()

  // Rooms of the other machines: see them, copy one to this machine. With a
  // fleet password a room is shared: a copy would change it for everyone in
  // it, so there this machine moves on the Fleet page instead.
  type FleetRoom = { machine: string; online: boolean; name: string; away: boolean; size: string; detailed: boolean }
  let fleetRooms = $state<FleetRoom[]>([])
  let shared = $state(false)
  let copying = $state<{ machine: string; room: RoomDescription } | null>(null)
  let copyMsg = $state('')
  async function loadFleetRooms() {
    try {
      shared = (await getRooms()).rooms.length > 0
      if (shared) return
      const ms = await getFleetMembers()
      fleetRooms = ms.slice(1).flatMap((m) => {
        const r = m.snapshot?.room
        if (!r) return []
        return [{ machine: m.name, online: m.online, name: r.name ?? '', away: r.away ?? false, size: `${r.width_m} × ${r.length_m} × ${r.height_m} m`, detailed: r.detailed ?? false }]
      })
    } catch {
      fleetRooms = []
    }
  }
  async function startCopy(machine: string) {
    copyMsg = ''
    try {
      copying = { machine, room: await getFleetRoom(machine) }
    } catch (e) {
      copyMsg = `Couldn't read ${machine}'s room: ${e instanceof Error ? e.message : e}`
    }
  }
  function useCopy() {
    if (!copying) return
    const r = copying.room
    settings.room_name = r.name
    settings.room = { ...r.geometry }
    settings.insulation = r.insulation
    settings.construction = r.construction
    settings.boundaries = r.boundaries.map((b) => ({ ...b }))
    settings.surroundings = { ...r.surroundings }
    if (r.base_c != null) settings.base_c = r.base_c
    copyMsg = `Copied the room from ${copying.machine}.`
    copying = null
    form.changed()
  }
  const sameRoom = (n: string) => n.trim() !== '' && n.trim().toLocaleLowerCase() === settings.room_name.trim().toLocaleLowerCase()
  // Not at mount: a page opened directly is there before the core answers.
  $effect(() => {
    if (live) untrack(loadFleetRooms)
  })
</script>

{#if shared}
  <p class="muted small">This room is shared with your fleet: what you change here changes for every machine in it. To put this machine in another room, use the <a href="#fleet">Fleet page</a>.</p>
{:else if fleetRooms.length}
  <h4>Rooms in your fleet</h4>
  <ul>
    {#each fleetRooms as r (r.machine)}
      <li>
        <span><b>{r.away ? '🧳 away' : r.name || 'no name'}</b> <span class="muted small">on {r.machine} · {r.size}{r.detailed ? ' · walls described' : ''}{r.online ? '' : ' · offline'}</span></span>
        {#if sameRoom(r.name)}<span class="badge">same room</span>{/if}
        {#if r.online && !r.away}<button class="ghost" onclick={() => startCopy(r.machine)}>Copy to this machine</button>{/if}
      </li>
    {/each}
  </ul>
  {#if copying}
    <div class="scan-preview">
      <b>{copying.machine}: {copying.room.name || 'no name'}, {copying.room.geometry.width_m} × {copying.room.geometry.length_m} × {copying.room.geometry.height_m} m, {copying.room.boundaries.length} surface{copying.room.boundaries.length === 1 ? '' : 's'}</b>
      <span class="muted small">Replaces this machine's room name, size, insulation, walls and surroundings with {copying.machine}'s. Who is in the room and the sensor calibration stay as they are here.</span>
      <div><button onclick={useCopy}>Copy it</button> <button class="ghost" onclick={() => (copying = null)}>Cancel</button></div>
    </div>
  {/if}
  {#if copyMsg}<p class="small muted">{copyMsg}</p>{/if}
{/if}

<style>
  ul { list-style: none; padding: 0; margin: 6px 0; display: grid; gap: 6px; }
  li { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
  .badge { font-size: 0.75rem; padding: 1px 8px; border-radius: 999px; border: 1px solid var(--ember); color: var(--ember); }
  .scan-preview { display: grid; gap: 6px; padding: 10px 12px; border: 1px solid var(--ember); border-radius: 10px; margin: 8px 0; }
</style>
