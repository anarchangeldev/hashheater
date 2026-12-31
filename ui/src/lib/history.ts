// What past work adds up to: all of it, and day by day.

/** One stretch of work, as `GET /api/sessions` gives it. */
export interface Session {
  id: number
  mode: string
  label: string
  /** Unix seconds. */
  start: number
  last: number
  /** Time it really ran. */
  seconds: number
  energy_kwh: number
  revenue: number | null
  cost: number | null
  btc: number | null
  currency: string | null
}

/** Everything ever done in a mode in one currency, as `GET /api/sessions/totals` gives it. */
export interface CurrencyTotals {
  currency: string | null
  sessions: number
  seconds: number
  energy_kwh: number
  revenue: number
  /** null: of none of them known. */
  cost: number | null
  btc: number
}

export interface Totals {
  seconds: number
  kwh: number
  revenue: number
  /** Electricity; null: not known, which is not free. */
  cost: number | null
  sat: number
}

export interface Day extends Totals {
  /** Midnight at its start, unix seconds. */
  day: number
  /** Sessions that ran on it. */
  sessions: number
}

/** The currency money is added up in: the newest one. Both lists come newest first. */
export const currencyOf = (all: { currency: string | null }[]) => all.find((s) => s.currency)?.currency ?? ''

/** What is added up: a session, or many of them already. */
type Part = Omit<CurrencyTotals, 'sessions' | 'revenue' | 'cost' | 'btc'> & Pick<Session, 'revenue' | 'cost' | 'btc'>

/** Adds up `share` (0–1) of each part. Money in another currency is left out. */
function add(parts: { s: Part; share: number }[], currency: string): Totals {
  const sum = (f: (s: Part) => number | null) => parts.reduce((a, { s, share }) => a + (f(s) ?? 0) * share, 0)
  const money = (s: Part) => (s.currency ?? currency) === currency
  return {
    seconds: sum((s) => s.seconds),
    kwh: sum((s) => s.energy_kwh),
    revenue: sum((s) => (money(s) ? s.revenue : 0)),
    cost: parts.some(({ s }) => money(s) && s.cost != null) ? sum((s) => (money(s) ? s.cost : 0)) : null,
    sat: sum((s) => s.btc) * 1e8,
  }
}

export const totals = (all: Part[]) => add(all.map((s) => ({ s, share: 1 })), currencyOf(all))

/** What is left after the electricity; null when that is not known. */
export const profit = (t: Totals) => (t.cost == null ? null : t.revenue - t.cost)

const midnight = (ts: number, plusDays = 0) => {
  const d = new Date(ts * 1000)
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + plusDays).getTime() / 1000
}

/** Newest day first. A session over midnight is shared out evenly by time. */
export function perDay(all: Session[]): Day[] {
  const by = new Map<number, { s: Session; share: number }[]>()
  for (const s of all) {
    const span = s.last - s.start
    for (let day = midnight(s.start); day === midnight(s.start) || day < s.last; day = midnight(day, 1)) {
      const share = span > 0 ? (Math.min(s.last, midnight(day, 1)) - Math.max(s.start, day)) / span : 1
      by.set(day, [...(by.get(day) ?? []), { s, share }])
    }
  }
  const currency = currencyOf(all)
  return [...by.entries()].sort(([a], [b]) => b - a).map(([day, parts]) => ({ day, sessions: parts.length, ...add(parts, currency) }))
}
