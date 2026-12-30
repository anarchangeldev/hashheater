// Fun comparisons for the dashboard. Pure presentation.

export interface Comparison {
  icon: string
  text: string
}

export function comparisons(heatW: number): Comparison[] {
  const teaMin = (0.25 * 4186 * 80) / heatW / 60 // 250 ml from 20 → 100 °C
  const people = Math.max(1, Math.round(heatW / 100))
  const candles = Math.max(1, Math.round(heatW / 80))
  return [
    { icon: '🔌', text: `${(heatW / 2000).toFixed(2)} space heaters` },
    { icon: '🧍', text: people === 1 ? 'a person sitting in the room' : `${people} people sitting in the room` },
    { icon: '🕯️', text: candles === 1 ? 'a candle' : `${candles} candles` },
    { icon: '🍵', text: `a cup of tea every ${teaMin.toFixed(0)} min` },
  ]
}

export function fmtDuration(s: number): string {
  const m = Math.round(s / 60)
  if (m < 60) return `${m} min`
  return `${Math.floor(m / 60)} h ${String(m % 60).padStart(2, '0')} min`
}

/** One workload figure (points per day, hashrate, ETA…) ready to show. */
export function fmtWorkStat(id: string, value: number, unit: string): { value: string; unit: string } {
  const big = (v: number) => (v >= 1e6 ? `${(v / 1e6).toFixed(2)} M` : v >= 1e4 ? `${(v / 1e3).toFixed(1)} k` : v.toFixed(0))
  if (id === 'eta' || id.startsWith('eta_')) {
    const h = Math.floor(value / 60)
    return h >= 1 ? { value: `${h} h ${Math.round(value % 60)}`, unit: 'min' } : { value: value.toFixed(0), unit: 'min' }
  }
  if (id === 'progress' || id.startsWith('progress_')) return { value: value.toFixed(1), unit }
  if (id === 'ppd') return { value: big(value), unit }
  if (Number.isInteger(value) || /^(wus?|units|accepted|rejected|shares)/.test(id)) return { value: big(Math.round(value)), unit }
  return { value: value >= 100 ? value.toFixed(0) : value >= 10 ? value.toFixed(1) : value.toFixed(2), unit }
}
