# Safety

HashHeater runs your computer at sustained high load, often unattended.
That is what computers are built to survive, but please read this.

## What HashHeater does to keep you safe

- **Off after every start** — by default heating never resumes by itself
  after HashHeater (or the PC) restarts. You can opt in to "resume the last
  mode"; even then it starts only after a fresh guard check.
- **Watchdog** — every workload (miner, Folding@home, heat load) is owned by
  HashHeater. If HashHeater exits or crashes, workloads stop. Nothing keeps
  running unsupervised. The built-in heat load also stops on its own within
  seconds if HashHeater's engine hangs.
- **Fail cold** — if temperature data goes stale (default 5 s) or a sensor
  disappears, heating stops instead of guessing. The CPU heat load needs a
  CPU temperature: on Windows that means LibreHardwareMonitor must be running;
  a Mac reports it by itself, without admin rights.
- **Component guard** — workloads stop when a component reaches its limit
  (defaults: GPU 83 °C, CPU 90 °C, drives 70 °C) and only resume after it
  cools 10 °C below. Limits are adjustable within safe bounds in the
  Workload tab.
- **Firmware protections stay on** — HashHeater never disables GPU/CPU
  thermal throttling or raises power limits above the vendor maximum.

## What you should do

- Keep the PC's intake and exhaust clear; don't put it in a closed cabinet.
- Clean dust filters regularly — HashHeater will remind you when temperatures
  creep up at the same load.
- Plug the PC directly into a wall socket or a good-quality power strip.
- Have a working smoke detector in the room (you should anyway).
- Mining software is often flagged by antivirus. Only allow exclusions for
  folders HashHeater manages, and only download miners from their official
  sources.

HashHeater is provided as-is, without warranty (see [LICENSE](LICENSE)).
You are responsible for your hardware, your home and your electricity bill.
