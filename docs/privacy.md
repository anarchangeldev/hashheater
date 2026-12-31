# What other machines see

This is about machines on the network that are **not** in your fleet. Machines
with the fleet password share more, over an encrypted link: see
[fleet-protocol.md](fleet-protocol.md).

HashHeater serves its API on the LAN when the fleet is on, on the networks you
approved. It looks which ones it is on every 10 seconds, so a change can take
that long to count, and up to 40 when another network happens to give the
machine the very same address.

One rule decides
what peers that are not this machine may see:

**Hide only what is sensitive or can be abused. Everything else may be seen.**

Hidden from other machines (shown as `(hidden)`, empty or zero):

- the API token
- the Folding@home passkey
- mining wallets and pool passwords, also when typed into the pool address
- miner and earnings-script paths and arguments (arguments can carry
  secrets, paths show the OS user name)
- the fleet password, who is linked and who is asking to join
- the place set for the weather
- the names of games that pause mining, and the pool balance
- what 📍 corrections taught the model: it also carries the heat of people
  nobody entered. The base temperature is shown without it, and the history of
  what the model went by (`room/…`) isn't served
- who is in the room: the number of people and the cat, their heat
  sources, their share of `other_heat_w`, the `room.people` / `room.cat.*`
  events and the `people` / `cat` fields in other events
- anything of a Philips Hue bridge: whether one is paired, its address, key
  and certificate, its thermometer (also as the room sensor, and its
  history), the lamps lit, and the hint that somebody is home

The room temperature others see is the model's, so the heat of people is in it:
of those typed in, and of the one person a lit lamp stands for. Hidden is who
and what, not that warmth.

Visible: Folding@home user, team and work units (project, run/clone/gen),
mining profiles, pools, workers and earnings, the price per kWh and what
the electricity of each run cost, temperatures, power, heat,
room geometry, settings, the room's name and whether a machine is away,
the other machines counted in the room (name and heat), and the last 📍
room temperature correction (temperature, age, which machine). Machines
with the same room name take over each other's heat and corrections; a
machine on the LAN could claim the room name, so heat it reports is capped
and corrections are range-checked and rate-limited. With a fleet password
this name matching is off: heat and corrections then come only from machines
that have the password.

The log (`hashheater.log` in the data folder) stays on this machine, readable
by its user only. It names other machines and their addresses, never the
token, the fleet password or a wallet.

The forecast other machines and /metrics get is computed without people
and the cat, so their heat can't be worked out from it. The room
temperature itself (and its history) still rises a little faster with
people in the room; that is the temperature, not presence, and stays
visible.

Other machines can never change mining or Folding@home settings. Who is in the
room can be set from a machine with the fleet password, not from others.

Room geometry is visible for now; whether it should be for fleet members only
is still open.

## An MQTT broker (off until you set one)

A broker is another machine, so it gets what other machines may see and
nothing that is hidden above: the room temperature and how sure it is, the
target, the heat, the mode and intensity, the guard and why work last
stopped, and the temperatures of this PC. Never who is in the room, the room's
name, the weather place, anything of mining or Folding@home accounts, or of
the fleet. Topics carry this install's random id and nothing else of this
machine. The discovery messages name the device "HashHeater" and this
computer's name, and the parts of the PC whose temperature is told.

Turning MQTT off, forgetting the broker or setting another one takes those
messages off the broker again, with one more short connection if need be; when
the broker can't be reached, the card says that the device is still in Home
Assistant. What was told is not kept across restarts: a part of the PC that
is no longer there after one stays in Home Assistant until it is deleted there.

Where the broker is and how to log in are kept in a file of their own
(`mqtt-broker` beside the API token, for this user only), not in the settings.
They are set, shown and forgotten on this machine only, with the token; the
password is never shown again, and other machines don't learn whether there
is a broker at all. The log says neither.

The connection to the broker is not encrypted (TLS comes when the MQTT
library can use the cryptography HashHeater already ships). So the broker has
to be this machine or one on the home network, anyone on that network could
read the broker password, and HashHeater takes no commands from the broker.

## What goes out to the internet

Nothing about this machine, the room or the people in it. HashHeater has no
server of its own and sends no statistics. These are all the requests it makes:

- **New version** (desktop app only): asks GitHub for the latest release when
  it starts and then twice a day. It downloads and installs one only when you
  say so.
- **Outdoor temperature** (off by default): asks Open-Meteo for the forecast
  at the place you set, rounded to 0.1° (about 10 km). Settings show the exact
  request. Searching for a city sends what you typed.
- **Mining prices** (off by default): reads the public price lists of the
  sources your profiles use (NiceHash, zpool, Kryptex) and of CoinGecko, in
  your currency.
- **Kryptex account** (off by default, on its own switch): asks Kryptex for
  the workers and balance of your account, so it sends the account id.

A Philips Hue bridge (off until paired) is asked on the home network only: at
the private address you give or that mDNS finds, never through Philips' cloud.

The MQTT broker above is on your home network, not on the internet.

Like any request, they show your public IP address to that service. The miner,
an earnings script of yours and the Folding@home client are programs of their
own and talk to their own servers.

## For developers

A new route that returns any hidden value must redact it for non-local
peers. The test `lan_peers_see_nothing_private_anywhere` in
`crates/server/src/lib.rs` walks every GET route as a LAN peer.
