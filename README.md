# 🔥 HashHeater

**Your PC is a space heater. Make it a useful one.**

Every watt your computer draws ends up as heat in your room — a PC is a
100 %-efficient electric heater that happens to compute. HashHeater leans
into that: it shows how much your PC is heating, learns how your room
behaves, tells you when it will be warm, and spends the heat on something
useful — **crypto mining** or **science** (Folding@home, BOINC).

> 🚧 Early development. Nothing to download yet.

## Features (planned)

- 🌡️ **Heater dashboard** — heat output in watts, component temperatures,
  estimated exhaust air temperature, fun comparisons ("0.2 space heaters").
- 🏠 **Room model** — enter room size, get the max reachable temperature and
  time to your target. The model **self-calibrates** from measurements and
  keeps improving over time.
- ⛏️ **Mining** — XMRig (CPU) and GPU miners, earnings vs. electricity cost.
- 🧬 **Science** — Folding@home and BOINC with progress and points.
- 🎛️ **Thermostat** — stop or throttle when the room is warm enough; quiet
  mode for the night.
- 🔌 **Works with what you have** — NVIDIA, AMD, Intel, Apple Silicon.
  Missing sensors or tools never break the app; data shows up as soon as
  it becomes available. Estimated values are always marked as such.
- 🖥️ **GUI, TUI and web** — native window on Windows/macOS/Linux, a
  terminal UI, and a local web dashboard — all the same data.
- 🏡 **Smart home** — MQTT + Home Assistant auto-discovery, Prometheus.
- 🌐 **Fleet mode** — see all HashHeaters on your network as one.

## Install

Grab the latest build from [Releases](../../releases):

| Platform | Desktop app | Command line (TUI, server) |
|---|---|---|
| Windows | `HashHeater_x.y.z_x64-setup.exe` or `.msi` | `hashheater-x86_64-pc-windows-msvc.exe` |
| macOS | `HashHeater_x.y.z_aarch64.dmg` (Apple Silicon) / `_x64.dmg` (Intel) | `hashheater-aarch64-apple-darwin` |
| Linux | `.AppImage`, `.deb` or `.rpm` | `hashheater-x86_64-unknown-linux-gnu` |

> Builds are not code-signed yet. Windows SmartScreen: *More info → Run anyway*.
> macOS: right-click the app → *Open* the first time.

## Use it

```sh
hashheater            # terminal dashboard (TUI)
hashheater serve      # local API + web dashboard at http://localhost:7878
hashheater detect     # which sensors were found
hashheater --sim ...  # any of the above on simulated hardware
```

The desktop app runs the same engine and dashboard in a window. If
`hashheater serve` is already running, the app connects to it instead.

## Fleet (several machines)

Run `hashheater serve --lan` on each machine. They find each other on the
local network (mDNS) and the dashboard's **Fleet** tab shows them together.

> **Privacy:** with `--lan`, anyone on your network can *read* each machine's
> snapshot — heat, device names and temperatures, and room size and
> temperature. Changing anything still needs that machine's API token. Use
> `--lan` only on networks you trust.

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
