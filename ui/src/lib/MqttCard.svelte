<script lang="ts">
  // The MQTT broker this machine tells itself to, for Home Assistant.
  // Set on this machine only; the password is never shown again.
  import { forgetMqtt, getMqtt, setMqtt, why, type MqttStatus } from './api'
  import { brokerChange } from './mqtt'
  import { poll } from './poll'

  let { live }: { live: boolean } = $props()

  let status = $state<MqttStatus | null>(null)
  let host = $state('')
  let port = $state(1883)
  let user = $state('')
  let password = $state('')
  let passwordTouched = $state(false)
  let msg = $state('')
  /** Why it can't be read; gone with the next answer. */
  let unread = $state('')
  const LINK = { off: 'Off', connecting: 'Connecting…', connected: 'Connected', failed: 'Not connected' }

  function show(s: MqttStatus, fill: boolean) {
    status = s
    if (fill) [host, port, user, password, passwordTouched] = [s.host ?? '', s.port ?? 1883, s.user ?? '', '', false]
  }
  async function load() {
    try {
      // What is being typed stays as typed.
      show(await getMqtt(), status === null)
      unread = ''
    } catch (e) {
      unread = why(e)
    }
  }
  async function save(enabled: boolean) {
    msg = ''
    try {
      show(await setMqtt(brokerChange({ host, port, user, password, passwordTouched }, enabled)), true)
      setTimeout(load, 2000)
    } catch (e) {
      msg = why(e)
    }
  }
  async function forget() {
    msg = ''
    try {
      show(await forgetMqtt(), true)
    } catch (e) {
      msg = why(e)
    }
  }
  $effect(() => {
    if (live) return poll(load, 10_000)
  })
</script>

<!-- Not settings of the form around it: saved with the buttons here. -->
<section class="card" id="set-mqtt" onchange={(e) => e.stopPropagation()}>
  <h3>🏡 Home Assistant (MQTT)</h3>
  <p class="muted small">
    HashHeater can tell an MQTT broker in your home the room temperature, the heat, the mode, the guard and the temperatures of this PC.
    Home Assistant then shows this machine as a device by itself, named "HashHeater" and this computer's name. It only tells; nothing can be changed from there.
  </p>
  <p class="warn small">Not tried against a real broker or Home Assistant.</p>
  {#if status?.left_behind}
    <p class="warn small" role="alert">The broker could not be told to take this machine out of Home Assistant. If it is shown there, it still is: delete the device in Home Assistant.</p>
  {/if}
  {#if status}
  <div class="row">
    <label>Broker address <input class="host" placeholder="192.168.1.5" maxlength="15" bind:value={host} /></label>
    <label>Port <input class="port" type="number" min="1" max="65535" bind:value={port} /></label>
    <label>User <input maxlength="200" autocomplete="off" bind:value={user} /></label>
    <label>Password <input type="password" maxlength="200" autocomplete="new-password" placeholder={status.password_set ? 'saved' : ''} bind:value={password} oninput={() => (passwordTouched = true)} /></label>
  </div>
  <div class="row">
    {#if status.enabled}
      <button onclick={() => save(true)} disabled={!host.trim()}>Save</button>
      <button onclick={() => save(false)}>Turn off</button>
    {:else}
      <button class="ember" onclick={() => save(true)} disabled={!host.trim()}>Turn on</button>
    {/if}
    {#if status.host}<button class="ghost" onclick={forget}>Forget the broker</button>{/if}
  </div>
  <p class="small" role="status">{LINK[status.link]}{#if status.error}: <span class="warn">{status.error}</span>{/if}</p>
  {/if}
  {#if unread}<p class="warn small" role="alert">{unread}</p>{/if}
  {#if msg}<p class="warn small" role="alert">{msg}</p>{/if}
  <p class="muted small">
    The connection to the broker is not encrypted, so it only works with a broker on this machine or on your home network,
    and anyone on that network could read the password. Make a broker user for HashHeater alone, with a password used nowhere else.
    The broker gets what other machines on your network can already see, never who is in the room.
    Turning it off or forgetting the broker takes the device out of Home Assistant again; when the broker can't be reached for that, this card says so.
  </p>
</section>

<style>
  input.host { width: 150px; }
  input.port { width: 90px; }
</style>
