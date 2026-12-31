# HashHeater design

## Principles

1. **Use whatever is there.** Every data source and workload is a module
   that probes itself and reports `available` or `unavailable { reason, hint }`.
   Unavailable modules are re-probed periodically and start working without
   a restart.
2. **Never pretend.** Every value is `measured` or `estimated`, and the UI
   shows which.
3. **Core does the thinking, UIs only display.**
4. **Fail cold.** If temperature data goes stale or a component overheats,
   stop heating.

## Architecture

```
                 ┌────────────────────────────────────┐
                 │          hashheater-core           │
                 │  sensors · workloads · room model  │
                 │  physics · calibration · thermostat│
                 │  history (SQLite)                  │
                 └──────────────┬─────────────────────┘
                 ┌──────────────▼─────────────────────┐
                 │   local API (HTTP + WebSocket)     │
                 └──┬──────────┬───────────┬──────────┘
             ┌──────▼───┐ ┌────▼─────┐ ┌───▼──────────┐
             │ GUI      │ │ browser  │ │ TUI          │
             │ (Tauri)  │ │ dashboard│ │ (ratatui)    │
             └──────────┘ └──────────┘ └──────────────┘
                 + MQTT / Home Assistant · Prometheus · fleet (mDNS)
```

The Tauri GUI and the browser dashboard are the same frontend.

### API security

- Binds to `127.0.0.1` by default; LAN access is opt-in.
- Mutating endpoints require a bearer token in a header (never in the URL).
- `Host`/`Origin` checks against DNS rebinding and cross-site requests.

## Modules

### Sensors

| Source | Windows | Linux | macOS |
|---|---|---|---|
| NVIDIA GPU | NVML | NVML | — |
| AMD GPU | ADLX / LibreHardwareMonitor | amdgpu sysfs (hottest of all temp sensors) | — |
| Intel GPU | LibreHardwareMonitor | sysfs/hwmon | — |
| Apple Silicon | — | — | SMC (temperatures) |
| CPU power | LibreHardwareMonitor (admin) | RAPL/powercap | — |
| Whole computer | — | — | SMC (`PSTR`); replaces the sum of parts |
| CPU fallback | load × TDP estimate | same | same |
| Wall power | smart plug (Shelly, Tasmota, HA) | same | same |
| Room temperature | USB/BLE thermometer, HA/MQTT, idle-offset estimate | same | same |

### Workloads

Ordered as a **ladder** with per-step wattage, so the thermostat can add or
remove heat in steps and stay within a power budget:

- 🔥 built-in heat load (no external software)
- ⛏️ XMRig (CPU), GPU miners (Rigel / lolMiner / SRBMiner / TeamRedMiner) on Kryptex pool
- 🧬 Folding@home, BOINC

Plus: pause for N hours (gaming), resume only what we paused, daily schedule.

## Physics

**Heat** = wall power = (CPU + GPU + rest of system) / PSU efficiency.

**Exhaust air**: `ΔT = P / (ρ · cₚ · Q)` — 400 W at 100 CFM ≈ +7 °C.

**Room** — lumped RC model:

```
C · dT/dt = P − UA · (T − T_base)
T_eq      = T_base + P / UA
T(t)      = T_eq + (T₀ − T_eq) · e^(−t/τ),   τ = C / UA
t_target  = τ · ln((T_eq − T₀) / (T_eq − T_target))
```

`T_base` = the temperature the room would have without the PC.
`C` and `UA` start from presets (insulation, construction) and are later
**estimated online** (recursive least squares / Kalman filter) from logged
power and room temperature, moving to a two-node model (air + walls) when
there is enough data. The UI shows how far off the estimate may be ("± 0.5"),
checked against made-up rooms in `crates/core/tests/room_sim.rs`. It knows
nothing of the sun: in a room with strong sun the estimate is less certain
than the "±" says.

## Thermostat

Hysteresis band + PI controller on GPU/CPU **power limits** (smooth heat
instead of on/off), with anti-windup, minimum on/off times and the workload
ladder for coarse steps. Component guard: stop at a limit, re-arm below a
lower one.

