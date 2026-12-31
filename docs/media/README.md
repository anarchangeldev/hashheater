# Media for the README

| File | What | How to make it |
|---|---|---|
| `tui.gif` | TUI tour: fire, target, room correction, tabs, settings | `vhs docs/tapes/tui.tape` (needs `hashheater` on PATH) |
| `dashboard.png` | Web dashboard, Heater tab | `hashheater --sim serve`, open http://localhost:7878, 1280×860 window, screenshot |
| `fleet.png` | Fleet tab, two machines sharing a room | `hashheater --sim serve`, with the fleet's answers made up in the browser (`--sim` never links) |
| `room.png` | Web dashboard, Room tab, a described made-up room | same as dashboard, scrolled to the box |
| `app-macos.png` / `app-windows.png` | Desktop app window | screenshot of the app window |
| `dashboard.gif` | Short loop of the live dashboard (flame + numbers ticking) | screen recording → GIF, ≤ 8 s, ≤ 4 MB |

Always record with `--sim`, so the pictures don't depend on (or reveal) the
recording machine's hardware, and so the machine isn't put under real load.
Use a throwaway `HOME` (or `--no-history`) so personal config and history
never show up. Host names in the Fleet screenshot: rename the machines to
something neutral first, or blur them.
