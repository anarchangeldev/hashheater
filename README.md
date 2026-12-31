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
behaves, tells you when it will be warm, and (soon) spends the heat on
something useful — **crypto mining** or **science** (Folding@home, BOINC).

> 🚧 Early development: the heater, room model, dashboard, TUI, desktop app
> and fleet work today, plus a built-in CPU heat load with a component guard;
> mining, science and the thermostat are next.

## A look around

**Terminal UI** — the default when you run `hashheater`:

<img src="docs/media/tui.gif" alt="Terminal UI: animated fire, big wattage, room progress, devices, sensors and settings tabs" width="820">

<table>
<tr>
<td width="50%"><img src="docs/media/app-macos.png" alt="Desktop app on macOS"><br><sub><b>Desktop app</b> — the same dashboard in a native window</sub></td>
<td width="50%"><img src="docs/media/settings.png" alt="Dashboard settings: room, temperatures, electricity, this PC"><br><sub><b>Settings</b> — room, temperatures, electricity, PC assumptions</sub></td>
</tr>
</table>

<sub>All pictures use simulated hardware (`--sim`).</sub>

## Features

| | | |
|---|---|---|
| 🌡️ **Heater** | heat in watts, exhaust air temperature, fun comparisons | ✅ |
| 🏠 **Room model** | max reachable temperature, time to target, "📍 it's X °C now" corrections | ✅ |
| 🔌 **Works with what you have** | NVIDIA, AMD, CPU power and load; missing sensors never break it; estimates are marked | ✅ |
| 🖥️ **GUI, TUI, web** | desktop app (Win/macOS/Linux), terminal UI, local web dashboard | ✅ |
| 🌐 **Fleet** | every HashHeater on your network, together | ✅ |
| 📈 **Prometheus** | `/metrics` for Grafana | ✅ |
| ⛏️ **Mining** · 🧬 **Science** | XMRig, GPU miners; Folding@home, BOINC; watchdog | 🔜 |
| 🎛️ **Thermostat** | power-limit control, quiet mode, preheat, spot prices | 🔜 |
| 🧠 **Self-calibration** | the room model learns from measurements | 🔜 |
| 🏡 **Smart home** | MQTT, Home Assistant climate entity, notifications | 🔜 |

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
`hashheater serve` is already running, the app connects to it instead.

## Fleet (several machines)

Run `hashheater serve --lan` on each machine. They find each other on the
local network (mDNS) and the dashboard's **Fleet** tab shows them together.

<img src="docs/media/fleet.png" alt="Fleet tab: two machines and the total heat of the home" width="820">

Turn it on in the **Fleet** tab (or run `hashheater serve --lan`). It's off by default.

> **Privacy.** While the fleet is on, anyone on that network can *read* this
> machine's snapshot — heat, device names and temperatures, room size and
> temperature. Nobody else can change anything (that needs the machine's API
> token, and turning the fleet on/off only works on the machine itself).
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
