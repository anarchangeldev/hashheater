# Safety

HashHeater runs your computer at sustained high load, often unattended.
That is what computers are built to survive, but please read this.

## What HashHeater does to keep you safe

- **Off after every start** — by default heating never resumes by itself
  after HashHeater (or the PC) restarts. You can opt in to "resume the last
  mode"; even then it starts only after a fresh guard check.
- **One at a time** — only one HashHeater heats with a computer. The terminal
  version next to the app only shows numbers.
- **Watchdog** — the heat load and the miner stop when HashHeater exits,
  crashes or hangs.
- **Folding@home is different** — it is a separate program that HashHeater
  only tells to fold or pause. It is paused when you close HashHeater (or
  the terminal it runs in) or when its engine hangs. If HashHeater *crashes*,
  folding goes on until HashHeater runs again, or until you pause it in the
  Folding@home client.
- **Fail cold** — if no temperature data comes in (default 5 s) or a sensor
  disappears, heating stops instead of guessing. The CPU heat load needs a
  CPU temperature: on Windows that means LibreHardwareMonitor must be running;
  a Mac reports it by itself, without admin rights.
- **Component guard** — workloads stop when a component reaches its limit
  (defaults: GPU 83 °C, CPU 90 °C, drives 70 °C) and only resume after it
  cools 10 °C below. Limits are adjustable within safe bounds in the
  Workload tab. The guard only stops what HashHeater started: folding that
  was already running is left alone, even when a component is too hot.
- **Firmware protections stay on** — HashHeater never disables GPU/CPU
  thermal throttling or raises power limits above the vendor maximum.

## What you should do

- Keep the PC's intake and exhaust clear; don't put it in a closed cabinet.
- Clean dust filters regularly. Temperatures creeping up at the same load are
  the sign; HashHeater doesn't remind you yet.
- Plug the PC directly into a wall socket or a good-quality power strip.
- Have a working smoke detector in the room (you should anyway).
- Mining software is often flagged by antivirus. HashHeater never downloads
  a miner: get it from its official source, keep it in a folder of its own,
  and if you need an exclusion, make it for that folder only.

HashHeater is provided as-is, without warranty (see [LICENSE](LICENSE)).
You are responsible for your hardware, your home and your electricity bill.
