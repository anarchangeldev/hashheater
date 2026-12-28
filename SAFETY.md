# Safety

HashHeater runs your computer at sustained high load, often unattended.
That is what computers are built to survive, but please read this.

## What HashHeater does to keep you safe

- **Watchdog** — every workload (miner, Folding@home, heat load) is owned by
  HashHeater. If HashHeater exits or crashes, workloads stop. Nothing keeps
  running unsupervised.
- **Fail cold** — if temperature data goes stale or a sensor disappears,
  heating stops instead of guessing.
- **Component guard** — workloads stop when a component reaches its limit
  and only resume after it cools below a lower re-arm temperature.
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
