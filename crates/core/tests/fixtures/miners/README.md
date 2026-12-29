# Miner API fixtures

Answers of each miner's local JSON API, used by the parser tests in
`crates/core/src/workload/miner.rs`. Wallets, hosts and pools are placeholders.

| File | Endpoint | Source of the shape |
|---|---|---|
| `xmrig-summary.json` | XMRig `GET /1/summary` | XMRig API docs (`hashrate.total`, `results.shares_good/shares_total`) |
| `lolminer.json` | lolMiner `GET /` (`--apiport`) | lolMiner API fields (`Algorithms[].Total_Performance`, `Total_Accepted`, `Workers[].Power`) |
| `srbminer.json` | SRBMiner-MULTI `GET /` (`--api-enable`) | field names as HiveOS's SRBMiner stats parser reads them — not an official doc |
| `onezerominer.json` | OneZeroMiner `GET /` | only `algos[].pool_hashrate` is documented; the rest is a guess the parser reads leniently |

Replace a file with a recorded answer (secrets removed) once a real run confirms it.
