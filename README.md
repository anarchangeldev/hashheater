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

## Try it (from source)

```sh
cargo run -p hashheater -- detect
cargo run -p hashheater -- watch --room 3.5x5x3 --room-temp 20 --target 23
```

## Docs

- [Design](docs/DESIGN.md) — architecture, modules, physics
- [Prior art](docs/PRIOR_ART.md) — similar projects and what we learned

## Safety

HashHeater runs your hardware at sustained load. Keep firmware thermal
protection enabled, don't block airflow, and don't run high wattage through
cheap power strips. You are responsible for your hardware and home.

## License

[MIT](LICENSE)
