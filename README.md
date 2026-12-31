<div align="center">

# 🔥 HashHeater

**Your PC is a space heater. Make it a useful one.**

[![CI](https://github.com/anarchangeldev/hashheater/actions/workflows/ci.yml/badge.svg)](https://github.com/anarchangeldev/hashheater/actions/workflows/ci.yml)
![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-ff7a2f)
![Rust](https://img.shields.io/badge/rust-stable-ffb347)
[![License: MIT](https://img.shields.io/badge/license-MIT-7bd389)](LICENSE)

<img src="docs/media/dashboard.gif" alt="HashHeater dashboard: a flame, heat output in watts, exhaust air, room forecast and devices" width="820">

</div>

Every watt your computer draws ends up as heat in your room — a PC is a
100 %-efficient electric heater that happens to compute. HashHeater leans
into that: it shows how much your PC is heating, learns how your room
behaves, tells you when it will be warm, and can spend the heat on
something useful — **crypto mining** or **science** (Folding@home).

> 🚧 Early development: things change and there are bugs. HashHeater doesn't
> hold a temperature for you yet: you turn the heating on and off, the
> thermostat is still to come. Read [SAFETY.md](SAFETY.md) before you heat.

## A look around

**Terminal UI** — the default when you run `hashheater`:

<img src="docs/media/tui.gif" alt="Terminal UI: animated fire, big wattage, room progress, devices, sensors and settings tabs" width="820">

<table>
<tr>
<td width="50%"><img src="docs/media/app-macos.png" alt="Desktop app on macOS"><br><sub><b>Desktop app</b> — the same dashboard in a native window</sub></td>
<td width="50%"><img src="docs/media/room.png" alt="Room page: a box to pick a wall, the floor or the ceiling and say what is behind it"><br><sub><b>Room</b> — pick a wall and say what is behind it</sub></td>
</tr>
</table>

<sub>All pictures use simulated hardware (`--sim`).</sub>

## Features

| | | |
|---|---|---|
| 🌡️ **Heater** | heat in watts, exhaust air temperature, fun comparisons | ✅ |
| 🏠 **Room model** | max reachable temperature, time to target; walls, windows and what's behind them; airing, a space heater, people and the cat | ✅ |
| 🧠 **Learns your room** | every "📍 it's X °C now" makes the next estimate better; the estimate says how far off it may be; outdoor temperature from Open-Meteo if you turn it on | ✅ |
| 🔌 **Works with what you have** | NVIDIA, AMD, CPU power and load; missing sensors never break it; estimates are marked | ✅ |
| 🖥️ **GUI, TUI, web** | desktop app (Win/macOS/Linux), terminal UI, local web dashboard | ✅ |
| 🔥 **Heat load** | the CPU makes heat for its own sake, with a component guard; no GPU version yet | ✅ |
| 🧬 **Science** | folds through the official Folding@home client | ✅ |
| ⛏️ **Mining** | runs a miner you downloaded (XMRig, SRBMiner, OneZeroMiner, lolMiner or your own), pauses for games | ✅ |
| 🌐 **Fleet** | every HashHeater on your network, together; machines with one fleet password share their rooms | ✅ |
| 📈 **Prometheus** | `/metrics` for Grafana | ✅ |
| 💡 **Philips Hue** | a lamp lit hints that somebody is in; a Hue thermometer can be the room sensor. Supported, but not tried on real Hue hardware yet | 🧪 |
| 🏠 **Home Assistant** | tells an MQTT broker in your home the room, the heat and the guard; Home Assistant shows the machine by itself (read-only, not tried against a real broker yet) | ✅ |
| 🎛️ **Thermostat** | power-limit control, quiet mode, preheat, spot prices | 🔜 |
| 🏡 **Smart home** | Home Assistant climate entity and commands, notifications | 🔜 |

See the full [roadmap](docs/DESIGN.md#roadmap).

## Install

Grab the latest build from [Releases](../../releases):

| Platform | Desktop app | Command line (TUI, server) |
|---|---|---|
| Windows | `HashHeater_x.y.z_x64-setup.exe` or `.msi` | `hashheater-x86_64-pc-windows-msvc.exe` |
| macOS | `HashHeater_x.y.z_universal.dmg` (Apple Silicon and Intel) | `hashheater-universal-apple-darwin` |
| Linux | `.AppImage`, `.deb` or `.rpm` | `hashheater-x86_64-unknown-linux-gnu` |

> Builds are not code-signed yet. Windows SmartScreen: *More info → Run anyway*.
> macOS: right-click the app → *Open* the first time.

## Use it

```sh
hashheater            # terminal dashboard (TUI)
hashheater serve      # local API + web dashboard at http://localhost:7878
hashheater detect     # which sensors were found
hashheater model-report   # how far off the room estimate was
hashheater --sim ...  # any of the above on simulated hardware
```

The desktop app runs the same engine and dashboard in a window. If
`hashheater serve` is already running, the app connects to it instead. Closing
the window leaves it in the tray; it asks once whether to start with the
computer (Settings → About changes that later).

## Fleet (several machines)

Turn it on in the **Fleet** tab of each machine (or run
`hashheater serve --lan`). It's off by default. The machines find each other
on the local network (mDNS) and the tab shows them together.

<img src="docs/media/fleet.png" alt="Fleet tab: two machines sharing one room, the rooms of the fleet and the total heat of the home" width="820">

**Sharing rooms** (new after 0.3.2). Start a fleet on one machine and let the
others ask to join: both screens show the same 6 digits, you compare them and
approve. From then on they share everything about a room over an encrypted
link: its description, target, corrections, airing, who is in it. Set it on
one machine and all of them know. You choose each room's main machine; if it
goes offline, another one stands in. What heats stays up to each machine. How
it works: [fleet-protocol.md](docs/fleet-protocol.md).

> **Privacy.** While the fleet is on, anyone on that network can *read* this
> machine's snapshot — heat, device names and temperatures, room size and
> temperature. Who is in the room, wallets and passwords are hidden; the full
> list, and what goes out to the internet, is in
> [privacy.md](docs/privacy.md). Changing settings needs the
> machine's API token, or the fleet password for the shared room, and turning
> the fleet on/off only works on the machine itself.
>
> - **Per-network consent:** turning it on approves the network(s) you're on
>   right now. On any other network (office, café…) the fleet pauses and the
>   dashboard asks again.
> - **You pick the adapters:** the consent dialog lists the Wi-Fi/Ethernet
>   adapters and networks it would use; untick any of them.
> - **No VPNs:** only private addresses on **physical** adapters, as the OS
>   reports them (macOS hardware ports, Linux `/sys/class/net/*/device`,
>   Windows `Get-NetAdapter -Physical`). VPNs — including ones that look like
>   Ethernet, such as macOS `feth` — tunnels and virtual adapters are never
>   used, and mDNS runs only on the addresses HashHeater listens on. If the
>   physical adapters can't be determined, nothing is shared.

## Build from source

Needs Rust (stable) and Node.js 20+.

```sh
npm --prefix ui ci && npm --prefix ui run build   # dashboard
cargo install --path crates/hashheater            # CLI / TUI
cd crates/gui && node ../../ui/node_modules/@tauri-apps/cli/tauri.js build   # desktop app + installers
```

Linux also needs WebKitGTK for the desktop app:
`sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev`.

## Docs

- [Design](docs/DESIGN.md) — architecture, modules, physics
- [Prior art](docs/PRIOR_ART.md) — similar projects and what we learned

## Safety

HashHeater runs your hardware at sustained load. Keep firmware thermal
protection enabled, don't block airflow, and don't run high wattage through
cheap power strips. You are responsible for your hardware and home.

## License

[MIT](LICENSE)
