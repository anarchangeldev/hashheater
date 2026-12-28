// Fun comparisons for the dashboard. Pure presentation.

export interface Comparison {
  icon: string
  text: string
}

export function comparisons(heatW: number): Comparison[] {
  const teaMin = (0.25 * 4186 * 80) / heatW / 60 // 250 ml from 20 → 100 °C
  return [
    { icon: '🔌', text: `${(heatW / 2000).toFixed(2)} space heaters` },
    { icon: '🧍', text: `${Math.round(heatW / 100)} people sitting in the room` },
    { icon: '🕯️', text: `${Math.round(heatW / 80)} candles` },
    { icon: '🍵', text: `a cup of tea every ${teaMin.toFixed(0)} min` },
  ]
}

export function fmtDuration(s: number): string {
  const m = Math.round(s / 60)
  if (m < 60) return `${m} min`
  return `${Math.floor(m / 60)} h ${String(m % 60).padStart(2, '0')} min`
}
