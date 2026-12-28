# Prior art

Projects that turn computers or miners into heaters, reviewed December 2026.
We borrow **ideas**, not code: none of the code below is copied into
HashHeater.

| Project | License | What it does | Gaps |
|---|---|---|---|
| [PraxisOG/gpu-furnace-v2](https://github.com/PraxisOG/gpu-furnace-v2) | none (all rights reserved) | Linux daemon + web dashboard, deadband thermostat, workload "ladder", AMD/NVIDIA, fail-cold safety | Linux only, no room model, no miner stats, no MQTT |
| [studiefredfredrik/thermominer](https://github.com/studiefredfredrik/thermominer) | MIT | Starts/stops a miner on a temperature threshold | Single threshold (short-cycles), unmaintained |
| [migodi-com/bitcoin-heater-os](https://github.com/migodi-com/bitcoin-heater-os) | MIT | ASIC kiosk OS, "heating level" % slider, electricity cost tracking | ASIC only, no thermostat |
| [revjmoney/jmscnc-heater-os-l3](https://github.com/revjmoney/jmscnc-heater-os-l3) | MIT + bundled GPL parts | Antminer L3+ firmware with dashboard and TZ-aware schedule | ASIC only, opt-out dev fee |
| Heatbit | commercial | Bitcoin-mining space heater appliance | Hardware product |

## Ideas we adopt

- Fail cold on stale telemetry; component guard with separate stop/re-arm temperatures.
- Workload ladder with per-step watts and a power budget.
- Pause for N hours; resume only what we paused; timezone-aware schedule.
- Token-protected mutating API, loopback by default.
- AMD: use the hottest temperature sensor, not only edge.
- Heating level slider mapped to power limits; electricity price settings.
- Simulated mode for CI and screenshots.

## Where HashHeater goes further

- Cross-platform, native GUI + TUI + web.
- Real power capping with a PI controller instead of bang-bang.
- Self-calibrating room thermal model, time-to-target, exhaust estimate.
- MQTT / Home Assistant auto-discovery.
- Mining and science stats with earnings vs. cost in one place.
- No dev fee.