## Storage

Everything durable lives in one SQLite database in the OS data directory
(`%APPDATA%\HashHeater`, `~/Library/Application Support/HashHeater`,
`~/.local/share/hashheater`):

- **Metrics** with downsampling (seconds → minutes → hours) so it never bloats.
- **Event log** — every notification is stored even when no notifier is
  configured; shown on the dashboard and re-sendable with a button.
- **Earnings & payouts** with the exchange rate at payout time.
- **Achievements, science contributions** — the source for "Heat Wrapped".

## External data (all optional modules, all local-first)

| Data | Sources |
|---|---|
| Electricity price | manual tariff (flat, time-of-use schedule, fixed fees) · ENTSO-E (EU, free key) · OTE (CZ) · aWATTar (DE/AT) · Nord Pool · Tibber · Octopus Agile · generic URL + JSON path |
| Outdoor weather | Open-Meteo (no key); location from config, stays local |
| Crypto prices | CoinGecko |
| Fiat exchange rates | ECB reference rates (any currency) |
| Earnings | miner APIs (hashrate) + pool API (real balance/payouts) |

A Philips Hue bridge is read on the home network only and is untried on real hardware. Known limits:

- When the router gives the bridge another address, it has to be paired again.
- A reading can count as fresh for up to 30 s after a sleeping Mac wakes, until the next one.

## Roadmap

Priority: 🔴 must · 🟠 should · 🟢 nice · ⚪ someday

### Phase 1 — Foundations
- 🔴 Workspace, sensor modules (NVIDIA, AMD, CPU), heat estimate
- 🔴 Simulated mode (fake sensors + room) for dev, CI and screenshots
- 🔴 SQLite storage: metrics with downsampling, event log
- 🔴 `hashheater status --json`

### Phase 2 — Heater
- 🔴 Heater screen in TUI: heat, temps, exhaust air, room forecast, time to target
- 🔴 Room settings: size, insulation, construction, target
- 🟠 Fun comparisons widget ("0.2 space heaters", "tea in 4 min")
- 🟠 Animated fireplace (ASCII in TUI, animated in GUI)

### Phase 3 — API, web, GUI
- 🔴 Local API (HTTP + WebSocket), token auth, loopback by default
- 🔴 Web dashboard = Tauri GUI (same frontend)
- ✅ Starts with the computer, hidden in the tray, if the user says yes
- 🟠 Tray icon (colour by heat output, right-click mode switch), desktop widget

### Phase 4 — Workloads & safety ← *in progress*
- ✅ **Watchdog**: the heat load and the miner die with the app
  (Folding@home is its own program, see `SAFETY.md`)
  (heat load threads live in-process and hold a lease the engine renews
  every second; external workloads go through `SupervisedChild`: Job Object
  with kill-on-close on Windows, process group and a small watcher
  process on Linux and macOS, see `workload/supervise.rs`)
- ✅ Fail cold on stale data; component guard (stop / re-arm temperatures,
  configurable; a missing CPU temperature keeps the CPU load off)
- ✅ Built-in heat load: CPU (duty-cycled idle-priority threads, ramped
  intensity). **TODO: GPU heat load** (wgpu compute shader) — not built yet
- ✅ Mode off / heat with intensity in the GUI (Workload tab) and TUI (`w`, `[ ]`);
  `GET/POST /api/workload`; every change in the event log. After a restart
  heating is off unless "resume the last mode" is chosen; intensity is
  remembered. Later: an `auto` start (thermostat, phase 5)
- ✅ Mining: XMRig (CPU), GPU miners or any other program; profiles, prices,
  switching to the most profitable one, stats
- ✅ Folding@home through its own client, stats · 🟠 BOINC
- ✅ Mode switch: heat / science / mining / off ·
  🔴 **auto** (rule-based, user-configurable)
- ✅ Mining pauses for games: game library folders + configurable list ·
  🟠 fullscreen detection, picker from running processes
