// Fun comparisons for the dashboard. Pure presentation.

export interface Comparison {
  icon: string
  text: string
}

/** "1/25 of a candle", "a candle", "3 candles". */
function amount(n: number, one: string, many: string): string {
  const part = Math.round(1 / n)
  return n >= 1.5 ? `${Math.round(n)} ${many}` : part <= 1 ? one : `1/${part} of ${one}`
}

export function comparisons(heatW: number): Comparison[] {
  const teaMin = (0.25 * 4186 * 80) / heatW / 60 // 250 ml from 20 → 100 °C
  return [
    { icon: '🔌', text: `${Number((heatW / 2000).toPrecision(2))} space heaters` },
    { icon: '🧍', text: amount(heatW / 100, 'a person sitting in the room', 'people sitting in the room') },
    { icon: '🕯️', text: amount(heatW / 80, 'a candle', 'candles') },
    { icon: '🍵', text: `a cup of tea every ${teaMin < 120 ? `${teaMin.toFixed(0)} min` : `${(teaMin / 60).toFixed(0)} h`}` },
  ]
}
