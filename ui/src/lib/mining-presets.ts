// The miners HashHeater knows, ready-made profiles and hashrate units, for the
// mining setup page.

import type { MinerKind, MinerProfile } from './api'

/** Mirrors PRESETS in crates/core/src/workload/miner.rs. Fees and support as of 2026-12. */
export const MINERS: { kind: MinerKind; name: string; releases: string; device: string; note: string }[] = [
  {
    kind: 'srb_miner',
    name: 'SRBMiner-MULTI',
    releases: 'https://github.com/doktor83/SRBMiner-Multi/releases',
    device: 'GPU',
    note: 'Closed source; dev fee 0.85–2 % depending on the algorithm.',
  },
  {
    kind: 'one_zero_miner',
    name: 'OneZeroMiner',
    releases: 'https://github.com/OneZeroMiner/onezerominer/releases',
    device: 'GPU',
    note: 'Closed source; 1 % dev fee on pearlhash.',
  },
  {
    kind: 'lol_miner',
    name: 'lolMiner',
    releases: 'https://github.com/Lolliedieb/lolMiner-releases/releases',
    device: 'GPU',
    note: 'Closed source; ~2 % dev fee. The “_cln” build triggers antivirus less.',
  },
  {
    kind: 'xmrig',
    name: 'XMRig',
    releases: 'https://github.com/xmrig/xmrig/releases',
    device: 'CPU',
    note: 'Open source (GPL); 1 % donation by default.',
  },
  {
    kind: 'custom',
    name: 'Custom',
    releases: '',
    device: 'any',
    note: 'Any miner: you give the executable and its whole command line.',
  },
]

/** Starting points (figures for an RTX 5070, 2026-12-29); the user fills in the miner path and the wallet. */
/** `make` gets the page's way to say an amount in CZK (0 in another currency). */
export const TEMPLATES: { label: string; hint: string; make: (czk: (v: number) => number) => Partial<MinerProfile> }[] = [
  {
    label: 'Pearl → BTC (unMineable)',
    hint: 'Wallet: BTC:<your BTC address>. 1 % fee, paid in BTC from 0.00075 BTC. Earnings as on hashrate.no for Pearl — update the figure now and then.',
    make: (czk) => ({
      name: 'Pearl → BTC (unMineable)',
      miner: 'srb_miner',
      algorithm: 'pearlhash',
      pool: 'stratum+tcp://pearlpow.unmineable.com:3333',
      revenue: { source: 'fixed', per_day: czk(31.8) },
      hashrate_hs: 117.8e12,
      power_w: 129,
    }),
  },
  {
    label: 'Pearl → BTC (Kryptex)',
    hint: 'Wallet: your Kryptex account (krx…); the worker name is added to it for you. Kryptex converts to BTC; 3 % fee. Earnings come live from the Kryptex pool and the Pearl price (turn on live prices). For small, frequent payouts choose Lightning in your Kryptex account.',
    make: () => ({
      name: 'Pearl → BTC (Kryptex)',
      miner: 'srb_miner',
      algorithm: 'pearlhash',
      pool: 'stratum+tcp://prl-eu.kryptex.network:7048',
      worker: 'pc',
      revenue: { source: 'kryptex', coin: 'prl', price_id: 'pearl-2', miner_fee_pct: 2 },
      hashrate_hs: 135e12,
      power_w: 206,
    }),
  },
  {
    label: 'Pearl direct (HeroMiners)',
    hint: 'Wallet: your Pearl (PRL) address. ~1 % fee, paid in PRL.',
    make: (czk) => ({
      name: 'Pearl direct',
      miner: 'srb_miner',
      algorithm: 'pearlhash',
      pool: 'stratum+tcp://de.pearl.herominers.com:1200',
      revenue: { source: 'fixed', per_day: czk(31.8) },
      hashrate_hs: 117.8e12,
      power_w: 129,
    }),
  },
  {
    label: 'NiceHash Octopus (BTC)',
    hint: 'Wallet: your NiceHash mining address (needs a NiceHash account with ID verification). Live prices from NiceHash.',
    make: () => ({
      name: 'NiceHash Octopus (BTC)',
      miner: 'lol_miner',
      algorithm: 'OCTOPUS',
      pool: 'stratum+tcp://octopus.auto.nicehash.com:9200',
      revenue: { source: 'nicehash', algorithm: 'OCTOPUS' },
      hashrate_hs: 83.6e6,
      power_w: 164,
    }),
  },
  {
    label: 'zpool → BTC',
    hint: 'Wallet: your BTC address; password c=BTC. Live prices from zpool. Enter your hashrate for the algorithm.',
    make: () => ({
      name: 'zpool EvrProgPow (BTC)',
      miner: 'srb_miner',
      algorithm: 'evrprogpow',
      pool: 'stratum+tcp://evrprogpow.eu.mine.zpool.ca:1330',
      password: 'c=BTC',
      revenue: { source: 'zpool', algorithm: 'evrprogpow' },
    }),
  },
  {
    label: 'Monero on the CPU',
    hint: 'XMRig; wallet: your Monero address; pool: any Monero pool.',
    make: () => ({ name: 'Monero (CPU)', miner: 'xmrig', algorithm: 'rx/0', pool: '', revenue: { source: 'none' } }),
  },
  {
    label: 'Monero via P2Pool (no pool fee)',
    hint: 'Run a Monero node and P2Pool on this PC first; P2Pool pays your Monero address (given to P2Pool) directly, no fee, nobody holds your coins. XMRig connects to P2Pool locally.',
    make: () => ({ name: 'Monero via P2Pool', miner: 'xmrig', algorithm: 'rx/0', pool: '127.0.0.1:3333', wallet: 'x', revenue: { source: 'none' } }),
  },
  {
    label: 'Solo lottery (Monero)',
    hint: 'XMRig mines straight against your own Monero node (monerod with RPC on). Nothing for a long time — or a whole block at once. Wallet: your Monero address.',
    make: () => ({ name: 'Solo lottery (Monero)', miner: 'xmrig', algorithm: 'rx/0', pool: '127.0.0.1:18081', extra_args: ['--daemon'], revenue: { source: 'none' } }),
  },
  {
    label: 'Custom miner',
    hint: 'Any miner: enter its executable and its whole command line, one argument per line, using {pool} {wallet} {worker} {password} {algorithm} {api_port}.',
    make: () => ({ name: 'Custom', miner: 'custom', custom_heats: 'gpu', api_like: 'none', extra_args: ['-o', '{pool}', '-u', '{wallet}.{worker}'], revenue: { source: 'none' } }),
  },
]

export const UNITS: [string, number][] = [
  ['H/s', 1],
  ['kH/s', 1e3],
  ['MH/s', 1e6],
  ['GH/s', 1e9],
  ['TH/s', 1e12],
]

/** The largest unit that leaves at least one of it. */
export const fittingUnit = (hs: number) => UNITS.findLast(([, f]) => hs >= f) ?? UNITS[0]

/** 135500000000000 → "135.5 TH/s". */
export function hashrate(hs: number | null | undefined): string {
  if (hs == null || !Number.isFinite(hs)) return '—'
  const [unit, f] = fittingUnit(hs)
  return `${(hs / f).toLocaleString(undefined, { maximumSignificantDigits: 4 })} ${unit}`
}
