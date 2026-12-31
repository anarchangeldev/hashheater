# How fleet machines share a room

What travels between the machines of one fleet, how it is protected and what
happens when they disagree. What machines *outside* the fleet see is in
[privacy.md](privacy.md).

Three layers, each usable without the one above it:

| Layer | Code                                               | Knows about                      |
|-------|----------------------------------------------------|----------------------------------|
| link  | `server/src/link.rs`, `fleet_link.rs`              | bytes between two machines       |
| join  | `server/src/join.rs`, `fleet_join.rs`              | handing over the fleet password  |
| sync  | `crates/sync` (pure logic), `server/room_sync.rs`  | rooms, history, whose temperature |

## The fleet password

- Generated, never chosen: 16 characters (80 bits), shown as
  `ABCD-EFGH-JKLM-NPQR`. There is no 0/O or 1/I in it.
- Argon2id turns it into the key of the links. The file keeps the password
  itself, readable by its owner only, so the app can show it again.
- **Whoever has it is a full member.** There are no lesser roles. To put a
  machine out, start a new fleet on the others.
- Leaving a fleet forgets the password and sets the shared data aside in
  `fleet-sync.left.json`, so it doesn't end up in the next fleet. The other
  machines keep what they already have and take the one that left off their
  lists. A machine that is off for good, or a room nobody is in, can be
  removed on any of them; if the machine runs again, it puts itself back.

## Joining

The new machine asks a member; both screens show the same 6 digits; the
person confirms on the new machine and approves on the member. Then the
member sends the password, encrypted.

The new machine commits to its key before it sees the member's key, so a
machine in the middle can't search for keys that give matching digits. Each
try succeeds with a chance of one in a million. One request can be open at a
time, for 2 minutes, and a new attempt starts at most every 10 s. After a
minute without an approval the request gives way if another machine asks.
Attempts that stop halfway are counted and shown. "Block" is by address and
lasts until the app restarts; a blocked machine with a new address can ask
again.

This holds only if the person really compares the digits.

## Links

- A WebSocket on the API port (`/api/fleet/link`), with Noise
  `NNpsk0_25519_ChaChaPoly_BLAKE2s` inside. Every link has fresh keys, so a
  recording can't be read later, even with the password.
- The machine with the lower id dials. Members are found by mDNS.
- Every ~2 s the machines exchange a beat. A link that is silent for 20 s is
  dropped and dialled again.
- Messages arrive in order or the link closes; none is skipped. After a
  reconnect both sides greet each other with everything they have.
- Links form a mesh, and news is passed on, so two machines that can't reach
  each other still agree through a third.

## What is shared

**Groups.** A room is a set of small values: name, shape (size, walls, what is
behind them), target, wattages, people, cat, airing, heater, learned offset.
Each carries the time and the machine of its last edit, and **the latest edit
wins**. Fields that only make sense together are in one group. An edit sends
only the groups it changed, so two people changing different things don't undo
each other. A group from a newer version is kept and passed on unread. The
learned offset says which description it was learned against and counts only
with that one. The switches (people, cat, airing, heater) of a machine that is
away are its own.

**History.** Corrections, airing and the heater, kept for 90 days. Every
machine numbers its own entries and the others collect them, so nothing can
conflict. A machine new in the fleet brings its room's past along, without
who was in the room.

**Weather.** Whether it's used, and the place rounded to 0.1° (about 10 km), one
for the whole fleet. Every machine asks Open-Meteo for itself.

**Beats.** Heat, the estimated temperature and the room it is of, the newest
correction it includes, and whether the estimate can be trusted yet.

**Never shared:** what a machine runs and how hard, its limits, mining and
wallets, folding accounts, tokens, and the name you gave the place for the
weather.

Everything goes to every member, and each one uses what concerns its room.

## Whose temperature counts

Every machine runs its own model. In each room the others follow one of them:

1. only machines heard from in the last 20 s, whose estimate is of this room
   and settled (not just started or woken up);
2. of those, the ones with the newest correction;
3. then the ones that kept running: a machine that started or woke up less than
   an hour ago and found nobody to ask gives way to them;
4. then the order: the main machine, its stand-ins, and the rest by when they
   joined. The main machine is chosen on the Fleet page ("make main"); until
   one is chosen, the machine that joined first leads.

A correction typed anywhere therefore counts everywhere within seconds. Only
the machine where it was typed learns from it; the others get the result.

The heat of a machine that went silent still counts for 60 s.

## Limits to know about

- Edits are ordered by each machine's clock. If one is minutes ahead, its
  edits win over later ones made elsewhere until the others catch up; a new
  edit of a value always gets a later time than the one it replaces.
- Received values pass the same checks as a config file, but a member can
  still set a wrong temperature or description for its fleet. A machine that
  can't take an edit gives everyone its own value back, so they stay equal.
- Machines of one room should all have the weather on, or all off. While they
  differ, a restart can make one start learning over, and a correction typed on
  one is noted in the other's own log as a new description.
- Versions up to 0.3.4 don't say which room a temperature is of. With one of
  them in the fleet, a room can still take over the temperature of the room
  another machine just left.
- Two machines must not share one profile. They don't fight over its record:
  the first one that sees the other's edit of it a second time lets it stand
  and says so in its log. But only that one knows, and the two still take
  turns on the links to other machines until one gets a new id.
- The name of a machine that has been silent for 15 s can be taken over by
  another one in the list of machines. Links are not affected: they need the
  fleet password.
- A file or message of a newer version is set aside or skipped, not guessed.

## Tests

- `crates/sync`: the merging rules, including random orders and lost links.
- `crates/server/tests/fleet_e2e.rs`: three whole instances in one room.
- `crates/server/src/join.rs`, `fleet_join.rs`, `link.rs`, `fleet_link.rs`:
  the handshakes and what happens when someone misbehaves.
