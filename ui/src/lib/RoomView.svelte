<script lang="ts">
  // The room: its size, what is around it, and how its temperature is known.
  import { patchRoom } from './api'
  import CopyRoom from './CopyRoom.svelte'
  import { form } from './form.svelte'
  import { MIN_DESCRIBED_SHARE, describedShare } from './room'
  import RoomSurfaces from './RoomSurfaces.svelte'
  import SettingsForm from './SettingsForm.svelte'
  import { settings, type Settings } from './settings.svelte'
  import type { Snapshot } from './types'

  let { live, snap }: { live: boolean; snap: Snapshot | null } = $props()

  const CARDS = [
    { id: 'room', label: 'Size' },
    { id: 'temps', label: 'Temperatures' },
    { id: 'walls', label: 'Walls' },
    { id: 'sensor', label: 'Sensor' },
  ]
  const EDITS: (keyof Settings)[] = ['room', 'room_name', 'room_away', 'insulation', 'construction', 'base_c', 'target_c', 'boundaries', 'surroundings', 'space_heater_w', 'room_sensor_id']

  const volume = $derived(settings.room.width_m * settings.room.length_m * settings.room.height_m)
  const usesSurfaces = $derived(settings.boundaries.length > 0 && describedShare(settings.room, settings.boundaries) >= MIN_DESCRIBED_SHARE)

  /** Temperature sensors that could stand in for the room (not CPU/GPU dies). */
  const sensorChoices = $derived(
    (snap?.devices ?? [])
      .filter((d) => d.kind === 'board' || d.kind === 'storage')
      .flatMap((d) =>
        (d.sensors ?? [])
          .filter((s) => s.kind === 'temperature')
          .map((s) => ({ id: s.id, label: `${s.label} · ${d.name}`, value: s.value })),
      )
      .sort((a, b) => a.value - b.value),
  )

  // What corrections taught the room (local only).
  const learned = $derived((form.core?.room as { learned?: { offset_c: number; corrections: number } } | undefined)?.learned ?? null)
  let learnedMsg = $state('')
  async function resetLearned() {
    learnedMsg = ''
    try {
      await patchRoom({ learned: { offset_c: 0, weight: 0, corrections: 0 } })
      await form.load()
    } catch (e) {
      learnedMsg = e instanceof Error ? e.message : String(e)
    }
  }
</script>

<SettingsForm {live} cards={CARDS} edits={EDITS}>
  <section class="card" id="set-room">
    <h3>🏠 Room</h3>
    <div class="row">
      <label>Name <span><input maxlength="40" placeholder="e.g. Office" bind:value={settings.room_name} /></span></label>
    </div>
    <p class="muted small">Other HashHeaters in your fleet see the name. Machines in the same room count each other's heat and share 📍 corrections. With a fleet password the room is one for all of them, people and the cat included (choose the room on the Fleet page). Without one, machines are grouped by this name, and people and the cat are set on each machine.</p>
    <label class="inline-check"><input type="checkbox" bind:checked={settings.room_away} /> This machine isn't in a heated room right now (e.g. a laptop at work)</label>
    <CopyRoom {live} />
    <div class="row">
      <label>Width <span><input type="number" min="0.5" max="50" step="0.1" bind:value={settings.room.width_m} /> m</span></label>
      <label>Length <span><input type="number" min="0.5" max="50" step="0.1" bind:value={settings.room.length_m} /> m</span></label>
      <label>Height <span><input type="number" min="1.5" max="10" step="0.1" bind:value={settings.room.height_m} /> m</span></label>
    </div>
    <p class="muted spaced">{volume.toFixed(1)} m³ of air · {(settings.room.width_m * settings.room.length_m).toFixed(1)} m² floor</p>

    <div class="row">
      <label>Insulation
        <select bind:value={settings.insulation}>
          <option value="poor">Poor — old windows, draughts</option>
          <option value="average">Average</option>
          <option value="good">Good — modern, well sealed</option>
        </select>
      </label>
      <label>Construction
        <select bind:value={settings.construction}>
          <option value="light">Light — drywall, little furniture</option>
          <option value="medium">Medium</option>
          <option value="heavy">Heavy — brick/concrete, lots of stuff</option>
        </select>
      </label>
    </div>
    <p class="muted small">Only a first guess. Every 📍 Correct teaches HashHeater how your room really behaves.</p>
    {#if learned?.corrections}
      <p class="small">
        Learned from {learned.corrections} correction{learned.corrections === 1 ? '' : 's'}: {learned.offset_c >= 0 ? '+' : ''}{learned.offset_c.toFixed(1)} °C on top of the description.
        <button class="linkish" onclick={resetLearned}>Forget it</button>
        {#if learnedMsg}<span class="warn" role="alert">{learnedMsg}</span>{/if}
      </p>
    {/if}
  </section>

  <section class="card" id="set-temps">
    <h3>🌡️ Temperatures</h3>
    <div class="row">
      {#if usesSurfaces}
        <div class="field">Room without the PC <span class="computed">computed from the walls and surroundings below</span></div>
      {:else}
        <label>Room without the PC <span><input type="number" min="-20" max="35" step="0.5" bind:value={settings.base_c} /> °C</span></label>
      {/if}
      <label>Target <span><input type="number" min="5" max="35" step="0.5" bind:value={settings.target_c} /> °C</span></label>
    </div>
    <p class="muted small">"Without the PC" is a starting guess, not a fixed truth. Use <b>📍 Correct</b> on the Room card to tell HashHeater the real temperature right now.</p>
  </section>

  <RoomSurfaces {live} />

  <section class="card" id="set-sensor">
    <h3>🌡️ Room temperature from a sensor</h3>
    <p class="muted small">No thermometer? Pick a built-in sensor that follows the room (often the coolest board sensor, near the case intake). Every 📍 Correct teaches HashHeater how far it reads from the real room. Always shown as an estimate.</p>
    <div class="row">
      <label>Sensor
        <select class="wide" bind:value={settings.room_sensor_id}>
          <option value={null}>Off</option>
          {#each sensorChoices as c (c.id)}
            <option value={c.id}>{c.label} — {c.value.toFixed(1)} °C now</option>
          {/each}
        </select>
      </label>
    </div>
    {#if !sensorChoices.length}<p class="muted small">No board or drive sensors found. On Windows, run LibreHardwareMonitor with its web server on.</p>{/if}
    {#if snap?.room.sensor_estimate}
      <p class="muted small">{snap.room.sensor_estimate.calibrations ? `Calibrated ${snap.room.sensor_estimate.calibrations}× — reads ${(snap.room.sensor_estimate.sensor_c - (snap.room.sensor_estimate.room_c ?? 0)).toFixed(1)} °C above the room.` : 'Not calibrated yet — use 📍 Correct on the Room card once you know the real temperature.'}</p>
    {/if}
  </section>
</SettingsForm>

<style>
  p.spaced { margin: 10px 0 16px; }
  .computed { color: var(--text); font-size: 0.85rem; padding: 8px 0; }
  .field { display: flex; flex-direction: column; gap: 6px; font-size: 0.85rem; color: var(--muted); }
  select.wide { width: 460px; }
</style>
