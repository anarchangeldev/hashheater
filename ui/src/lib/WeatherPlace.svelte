<script lang="ts">
  import { untrack } from 'svelte'
  import { getWeather, searchPlace, type WeatherConfig, type WeatherStatus } from './api'
  import { form } from './form.svelte'

  let { live }: { live: boolean } = $props()

  // Weather: a place picked by the user; off until then.
  const weatherCfg = $derived<WeatherConfig | null>(form.core ? (form.core.weather ?? { enabled: false, label: '', latitude: 0, longitude: 0 }) : null)
  // A place that came from another machine has no name here.
  const placeName = $derived(weatherCfg ? weatherCfg.label || (weatherCfg.latitude || weatherCfg.longitude ? "Your fleet's place" : '') : '')
  let weather = $state<WeatherStatus | null>(null)
  let placeQuery = $state('')
  let places = $state<{ name: string; country?: string; admin1?: string; latitude: number; longitude: number }[]>([])
  let placeMsg = $state('')
  const sentCoords = $derived(weather?.sent ? (weather.sent.split('?')[1] ?? '').split('&').slice(0, 2).join(', ') : '')
  async function loadWeather() {
    try {
      weather = await getWeather()
    } catch {
      weather = null
    }
  }
  async function findPlace() {
    placeMsg = ''
    try {
      places = await searchPlace(placeQuery.trim())
      if (!places.length) placeMsg = 'Nothing found; try the nearest bigger town.'
    } catch (e) {
      placeMsg = e instanceof Error ? e.message : String(e)
    }
  }
  function pickPlace(p: { name: string; latitude: number; longitude: number }) {
    places = []
    placeQuery = ''
    saveWeather({ enabled: true, label: p.name, latitude: Math.round(p.latitude * 10) / 10, longitude: Math.round(p.longitude * 10) / 10 })
  }
  async function saveWeather(w: WeatherConfig) {
    placeMsg = ''
    try {
      await form.patch({ weather: w })
      setTimeout(loadWeather, 3000)
    } catch (e) {
      placeMsg = e instanceof Error ? e.message : String(e)
    }
  }
  /** The switch shows what is saved, also when saving failed. */
  async function turn(box: HTMLInputElement) {
    if (!weatherCfg) return
    await saveWeather({ ...weatherCfg, enabled: box.checked })
    box.checked = weatherCfg.enabled
  }
  // Not at mount: a page opened directly is there before the core answers.
  $effect(() => {
    if (!live) return
    untrack(loadWeather)
    const t = setInterval(loadWeather, 60_000)
    return () => clearInterval(t)
  })
</script>

<h4>Outdoor temperature from the weather</h4>
{#if weatherCfg}
  <label class="inline-check"><input type="checkbox" checked={weatherCfg.enabled} disabled={!placeName} onchange={(e) => turn(e.currentTarget)} /> Use the weather for "outdoors" (hourly, from Open-Meteo)</label>
  <p class="muted small">Switching it on or off makes HashHeater learn the room from the start: 📍 Correct the temperature afterwards.</p>
  <div class="row">
    <label>Place <span><input maxlength="80" placeholder="your city" bind:value={placeQuery} onkeydown={(e) => e.key === 'Enter' && findPlace()} /> <button class="ghost" onclick={findPlace} disabled={!placeQuery.trim()}>Find</button></span></label>
  </div>
  {#if places.length}
    <ul>
      {#each places as p}
        <li><button class="linkish" onclick={() => pickPlace(p)}>{p.name}{p.admin1 ? `, ${p.admin1}` : ''}{p.country ? `, ${p.country}` : ''}</button></li>
      {/each}
    </ul>
  {/if}
  {#if placeName}
    <p class="small">
      {placeName}{#if weather?.outdoor_c != null}: <b>{weather.outdoor_c.toFixed(1)} °C</b> now{/if}{#if weather?.fetched_at} · updated {Math.round((Date.now() / 1000 - weather.fetched_at) / 60)} min ago{/if}{#if weather?.error} · <span class="warn">{weather.error}</span>{/if}
    </p>
  {/if}
  <p class="muted small">
    This machine asks once an hour, with the place rounded to about 10 km{sentCoords ? ` (${sentCoords})` : ''}. In a fleet all its machines use the same rounded place and each asks for itself; the place name stays here. Searching sends what you type to Open-Meteo's geocoding.
    Without internet the last reading counts for 48 hours, then the outdoor value above.
    <a href="https://open-meteo.com/" target="_blank" rel="noopener noreferrer">Weather data by Open-Meteo.com</a> · <a href="https://www.geonames.org/" target="_blank" rel="noopener noreferrer">Location data based on GeoNames</a>
  </p>
  {#if placeMsg}<p class="warn small">{placeMsg}</p>{/if}
{/if}

<style>
  ul { list-style: none; padding: 0; margin: 6px 0; display: grid; gap: 6px; }
</style>
