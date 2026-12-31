<script lang="ts">
  // The fleet password and joining: start a fleet, ask a member to let this
  // machine in (6 digits on both screens), approve requests here.
  import { onMount } from 'svelte'
  import {
    ApiError,
    askToJoin,
    confirmJoin,
    decideRequest,
    getJoining,
    getLinks,
    getRequests,
    leaveFleet,
    showPassword,
    startFleet,
    usePassword,
    type JoinRequest,
    type JoinState,
    type LinksView,
  } from './api'
  import TwiceButton from './TwiceButton.svelte'

  let { members }: { members: { name: string; online: boolean; you: boolean }[] } = $props()

  let links = $state<LinksView | null>(null)
  let joining = $state<JoinState>({ state: 'idle' })
  let request = $state<JoinRequest | null>(null)
  let abandoned = $state(0)
  let shown = $state<string | null>(null)
  let typed = $state('')
  let msg = $state('')
  let busy = $state(false)

  const err = (e: unknown) => (e instanceof ApiError ? e.message : String(e))
  async function refresh() {
    try {
      links = await getLinks()
      joining = await getJoining()
      if (links.password) {
        const r = await getRequests()
        request = r.request
        abandoned = r.abandoned
      } else {
        request = null
      }
    } catch {
      // The core may be restarting; try again on the next round.
    }
  }
  onMount(() => {
    refresh()
    const t = setInterval(refresh, 1500)
    return () => clearInterval(t)
  })
  async function act(f: () => Promise<unknown>) {
    msg = ''
    busy = true
    try {
      await f()
    } catch (e) {
      msg = err(e)
    } finally {
      busy = false
      refresh()
    }
  }
  const others = $derived(members.filter((m) => !m.you && m.online))
  const spaced = (d: string) => `${d.slice(0, 3)} ${d.slice(3)}`
</script>

{#if links?.available}
  <section class="card join">
    {#if links.password}
      <h3>🔐 Fleet password</h3>
      <p class="muted small">
        Machines with the same fleet password are one fleet: they share rooms, corrections and who is in the room, over an encrypted link.
        {#if links.links?.length}Linked now: {links.links.map((l) => l.name).join(', ')}.{:else}No other machine is linked right now.{/if}
      </p>
      {#if request}
        <div class="request">
          {#if request.digits && request.approved}
            <b>Approved. Now confirm on {request.name} that the digits are the same…</b>
            <div class="row">
              <button class="ghost" disabled={busy} onclick={() => act(() => decideRequest('reject', request!.digits!))}>Take it back</button>
            </div>
            <span class="muted small">Open for {request.expires_in_s} s more.</span>
          {:else if request.digits}
            <b>{request.name} wants to join.</b>
            <span>Does its screen show <b class="digits">{spaced(request.digits)}</b>? Approve only if it does.</span>
            <div class="row">
              <button disabled={busy} onclick={() => act(() => decideRequest('approve', request!.digits!))}>Approve</button>
              <button class="ghost" disabled={busy} onclick={() => act(() => decideRequest('reject', request!.digits!))}>Reject</button>
              <button class="ghost" disabled={busy} onclick={() => act(() => decideRequest('block', request!.digits!))}>Block</button>
            </div>
            <span class="muted small">Open for {request.expires_in_s} s more.</span>
          {:else}
            <span class="muted">{request.name} is asking to join…</span>
          {/if}
        </div>
      {/if}
      {#if abandoned}
        <p class="warn small">{abandoned} request{abandoned === 1 ? '' : 's'} to join stopped halfway since the app started. If that wasn't you, someone on this network may be trying to guess.</p>
      {/if}
      <div class="row">
        {#if shown}
          <code class="pw">{shown}</code> <button class="ghost" onclick={() => (shown = null)}>Hide</button>
        {:else}
          <button class="ghost" onclick={() => act(async () => (shown = await showPassword()))}>Show the password</button>
        {/if}
        <TwiceButton label="Leave the fleet" sure="Stop sharing with the others? Click again" disabled={busy} onsure={() => act(async () => { await leaveFleet(); shown = null })} />
      </div>
      <p class="muted small">The easy way to add a machine: on it, ask this one to let it in, then approve here. The password is the fallback.</p>
    {:else}
      <h3>🔐 Join or start a fleet</h3>
      {#if joining.state === 'compare'}
        <div class="request">
          <b>Do both screens show <span class="digits">{spaced(joining.digits)}</span>?</b>
          <span class="muted small">Look at {joining.member}. Only if they match, say so here and approve there, within 2 minutes:</span>
          <div class="row">
            <button disabled={busy} onclick={() => act(() => confirmJoin(true))}>Yes, the same</button>
            <button class="ghost" disabled={busy} onclick={() => act(() => confirmJoin(false))}>No</button>
          </div>
        </div>
      {:else if joining.state === 'waiting'}
        <p>Now approve on {joining.member} (digits {spaced(joining.digits)})…</p>
      {:else if joining.state === 'asking'}
        <p class="muted">Asking {joining.member}…</p>
      {:else}
        {#if joining.state === 'joined'}<p>Joined through {joining.member}.</p>{/if}
        {#if joining.state === 'failed'}<p class="warn small">Joining through {joining.member} didn't work: {joining.error}</p>{/if}
        {#if others.length}
          <p class="muted small">Ask a machine that's already in the fleet to let this one in. Both screens will show the same 6 digits.</p>
          <div class="row">
            {#each others as m (m.name)}
              <button disabled={busy} onclick={() => act(() => askToJoin(m.name))}>Ask {m.name} to let me in</button>
            {/each}
          </div>
        {/if}
        <div class="row">
          <button class="ghost" disabled={busy} onclick={() => act(async () => (shown = (await startFleet()).password))}>Start a new fleet here</button>
        </div>
        <details>
          <summary class="muted small">Type a fleet password instead</summary>
          <div class="row">
            <input placeholder="ABCD-EFGH-JKLM-NPQR" bind:value={typed} maxlength="24" />
            <button disabled={busy || typed.trim().length < 16} onclick={() => act(async () => { await usePassword(typed); typed = '' })}>Join</button>
          </div>
        </details>
      {/if}
    {/if}
    {#if msg}<p class="warn small">{msg}</p>{/if}
  </section>
{/if}

<style>
  .join { display: grid; gap: 8px; margin: 12px 0; }
  .row { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
  .request { display: grid; gap: 6px; padding: 10px 12px; border: 1px solid var(--ember); border-radius: 10px; }
  .digits { white-space: nowrap; font-size: 1.4rem; letter-spacing: 0.08em; font-variant-numeric: tabular-nums; }
  .pw { font-size: 1.1rem; letter-spacing: 0.06em; padding: 4px 8px; border-radius: 6px; background: var(--panel-2); }
  .small { font-size: 0.8rem; }
  .muted { color: var(--muted); }
  .warn { color: var(--warn); }
  button { font: inherit; font-size: 0.85rem; font-weight: 600; border: 1px solid transparent; border-radius: 999px; padding: 6px 14px; cursor: pointer; background: linear-gradient(180deg, var(--ember-2), var(--ember)); color: #1a0e08; }
  button.ghost { background: none; border-color: var(--line); color: var(--muted); font-weight: 400; }
  button.ghost:hover { color: var(--text); }
  button:disabled { opacity: 0.6; cursor: default; }
  input { font: inherit; color: var(--text); background: var(--panel-2); border: 1px solid var(--line); border-radius: 8px; padding: 6px 10px; width: 16rem; }
  summary { cursor: pointer; }
</style>
