# Price feed fixtures

Public API answers recorded on 2026-12-29 (entries trimmed, structure kept),
used by the tests in `crates/core/src/workload/profit.rs`.

| File | Endpoint |
|---|---|
| `nicehash-simplemultialgo.json` | `GET https://api2.nicehash.com/main/api/v2/public/simplemultialgo/info` |
| `nicehash-device-rtx5070.json` | NiceHash profitability calculator device list, RTX 5070 entry (`paying` = BTC/day at its best algorithm) |
| `zpool-status.json` | `GET https://www.zpool.ca/api/status` |
| `coingecko-btc.json` | `GET https://api.coingecko.com/api/v3/simple/price?ids=bitcoin&vs_currencies=usd,czk,eur` |

Zergpool (same yiimp layout) ceased operations in 2025 and is not supported.