- 🟠 "I'm gaming" hotkey / Stream Deck button: pause and resume only what we paused

### Phase 5 — Thermostat & schedule
- 🔴 Thermostat: hysteresis + PI on power limits, workload ladder
- 🔴 Quiet mode / night power limit
- 🔴 **Preheat**: "22 °C at 7:00" — start time computed from the room model
- 🟠 Price-aware scheduling (heat in cheap hours, negative prices)
- 🟠 Open window/door detection — with "that's not true" feedback that the model learns from

### Phase 6 — Room intelligence
- ✅ The room model learns an offset from corrections; `hashheater
  model-report` says how far off the estimates were, with `--replay` as
  today's model would have made them ·
  ✅ "±" next to the estimate · 🔴 learning more than the offset
- 🟠 Two-node model (air + walls)
- ✅ Separate boundaries instead of one base temperature: outdoors (outer
  walls + windows), unheated space (cellar/attic), heated neighbours — each
  with its own area, loss and optionally its own temperature; a clickable
  room box (walls, floor, ceiling, windows and doors on their wall); used
  once at least half the box is described
- ✅ Room scan import: RoomPlan JSON (iPhone/iPad LiDAR), read in the page
- 🟠 Scan import: RoomPlan USDZ and IFC (need sample files first)
- ✅ Machines in the same room: a room name; machines with the same name
  count each other's heat; "away" for a machine that heats no room
- ✅ Shared rooms: machines with one fleet password keep one description,
  history and set of switches per room, with a main machine and a stand-in
  (see `fleet-protocol.md`)
- 🟠 Which room a machine is in from its location (geo / network): tricky
  when several rooms share one location, so it suggests and asks
- ✅ Space heater, airing, people and the cat as inputs, recorded with every
  correction so learning isn't fooled by them · 🟠 radiator
- ✅ Outdoor temperature from Open-Meteo (off by default; the place is
  rounded and only sent to the weather service and the own fleet)
- 🟠 Room thermometers (USB/BLE, HA, MQTT), smart plug for real wall power
- 🟠 Humidity: feels-like temperature, dew point, condensation warning
- ⚪ Room heat map (multiple sensors)

### Phase 7 — Money
- 🔴 Real balance: energy cost vs. earnings vs. "saved vs. a space heater"
- 🔴 **Tax export**: CSV of payouts in any currency at the rate on payout day
- 🟠 "Is it worth it?" widget

### Phase 8 — Smart home & integrations
- 🔴 MQTT + Home Assistant auto-discovery, HA **climate entity**
- ✅ Prometheus `/metrics` · 🟠 example Grafana dashboard
- 🟠 Notifications: webhooks, ntfy, Telegram, Discord (fallback: event log)
- 🟠 Discord Rich Presence ("🔥 Heating 380 W · folding proteins")
- 🟢 Voice assistants via HA (Google, Alexa, Siri)
- ⚪ Radiator valves (Netatmo, tado, Shelly TRV): PC heats first

### Phase 9 — Community & fun
- 🔴 "Your contribution to science": work units, diseases, CPU/GPU hours
- 🟠 HashHeater team on Folding@home and BOINC, leaderboard
- 🟠 Achievements ("first kWh", "100 proteins", "night owl")
- 🟠 Monthly **Heat Wrapped**
- 🟢 Fireplace sounds, "Sauna" mode, energy comparisons (tea, snowman, bathtub)

### Phase 10 — Hardware care
- 🟠 Wear tracking: hours under load, fan trends, "time for new paste?"
- 🟠 Dust warning: same load, higher temps → clean the filters

### Phase 11 — Distribution
- 🔴 Installers for Windows / macOS / Linux via GitHub Actions
- 🟠 Plugin system for miners, sensors and integrations

### Phase 12 — Fleet
- ✅ mDNS discovery, household overview grouped by room
- ✅ Fleet password, joining with 6 digits, encrypted links
- 🟠 Apartment map
- 🟢 Fleet thermostat: split the load across machines
- ⚪ Anonymous public community stats
