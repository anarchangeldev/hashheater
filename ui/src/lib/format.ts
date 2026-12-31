// How the pages write times, money and large numbers.

/** 45 min, 3 h 5 min, 2 d 4 h. */
export function duration(s: number): string {
  const m = Math.round(s / 60)
  if (m < 60) return `${m} min`
  const h = Math.floor(m / 60)
  return h < 48 ? `${h} h ${m % 60} min` : `${Math.floor(h / 24)} d ${h % 24} h`
}

/** In one unit: 45 s, 12 min, 3.4 h, 2.1 days. */
export const roughly = (s: number): string =>
  s < 90 ? `${Math.round(s)} s` : s < 5400 ? `${Math.round(s / 60)} min` : s < 172800 ? `${(s / 3600).toFixed(1)} h` : `${(s / 86400).toFixed(1)} days`

/** How long ago `ts` (unix seconds) was. */
export function ago(ts: number, now = Date.now() / 1000): string {
  const s = now - ts
  return s < 10 ? 'just now' : `${roughly(s)} ago`
}

/** Small amounts with two decimals, others whole, unless `digits` says how many. */
export function money(v: number | null | undefined, currency: string, digits = Math.abs(v ?? 0) < 10 ? 2 : 0): string {
  return v == null ? '—' : `${v.toLocaleString(undefined, { minimumFractionDigits: digits, maximumFractionDigits: digits })} ${currency}`
}

export const sats = (btc: number | null | undefined): string => (btc == null ? '—' : `${Math.round(btc * 1e8).toLocaleString()} sat`)

/** 950, 12.3 k, 1.23 M. */
export const big = (v: number): string => (v >= 1e6 ? `${(v / 1e6).toFixed(2)} M` : v >= 1e4 ? `${(v / 1e3).toFixed(1)} k` : v.toFixed(0))

/** One workload figure (points per day, hashrate, ETA…) ready to show. */
export function fmtWorkStat(id: string, value: number, unit: string): { value: string; unit: string } {
  if (id === 'eta' || id.startsWith('eta_')) {
    const h = Math.floor(value / 60)
    return h >= 1 ? { value: `${h} h ${Math.round(value % 60)}`, unit: 'min' } : { value: value.toFixed(0), unit: 'min' }
  }
  if (id === 'progress' || id.startsWith('progress_')) return { value: value.toFixed(1), unit }
  if (id === 'ppd') return { value: big(value), unit }
  if (Number.isInteger(value) || /^(wus?|units|accepted|rejected|shares)/.test(id)) return { value: big(Math.round(value)), unit }
  return { value: value >= 100 ? value.toFixed(0) : value >= 10 ? value.toFixed(1) : value.toFixed(2), unit }
}
