<script lang="ts">
  import { resetSettings, saveSettings, settings } from './settings.svelte'

  const volume = $derived(settings.room.width_m * settings.room.length_m * settings.room.height_m)
  let saved = $state(false)
  let timer: ReturnType<typeof setTimeout> | undefined

  function save() {
    saveSettings()
    saved = true
    clearTimeout(timer)
    timer = setTimeout(() => (saved = false), 1500)
  }
</script>

<div class="settings" oninput={save} onchange={save}>
  <section class="card">
    <h3>🏠 Room</h3>
    <div class="row">
      <label>Width <span><input type="number" min="0.5" max="50" step="0.1" bind:value={settings.room.width_m} /> m</span></label>
      <label>Length <span><input type="number" min="0.5" max="50" step="0.1" bind:value={settings.room.length_m} /> m</span></label>
      <label>Height <span><input type="number" min="1.5" max="10" step="0.1" bind:value={settings.room.height_m} /> m</span></label>
    </div>
    <p class="muted">{volume.toFixed(1)} m³ of air · {(settings.room.width_m * settings.room.length_m).toFixed(1)} m² floor</p>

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
    <p class="muted small">These are only a first guess. Once calibration lands, HashHeater learns your room from measurements.</p>
  </section>

  <section class="card">
    <h3>🌡️ Temperatures</h3>
    <div class="row">
      <label>Room without the PC <span><input type="number" min="-20" max="35" step="0.5" bind:value={settings.base_c} /> °C</span></label>
      <label>Target <span><input type="number" min="5" max="35" step="0.5" bind:value={settings.target_c} /> °C</span></label>
    </div>
  </section>

  <section class="card">
    <h3>⚡ Electricity</h3>
    <div class="row">
      <label>Price per kWh <span><input type="number" min="0" step="0.01" bind:value={settings.price_per_kwh} /></span></label>
      <label>Currency <input class="short" maxlength="3" bind:value={settings.currency} /></label>
    </div>
    <p class="muted small">Spot prices (ENTSO-E, OTE, aWATTar, Nord Pool…) and time-of-use tariffs are coming.</p>
  </section>

  <footer>
    <span class={['saved', { visible: saved }]}>Saved ✓</span>
    <button onclick={resetSettings}>Reset to defaults</button>
  </footer>
</div>

<style>
  .settings { display: grid; gap: 16px; max-width: 760px; padding-top: 16px; }
  .row { display: flex; flex-wrap: wrap; gap: 16px; }
  label { display: flex; flex-direction: column; gap: 6px; font-size: 0.85rem; color: var(--muted); min-width: 150px; }
  label span { display: flex; align-items: center; gap: 6px; color: var(--muted); }
  input, select {
    font: inherit;
    color: var(--text);
    background: var(--panel-2);
    border: 1px solid var(--line);
    border-radius: 10px;
    padding: 8px 10px;
    width: 120px;
  }
  select { width: 260px; }
  input.short { width: 80px; text-transform: uppercase; }
  input:focus, select:focus { outline: 2px solid var(--ember); outline-offset: 1px; }
  p { margin: 10px 0 0; }
  .small { font-size: 0.8rem; }
  footer { display: flex; align-items: center; justify-content: flex-end; gap: 16px; }
  button { font: inherit; color: var(--muted); background: none; border: 1px solid var(--line); padding: 6px 14px; border-radius: 999px; cursor: pointer; }
  button:hover { color: var(--text); }
  .saved { color: var(--ok); opacity: 0; transition: opacity 0.3s; }
  .saved.visible { opacity: 1; }
</style>
