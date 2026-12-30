# What other machines see

HashHeater serves its API on the LAN when the fleet is on. One rule decides
what peers that are not this machine may see:

**Hide only what is sensitive or can be abused. Everything else may be seen.**

Hidden from other machines (shown as `(hidden)`, empty or zero):

- the API token
- the Folding@home passkey
- mining wallets and pool passwords
- miner and earnings-script paths and arguments (arguments can carry
  secrets, paths show the OS user name)
- who is in the room: the number of people and the cat, their heat
  sources, their share of `other_heat_w`, the `room.people` / `room.cat.*`
  events and the `people` / `cat` fields in other events

Visible: Folding@home user, team and work units (project, run/clone/gen),
mining profiles, pools, workers and earnings, temperatures, power, heat,
room geometry, settings.

Other machines can never change mining, presence or Folding@home settings.

Open: room geometry. Shared named rooms need machines to exchange it;
whether that should be limited to paired machines is to be decided with
pairing.

A new route that returns any hidden value must redact it for non-local
peers. The test `lan_peers_see_nothing_private_anywhere` in
`crates/server/src/lib.rs` walks every GET route as a LAN peer.
